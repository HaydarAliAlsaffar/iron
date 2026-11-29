// The checks. One PASS or FAIL line each (letters follow docs/PHASE4-PLAN.md, spike 10). The disk half of
// (d) is in run.sh: it greps after this process has exited, and after a kill -9 and a restart.
use crate::fixture::{Fixture, Hit};
use crate::mac::{self, Ck, Config, Opts, Own, Store};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::thread::{self, sleep};
use std::time::{Duration, Instant};
use tauri::webview::{PageLoadEvent, WebviewBuilder};
use tauri::{AppHandle, LogicalPosition, LogicalSize, Manager, Url, Webview, WebviewUrl};

type Res = Result<String, String>;
const T: Duration = Duration::from_secs(10);
static STARTED: AtomicUsize = AtomicUsize::new(0);
static FINISHED: AtomicUsize = AtomicUsize::new(0);
static NAVLOG: Mutex<Vec<String>> = Mutex::new(Vec::new());
type NavFn = Arc<dyn Fn(&Url) -> bool + Send + Sync>;

struct Ctx {
    app: AppHandle,
    fx: Arc<Fixture>,
    def: Arc<Own<Store>>,
}

impl Ctx {
    fn a(&self) -> String {
        format!("http://127.0.0.1:{}", self.fx.port)
    }
}

fn env(k: &str) -> String {
    std::env::var(k).unwrap_or_else(|_| format!("MISSING-{k}"))
}

pub fn spawn(app: AppHandle, fx: Arc<Fixture>, mode: String) {
    thread::spawn(move || {
        let start = Instant::now();
        while mac::COMPILED.load(Ordering::SeqCst) < 3 && start.elapsed() < T {
            sleep(Duration::from_millis(50));
        }
        for e in mac::COMPILE_ERRORS.lock().unwrap().iter() {
            println!("INFO rule list compile error: {e}");
        }
        let def = match on_main(&app, {
            let a = app.clone();
            move || Own::new(&a, mac::default_store())
        }) {
            Ok(d) => Arc::new(d),
            Err(e) => {
                println!("FAIL setup {e}");
                app.exit(1);
                return;
            }
        };
        let ctx = Ctx { app, fx, def };
        let code = match mode.as_str() {
            "--crash" => crash(&ctx),
            "--dprep" => {
                println!("{:?}", prep_canary(&ctx, &env("CANARY1"), Some(&env("CANARY_CTL")), true));
                0
            }
            
            "--restart" => restart(&ctx),
            _ => all(&ctx),
        };
        ctx.app.exit(code);
    });
}

fn all(ctx: &Ctx) -> i32 {
    let mut r: Vec<(&str, Res)> = vec![("a", check_a(ctx)), ("b", check_b(ctx))];
    let (c, c2) = check_c(ctx);
    r.push(("c", c));
    r.push(("c2", c2));
    let (e, h) = check_e_h(ctx);
    r.push(("e", e));
    r.push(("f", check_f(ctx)));
    r.push(("g", check_g(ctx)));
    r.push(("h", h));
    r.push(("i", check_i(ctx)));
    r.push(("j", check_j(ctx)));
    r.push(("k", check_k(ctx)));
    println!("----");
    let mut ok = true;
    for (k, res) in &r {
        match res {
            Ok(m) => println!("PASS ({k}) {m}"),
            Err(m) => {
                ok = false;
                println!("FAIL ({k}) {m}");
            }
        }
    }
    // The Rust half of (d): run.sh adds the disk search and prints the final (d) line.
    match prep_canary(ctx, &env("CANARY1"), Some(&env("CANARY_CTL")), true) {
        Ok(m) => println!("D_RUST PASS {m}"),
        Err(m) => {
            ok = false;
            println!("D_RUST FAIL {m}");
        }
    }
    i32::from(!ok)
}

// ---- helpers ----

fn on_main<R: Send + 'static>(app: &AppHandle, f: impl FnOnce() -> R + Send + 'static) -> Result<R, String> {
    let (tx, rx) = channel();
    app.run_on_main_thread(move || {
        let _ = tx.send(f());
    })
    .map_err(|e| e.to_string())?;
    rx.recv_timeout(T).map_err(|_| "main thread did not answer".to_string())
}

fn new_store(ctx: &Ctx) -> Result<Arc<Own<Store>>, String> {
    let app = ctx.app.clone();
    Ok(Arc::new(on_main(&ctx.app, move || Own::new(&app, mac::non_persistent()))?))
}

fn cfg(ctx: &Ctx, label: &str, store: Option<&Arc<Own<Store>>>, o: Opts) -> Result<Own<Config>, String> {
    let (app, label, st) = (ctx.app.clone(), label.to_string(), store.cloned());
    on_main(&ctx.app, move || mac::new_config(&label, st.as_ref().map(|s| &**s.get()), &o).map(|c| Own::new(&app, c)))?.ok_or_else(|| "no configuration".to_string())
}

fn open(ctx: &Ctx, win: &str, label: &str, c: &Own<Config>, hide: bool, nav: Option<NavFn>) -> Result<Webview, String> {
    let b = WebviewBuilder::new(label, WebviewUrl::External("about:blank".parse().unwrap()))
        .with_webview_configuration(c.get().clone())
        .on_page_load(|_, p| {
            match p.event() {
                PageLoadEvent::Started => STARTED.fetch_add(1, Ordering::SeqCst),
                PageLoadEvent::Finished => FINISHED.fetch_add(1, Ordering::SeqCst),
            };
        })
        .on_navigation(move |u| {
            NAVLOG.lock().unwrap().push(u.to_string());
            nav.as_ref().is_none_or(|f| f(u))
        });
    let w = ctx.app.get_window(win).ok_or("no window")?;
    let wv = w.add_child(b, LogicalPosition::new(0.0, 0.0), LogicalSize::new(800.0, 500.0)).map_err(|e| e.to_string())?;
    if hide {
        wv.hide().map_err(|e| e.to_string())?;
    }
    Ok(wv)
}

fn main_call<R: Send + 'static>(wv: &Webview, f: impl FnOnce(tauri::webview::PlatformWebview) -> R + Send + 'static) -> Result<R, String> {
    let (tx, rx) = channel();
    wv.with_webview(move |pw| {
        let _ = tx.send(f(pw));
    })
    .map_err(|e| e.to_string())?;
    rx.recv_timeout(T).map_err(|_| "main thread did not answer".to_string())
}

fn native<R: Send + 'static>(wv: &Webview, f: impl FnOnce(&objc2_web_kit::WKWebView) -> R + Send + 'static) -> Result<R, String> {
    main_call(wv, move |pw| f(mac::view(pw.inner())))
}

fn go(wv: &Webview, url: &str) -> Result<(), String> {
    wv.navigate(url.parse().map_err(|_| "bad url")?).map_err(|e| e.to_string())
}

fn page_eval(wv: &Webview, js: &str) -> Res {
    let (tx, rx) = channel();
    wv.eval_with_callback(js.to_string(), move |s| {
        let _ = tx.send(s);
    })
    .map_err(|e| e.to_string())?;
    let raw = rx.recv_timeout(Duration::from_secs(3)).map_err(|_| "eval timed out".to_string())?;
    Ok(serde_json::from_str::<String>(&raw).unwrap_or(raw))
}

/// Wait until the page at `path` says `__ready`.
fn wait_ready(wv: &Webview, path: &str) -> Result<(), String> {
    let start = Instant::now();
    let js = format!("String(location.pathname === '{path}' && window.__ready === true)");
    while start.elapsed() < T {
        if page_eval(wv, &js).is_ok_and(|s| s == "true") {
            return Ok(());
        }
        sleep(Duration::from_millis(50));
    }
    Err(format!("page {path} never became ready"))
}

fn load(wv: &Webview, base: &str, path_q: &str) -> Result<(), String> {
    go(wv, &format!("{base}{path_q}"))?;
    wait_ready(wv, path_q.split('?').next().unwrap_or(path_q))
}

fn text(wv: &Webview) -> Res {
    page_eval(wv, "document.body.innerText")
}

fn world(wv: &Webview, js: &str) -> Res {
    let (tx, rx) = channel();
    let js = format!("(function(){{ try {{ return {js}; }} catch (e) {{ return 'JSERR ' + e; }} }})()");
    native(wv, move |v| mac::eval_world(v, &js, tx))?;
    rx.recv_timeout(Duration::from_secs(5)).map_err(|_| "private-world eval timed out".to_string())?
}

fn json(s: &str) -> Value {
    serde_json::from_str(s).unwrap_or(Value::Null)
}

fn ck_set(ctx: &Ctx, store: &Arc<Own<Store>>, cs: Vec<Ck>) -> Result<usize, String> {
    let (tx, rx) = channel();
    let s = store.clone();
    let t = Instant::now();
    on_main(&ctx.app, move || mac::set_cookies(s.get(), &cs, tx))?;
    let r = rx.recv_timeout(Duration::from_secs(40)).map_err(|_| "setCookie never completed".to_string());
    if t.elapsed() > Duration::from_millis(500) {
        println!("INFO slow setCookie: {} ms", t.elapsed().as_millis());
    }
    r
}

fn ck_list(ctx: &Ctx, store: &Arc<Own<Store>>) -> Result<Vec<Ck>, String> {
    let (tx, rx) = channel();
    let s = store.clone();
    on_main(&ctx.app, move || mac::list_cookies(s.get(), tx))?;
    rx.recv_timeout(T).map_err(|_| "getAllCookies never completed".to_string())
}

fn ck_del(ctx: &Ctx, store: &Arc<Own<Store>>, prefix: &str) -> Result<usize, String> {
    let (tx, rx) = channel();
    let (s, p) = (store.clone(), prefix.to_string());
    on_main(&ctx.app, move || mac::delete_cookies(s.get(), p, tx))?;
    rx.recv_timeout(T).map_err(|_| "deleteCookie never completed".to_string())
}

fn ck(name: &str, value: &str, domain: &str) -> Ck {
    let exp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0) + 3600.0;
    Ck { name: name.into(), value: value.into(), domain: domain.into(), path: "/".into(), http_only: false, secure: false, same_site: String::new(), expires: Some(exp) }
}

fn std_opts() -> Opts {
    Opts { lists: vec![], script: false, none: true, spi: false }
}

// ---- a ----

fn check_a(ctx: &Ctx) -> Res {
    let store = new_store(ctx)?;
    let c = cfg(ctx, "a", Some(&store), Opts { lists: vec!["blk"], script: true, none: true, spi: false })?;
    let wv = open(ctx, "hid", "a", &c, true, None)?;
    load(&wv, &ctx.a(), "/page?k=a")?;
    sleep(Duration::from_millis(300));
    let r = json(&page_eval(&wv, "JSON.stringify(window.__r)")?);
    let ok_hit = !ctx.fx.find(|h| h.target.starts_with("/ok?k=a")).is_empty();
    let blk_hit = !ctx.fx.find(|h| h.target.starts_with("/blockme?k=a")).is_empty();
    let script = page_eval(&wv, "String(window.__s10)")?;
    let tauri_js = page_eval(&wv, "String(typeof window.__TAURI_INTERNALS__)")?;
    let page_sees = page_eval(&wv, "String(typeof (window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.s10))")?;
    world(&wv, "(window.webkit.messageHandlers.s10.postMessage('hello-a'), 'posted')")?;
    sleep(Duration::from_millis(300));
    let bridge = mac::BRIDGE.lock().unwrap().iter().any(|m| m == "a|hello-a|true");
    let (persistent, same, policy) = native(&wv, {
        let s = store.clone();
        move |v| (mac::is_persistent(v), mac::same_store(v, s.get()), mac::policy_of(v))
    })?;
    let _ = wv.close();
    let problems: Vec<String> = [
        (r["ok"] != "ok", format!("allowed fetch result {}", r["ok"])),
        (r["blk"] != "err", format!("blocked fetch result {}", r["blk"])),
        (!ok_hit, "/ok never reached the server".into()),
        (blk_hit, "/blockme reached the server".into()),
        (script != "1", format!("user script did not run ({script})")),
        (tauri_js != "object", format!("Tauri's own script missing ({tauri_js})")),
        (page_sees != "undefined", format!("the page can see the bridge handler ({page_sees})")),
        (!bridge, "the private-world message did not arrive as main frame".into()),
        (persistent, "view reports a persistent store".into()),
        (!same, "view's store is not the one we set".into()),
    ]
    .into_iter()
    .filter(|p| p.0)
    .map(|p| p.1)
    .collect();
    if problems.is_empty() {
        Ok(format!("non-persistent store on an Iron-style config: rule list blocks /blockme, /ok loads, user script ran, Tauri script present, bridge message arrived (main frame), page cannot see the handler, store reads back non-persistent and identical. inactiveSchedulingPolicy read back as {policy} (2 = none)"))
    } else {
        Err(problems.join("; "))
    }
}

// ---- b ----

fn check_b(ctx: &Ctx) -> Res {
    let (sa, sb) = (new_store(ctx)?, new_store(ctx)?);
    let (ca1, ca2, cb, cd) = (cfg(ctx, "b-a1", Some(&sa), std_opts())?, cfg(ctx, "b-a2", Some(&sa), std_opts())?, cfg(ctx, "b-b", Some(&sb), std_opts())?, cfg(ctx, "b-d", None, std_opts())?);
    let (a1, a2, b1, d1) = (open(ctx, "hid", "b-a1", &ca1, true, None)?, open(ctx, "hid", "b-a2", &ca2, true, None)?, open(ctx, "hid", "b-b", &cb, true, None)?, open(ctx, "hid", "b-d", &cd, true, None)?);
    let base = ctx.a();
    let echo = |wv: &Webview| -> Res {
        load(wv, &base, "/echo")?;
        text(wv)
    };
    let mut bad = vec![];
    load(&a1, &base, "/setck?n=s10b_a&v=1")?;
    let (ta2, tb, td) = (echo(&a2)?, echo(&b1)?, echo(&d1)?);
    if !ta2.contains("s10b_a=1") {
        bad.push("second view on store A does not see A's cookie".to_string());
    }
    if tb.contains("s10b_a") || td.contains("s10b_a") {
        bad.push("store A's cookie leaked to store B or the default store".into());
    }
    load(&b1, &base, "/setck?n=s10b_b&v=2")?;
    load(&d1, &base, "/setck?n=s10b_d&v=3")?;
    let (ta1, tb2, td2) = (echo(&a1)?, echo(&b1)?, echo(&d1)?);
    if ta1.contains("s10b_b") || ta1.contains("s10b_d") {
        bad.push("A sees B's or the default store's cookie".into());
    }
    if tb2.contains("s10b_a") || tb2.contains("s10b_d") || !tb2.contains("s10b_b=2") {
        bad.push(format!("B's jar is wrong: {tb2}"));
    }
    if td2.contains("s10b_a") || td2.contains("s10b_b") || !td2.contains("s10b_d=3") {
        bad.push(format!("default jar is wrong: {td2}"));
    }
    let n = ck_del(ctx, &ctx.def, "s10b_")?;
    for w in [a1, a2, b1, d1] {
        let _ = w.close();
    }
    if bad.is_empty() {
        Ok(format!("two views on one store share cookies; two stores do not; the default store neither sees nor is seen (cleaned {n} default cookie)"))
    } else {
        Err(bad.join("; "))
    }
}

// ---- c and c2 ----

fn check_c(ctx: &Ctx) -> (Res, Res) {
    let r = (|| -> Result<(Res, Res), String> {
        let mk = |name: &str, f: &dyn Fn(&mut Ck)| {
            let mut c = ck(name, "v-".to_string().as_str(), "127.0.0.1");
            c.value = format!("v-{name}");
            f(&mut c);
            c
        };
        let src = vec![
            mk("s10c_plain", &|_| {}),
            mk("s10c_http", &|c| c.http_only = true),
            mk("s10c_path", &|c| c.path = "/sub".into()),
            mk("s10c_dom", &|c| c.domain = ".example.test".into()),
            mk("s10c_sec", &|c| c.secure = true),
            mk("s10c_lax", &|c| c.same_site = "lax".into()),
            mk("s10c_strict", &|c| c.same_site = "strict".into()),
        ];
        let failed = ck_set(ctx, &ctx.def, src)?;
        let from_default: Vec<Ck> = ck_list(ctx, &ctx.def)?.into_iter().filter(|c| c.name.starts_with("s10c_")).collect();
        let fresh = new_store(ctx)?;
        // All completions have run when ck_set returns; only then does a view exist.
        let failed2 = ck_set(ctx, &fresh, from_default.clone())?;
        let back: BTreeMap<String, Ck> = ck_list(ctx, &fresh)?.into_iter().filter(|c| c.name.starts_with("s10c_")).map(|c| (c.name.clone(), c)).collect();
        let c = cfg(ctx, "c", Some(&fresh), std_opts())?;
        let wv = open(ctx, "hid", "c", &c, true, None)?;
        load(&wv, &ctx.a(), "/echo?k=c")?;
        let first = ctx.fx.find(|h| h.target.starts_with("/echo?k=c")).first().cloned();
        let t = text(&wv)?;
        let dc = page_eval(&wv, "document.cookie")?;
        let _ = wv.close();
        // A second fresh store that got no copy: the control.
        let ctl = new_store(ctx)?;
        let cc = cfg(ctx, "c-ctl", Some(&ctl), std_opts())?;
        let wv2 = open(ctx, "hid", "c-ctl", &cc, true, None)?;
        load(&wv2, &ctx.a(), "/echo?k=cctl")?;
        let t2 = text(&wv2)?;
        let _ = wv2.close();
        let sec_sent = first.as_ref().is_some_and(|h| h.cookie.contains("s10c_sec"));
        let n = ck_del(ctx, &ctx.def, "s10c_")?;

        let sent = first.as_ref().map(|h| h.cookie.clone()).unwrap_or_default();
        let mut bad = vec![];
        if failed + failed2 > 0 {
            bad.push(format!("{} cookies refused by Foundation", failed + failed2));
        }
        for want in ["s10c_plain=v-s10c_plain", "s10c_http=v-s10c_http"] {
            if !sent.contains(want) {
                bad.push(format!("first request did not carry {want} (Cookie: {sent})"));
            }
        }
        if !t.contains("s10c_http") || dc.contains("s10c_http") || !dc.contains("s10c_plain") {
            bad.push(format!("HttpOnly handling wrong: echo={t} document.cookie={dc}"));
        }
        if t2.contains("s10c_") {
            bad.push(format!("a fresh store with no copy still sent cookies: {t2}"));
        }
        let c1 = if bad.is_empty() {
            Ok(format!("{} cookies read from the default store, set into a fresh store, all completions done, then the view: first request carried s10c_plain and s10c_http (HttpOnly, not in document.cookie); a store with no copy sent none. s10c_sec (Secure) over http: {} (cleaned {n} source cookies)", from_default.len(), if sec_sent { "sent" } else { "not sent" }))
        } else {
            Err(bad.join("; "))
        };

        let mut diff = vec![];
        if from_default.len() != 7 {
            diff.push(format!("only {} of 7 cookies came back from the default store", from_default.len()));
        }
        for s in &from_default {
            match back.get(&s.name) {
                None => diff.push(format!("{} missing in the new store", s.name)),
                Some(b) => {
                    let (sa, ba) = ((&s.domain, &s.path, s.secure, s.http_only, &s.same_site, &s.value), (&b.domain, &b.path, b.secure, b.http_only, &b.same_site, &b.value));
                    if sa != ba {
                        diff.push(format!("{}: default {sa:?} vs new {ba:?}", s.name));
                    }
                }
            }
        }
        let c2 = if diff.is_empty() {
            let dom = from_default.iter().find(|c| c.name == "s10c_dom").map(|c| c.domain.clone()).unwrap_or_default();
            let host = from_default.iter().find(|c| c.name == "s10c_plain").map(|c| c.domain.clone()).unwrap_or_default();
            let ss: Vec<String> = from_default.iter().filter(|c| c.name.contains("lax") || c.name.contains("strict")).map(|c| format!("{}={:?}", c.name, c.same_site)).collect();
            Ok(format!("7 of 7 identical after the copy (domain, path, Secure, HttpOnly, SameSite, value). Host-only domain reads \"{host}\", domain cookie reads \"{dom}\"; {}", ss.join(", ")))
        } else {
            Err(diff.join("; "))
        };
        Ok((c1, c2))
    })();
    r.unwrap_or_else(|e| (Err(e.clone()), Err(e)))
}

// ---- d (Rust half) ----

fn canary_cookie(name: &str, canary: &str) -> Ck {
    let mut c = ck(name, canary, "127.0.0.1");
    c.expires = Some(c.expires.unwrap_or(0.0) + 86400.0 * 365.0); // long-lived, so persistence would write it
    c
}

/// Write the canary into a non-persistent store (cookie by API, cookie by header, local storage, a cached
/// response). With `release` the views are closed and the store dropped, then a new store is checked.
/// `ctl` also writes a control canary into the spike's own DEFAULT store (that one does persist).
fn prep_canary(ctx: &Ctx, canary: &str, ctl: Option<&str>, release: bool) -> Res {
    let store = new_store(ctx)?;
    ck_set(ctx, &store, vec![canary_cookie("s10d_api", canary)]).map_err(|e| format!("canary cookie into the new store: {e}"))?;
    let c = cfg(ctx, "d", Some(&store), std_opts())?;
    let wv = open(ctx, "hid", "d", &c, true, None)?;
    load(&wv, &ctx.a(), &format!("/ls?c={canary}"))?;
    let mut ctl_note = String::new();
    let mut ctl_view = None;
    if let Some(ctl) = ctl {
        ck_set(ctx, &ctx.def, vec![canary_cookie("s10d_ctl", ctl)]).map_err(|e| format!("control cookie into the default store: {e}"))?;
        let cc = cfg(ctx, "d-ctl", None, std_opts())?;
        let w = open(ctx, "hid", "d-ctl", &cc, true, None)?;
        load(&w, &ctx.a(), &format!("/ls?c={ctl}"))?;
        ctl_view = Some(w);
        ctl_note = " Control canary written to the spike's own default store.".into();
    }
    if !release {
        return Ok(String::new());
    }
    let _ = wv.close();
    if let Some(w) = ctl_view {
        let _ = w.close();
    }
    drop(c);
    drop(store);
    sleep(Duration::from_secs(3));
    let fresh = new_store(ctx)?;
    let old: Vec<String> = ck_list(ctx, &fresh)?.into_iter().map(|c| c.name).filter(|n| n.starts_with("s10")).collect();
    let cf = cfg(ctx, "d2", Some(&fresh), std_opts())?;
    let w2 = open(ctx, "hid", "d2", &cf, true, None)?;
    load(&w2, &ctx.a(), "/echo?k=d2")?;
    let t = text(&w2)?;
    let ls = page_eval(&w2, "String(localStorage.getItem('s10'))")?;
    let _ = w2.close();
    if !old.is_empty() || t.contains(canary) || ls != "null" {
        return Err(format!("a new store still had old data: cookies {old:?}, echo {t}, localStorage {ls}"));
    }
    if let Some(ctl) = ctl {
        let _ = ck_del(ctx, &ctx.def, "s10d_ctl");
        let _ = ctl;
    }
    Ok(format!("views closed and store released; a new store has 0 old cookies and no local storage value.{ctl_note}"))
}

fn crash(ctx: &Ctx) -> i32 {
    match prep_canary(ctx, &env("CANARY2"), None, false) {
        Ok(_) => {
            println!("READY");
            sleep(Duration::from_secs(120));
            0
        }
        Err(e) => {
            println!("FAIL crash setup: {e}");
            1
        }
    }
}

fn restart(ctx: &Ctx) -> i32 {
    // Same work as a normal start: a non-persistent store view and a default store view, then leave.
    let r = (|| -> Res {
        let s = new_store(ctx)?;
        let c = cfg(ctx, "r", Some(&s), std_opts())?;
        let wv = open(ctx, "hid", "r", &c, true, None)?;
        load(&wv, &ctx.a(), "/echo?k=r")?;
        let old = ck_list(ctx, &s)?.len();
        let cd = cfg(ctx, "r2", None, std_opts())?;
        let w2 = open(ctx, "hid", "r2", &cd, true, None)?;
        load(&w2, &ctx.a(), "/echo?k=r2")?;
        Ok(format!("restart ok, {old} cookies in the new store"))
    })();
    match r {
        Ok(m) => {
            println!("RESTART {m}");
            0
        }
        Err(e) => {
            println!("FAIL restart: {e}");
            1
        }
    }
}

// ---- e and h ----

fn webcontent_rss() -> BTreeMap<u32, u64> {
    let out = std::process::Command::new("/bin/ps").args(["-axo", "pid=,rss=,command="]).output().map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default();
    out.lines()
        .filter(|l| l.contains("com.apple.WebKit.WebContent"))
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            Some((it.next()?.parse().ok()?, it.next()?.parse().ok()?))
        })
        .collect()
}

struct Load5 {
    total_ms: u128,
    spread: String,
    overlap: bool,
    span: u128,
    new_procs: usize,
    new_kb: u64,
}

fn load5(ctx: &Ctx, tag: &str, none: bool) -> Result<Load5, String> {
    let store = new_store(ctx)?;
    let mut views = vec![];
    let mut cfgs = vec![];
    let before = webcontent_rss();
    for i in 0..5 {
        let label = format!("{tag}-{i}");
        let c = cfg(ctx, &label, Some(&store), Opts { lists: vec![], script: false, none, spi: false })?;
        views.push(open(ctx, "hid", &label, &c, true, None)?);
        cfgs.push(c);
    }
    let t = Instant::now();
    for (i, v) in views.iter().enumerate() {
        go(v, &format!("{}/slow?k={tag}&i={i}", ctx.a()))?;
    }
    for v in &views {
        wait_ready(v, "/slow")?;
    }
    let total_ms = t.elapsed().as_millis();
    sleep(Duration::from_secs(1));
    let after = webcontent_rss();
    let hits = ctx.fx.find(|h| h.target.starts_with(&format!("/slow?k={tag}&")));
    let (starts, ends): (Vec<u128>, Vec<u128>) = (hits.iter().map(|h| h.t0).collect(), hits.iter().map(|h| h.t1).collect());
    let (min_s, max_s, min_e, max_e) = (*starts.iter().min().unwrap_or(&0), *starts.iter().max().unwrap_or(&0), *ends.iter().min().unwrap_or(&0), *ends.iter().max().unwrap_or(&0));
    let new: Vec<_> = after.iter().filter(|(p, _)| !before.contains_key(p)).collect();
    for v in views {
        let _ = v.close();
    }
    Ok(Load5 {
        total_ms,
        spread: format!("{} requests, starts within {} ms, ends {} to {} ms", hits.len(), max_s - min_s, min_e - min_s, max_e - min_s),
        overlap: hits.len() == 5 && max_s < min_e,
        span: max_e - min_s,
        new_procs: new.len(),
        new_kb: new.iter().map(|(_, k)| **k).sum(),
    })
}

fn check_e_h(ctx: &Ctx) -> (Res, Res) {
    let none = load5(ctx, "en", true);
    let def = load5(ctx, "ed", false);
    let e = match &none {
        Ok(l) if l.total_ms < 2500 && l.overlap && l.span < 2000 => Ok(format!("5 hidden pages (1 s server delay each), policy none: all ready in {} ms; all five requests open at one moment ({}). Control with the default policy: {}", l.total_ms, l.spread, def.as_ref().map(|d| format!("{} ms, overlap {}", d.total_ms, d.overlap)).unwrap_or_else(|e| e.clone()))),
        Ok(l) => Err(format!("{} ms, overlap {}, span {} ms ({})", l.total_ms, l.overlap, l.span, l.spread)),
        Err(e) => Err(e.clone()),
    };
    let h = match &none {
        Ok(l) => Ok(format!(
            "5 hidden pages added {} new WebContent process(es), {} KB RSS in total ({} KB per page). Default-policy control: {}. (RSS of processes that did not exist before the run; a shared process shows as 0 new.)",
            l.new_procs,
            l.new_kb,
            l.new_kb / 5,
            def.as_ref().map(|d| format!("{} process(es), {} KB", d.new_procs, d.new_kb)).unwrap_or_default()
        )),
        Err(e) => Err(e.clone()),
    };
    (e, h)
}

// ---- f ----

fn run_fx(ctx: &Ctx, win: &str, hide: bool, none: bool, spi: bool, label: &str) -> Result<Value, String> {
    let store = new_store(ctx)?;
    let c = cfg(ctx, label, Some(&store), Opts { lists: vec![], script: false, none, spi })?;
    let wv = open(ctx, win, label, &c, hide, None)?;
    go(&wv, &format!("{}/fx", ctx.a()))?;
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(12) {
        if page_eval(&wv, "String(window.__ready === true)").is_ok_and(|s| s == "true") {
            break;
        }
        sleep(Duration::from_millis(100));
    }
    let r = json(&page_eval(&wv, "JSON.stringify(window.__f || null)")?);
    let _ = wv.close();
    if r.is_null() {
        return Err(format!("{label}: the page never finished its 2 s run (timers stalled?)"));
    }
    Ok(r)
}

fn check_f(ctx: &Ctx) -> Res {
    let line = |r: &Value| format!("visibilityState {}, setInterval 50ms ticks {} (of 40), setTimeout 100ms x{} max drift {:.0} ms, requestAnimationFrame {} in 2 s, IntersectionObserver {}", r["vis"], r["ticks"], r["to"], r["maxdrift"].as_f64().unwrap_or(0.0), r["raf"], r["io"]);
    let verdict = |r: &Value| -> Vec<String> {
        let (ticks, drift, raf, io) = (r["ticks"].as_f64().unwrap_or(0.0), r["maxdrift"].as_f64().unwrap_or(1e9), r["raf"].as_f64().unwrap_or(0.0), r["io"] == true);
        let mut bad = vec![];
        if ticks < 30.0 {
            bad.push(format!("setInterval ticked {ticks} of 40"));
        }
        if drift > 250.0 {
            bad.push(format!("setTimeout drifted {drift} ms"));
        }
        if raf < 60.0 {
            bad.push(format!("requestAnimationFrame ran {raf} times in 2 s (full speed is about 120)"));
        }
        if !io {
            bad.push("IntersectionObserver never fired".into());
        }
        bad
    };
    // Approach 1 (the plan's): hidden view, inactiveSchedulingPolicy = none.
    let gate = run_fx(ctx, "hid", true, true, false, "f-hid-none")?;
    // Approach 2: the same plus the private page-visibility process-suppression switch turned off (SPI, by key).
    let spi = run_fx(ctx, "hid", true, true, true, "f-hid-spi");
    println!("INFO f approach 2 (policy none + private process-suppression switch off): {}", spi.as_ref().map(&line).unwrap_or_else(|e| e.clone()));
    for (win, hide, none, label, what) in [("hid", true, false, "f-hid-def", "hidden, default policy"), ("off", false, true, "f-off-none", "shown 20000 px off screen, policy none")] {
        match run_fx(ctx, win, hide, none, false, label) {
            Ok(r) => println!("INFO f control ({what}): {}", line(&r)),
            Err(e) => println!("INFO f control ({what}): {e}"),
        }
    }
    let bad = verdict(&gate);
    if bad.is_empty() {
        Ok(format!("hidden page, policy none: {}", line(&gate)))
    } else {
        Err(format!("{} [{}]", bad.join("; "), line(&gate)))
    }
}

// ---- g ----

fn check_g(ctx: &Ctx) -> Res {
    let store = new_store(ctx)?;
    let c = cfg(ctx, "g", Some(&store), std_opts())?;
    let wv = open(ctx, "hid", "g", &c, true, None)?;
    load(&wv, &ctx.a(), "/snap")?;
    sleep(Duration::from_millis(300));
    let (tx, rx) = channel();
    native(&wv, move |v| mac::snapshot(v, tx))?;
    let r = rx.recv_timeout(T).map_err(|_| "snapshot never answered".to_string())??;
    let _ = wv.close();
    if r.var > 500.0 {
        Ok(format!("hidden page in the new store: snapshot {}x{}, luminance mean {:.0}, variance {:.0} (blank is 0; threshold 500)", r.w, r.h, r.mean, r.var))
    } else {
        Err(format!("snapshot looks blank: {}x{}, mean {:.0}, variance {:.0}", r.w, r.h, r.mean, r.var))
    }
}

// ---- i ----

fn check_i(ctx: &Ctx) -> Res {
    let store = new_store(ctx)?;
    let try_once = |dy_fix: bool, label: &str| -> Result<(bool, String, bool, usize, usize), String> {
        let c = cfg(ctx, label, Some(&store), std_opts())?;
        let wv = open(ctx, "hid", label, &c, true, None)?;
        load(&wv, &ctx.a(), "/input")?;
        let rects = json(&page_eval(&wv, "JSON.stringify({b: document.getElementById('b').getBoundingClientRect(), t: document.getElementById('t').getBoundingClientRect(), h: innerHeight})")?);
        let mid = |r: &Value| (r["x"].as_f64().unwrap_or(0.0) + r["width"].as_f64().unwrap_or(0.0) / 2.0, r["y"].as_f64().unwrap_or(0.0) + r["height"].as_f64().unwrap_or(0.0) / 2.0);
        // A never-shown window lays the page out shorter (spike 09): shift y by the missing height.
        let dy = if dy_fix { (500.0 - rects["h"].as_f64().unwrap_or(500.0)).max(0.0) } else { 0.0 };
        let (b, t) = (mid(&rects["b"]), mid(&rects["t"]));
        let (g0, u0) = (mac::GESTURES.load(Ordering::SeqCst), mac::UNTAGGED.load(Ordering::SeqCst));
        for (x, y) in [(b.0, b.1 + dy), (t.0, t.1 + dy)] {
            native(&wv, move |v| mac::mouse(v, x, y, true).and_then(|()| mac::mouse(v, x, y, false)))??;
            sleep(Duration::from_millis(200));
        }
        for (ch, code) in [("h", 4u16), ("i", 34)] {
            native(&wv, move |v| mac::key(v, ch, code, true).and_then(|()| mac::key(v, ch, code, false)))??;
            sleep(Duration::from_millis(100));
        }
        sleep(Duration::from_millis(400));
        let r = json(&page_eval(&wv, "JSON.stringify({ev: window.__ev, val: document.getElementById('t').value})")?);
        let _ = wv.close();
        let evs: Vec<Value> = r["ev"].as_array().cloned().unwrap_or_default();
        let clicked = evs.iter().any(|e| e["t"] == "click" && e["target"] == "b");
        let trusted = !evs.is_empty() && evs.iter().all(|e| e["trusted"] == true);
        Ok((clicked && r["val"] == "hi", format!("dy {dy}, typed {}, {} events", r["val"], evs.len()), trusted, mac::GESTURES.load(Ordering::SeqCst) - g0, mac::UNTAGGED.load(Ordering::SeqCst) - u0))
    };
    let mut notes = vec![];
    for (fix, label) in [(true, "i1"), (false, "i2")] {
        let (works, info, trusted, counted, untagged) = try_once(fix, label)?;
        notes.push(info.clone());
        if works {
            return if trusted && untagged == 0 {
                Ok(format!("native click and typed \"hi\" reached a hidden page in the new store ({info}); every event isTrusted; the gesture monitor saw {counted} of our events and {untagged} untagged"))
            } else {
                Err(format!("input arrived ({info}) but trusted={trusted}, untagged gestures={untagged} (monitor counted {counted})"))
            };
        }
    }
    Err(format!("click or typing did not reach the hidden page in either approach ({})", notes.join(" | ")))
}

// ---- j ----

fn b_kinds(ctx: &Ctx, tag: &str) -> Vec<String> {
    let mut v: Vec<String> = ctx.fx.find(|h: &Hit| h.host.starts_with("localhost")).iter().filter_map(|h| h.target.split_once(&format!("k={tag}-")).map(|x| x.1.to_string())).collect();
    v.sort();
    v.dedup();
    v
}

fn j_pass(ctx: &Ctx, tag: &str, lists: Vec<&'static str>, nav: Option<NavFn>) -> Result<(Vec<String>, Vec<String>), String> {
    let store = new_store(ctx)?;
    let c = cfg(ctx, tag, Some(&store), Opts { lists, script: false, none: true, spi: false })?;
    NAVLOG.lock().unwrap().clear();
    let wv = open(ctx, "hid", tag, &c, true, nav)?;
    load(&wv, &ctx.a(), &format!("/j?k={tag}"))?;
    // The main-frame redirect to B.
    go(&wv, &format!("{}/redirmain?h=localhost&k={tag}-main", ctx.a()))?;
    sleep(Duration::from_millis(1200));
    let log = NAVLOG.lock().unwrap().clone();
    let _ = wv.close();
    Ok((b_kinds(ctx, tag), log))
}

fn check_j(ctx: &Ctx) -> Res {
    let port = ctx.fx.port;
    let (control, _) = j_pass(ctx, "jc", vec![], None)?;
    let (listed, nav_log) = j_pass(ctx, "jl", vec!["one"], None)?;
    let deny: NavFn = Arc::new(move |u: &Url| u.host_str() == Some("127.0.0.1"));
    let (denied, denied_log) = j_pass(ctx, "jn", vec![], Some(deny))?;
    let (tp, _) = j_pass(ctx, "jt", vec!["tp"], None)?;
    let want = ["beacon", "fetch", "frame", "img", "main", "redir", "script", "ws", "xhr"];
    let saw_frame = denied_log.iter().any(|u| u.contains(&format!("localhost:{port}/frame?k=jn-frame"))) || nav_log.iter().any(|u| u.contains(&format!("localhost:{port}/frame?k=jl-frame")));
    let saw_redirect = denied_log.iter().any(|u| u.contains(&format!("localhost:{port}/echo?k=jn-main"))) || nav_log.iter().any(|u| u.contains(&format!("localhost:{port}/echo?k=jl-main")));
    println!("INFO j control (no list): B received {control:?}");
    println!("INFO j one-host list: B received {listed:?}");
    println!("INFO j on_navigation denying B: B received {denied:?}");
    println!("INFO j block-third-party list: B received {tp:?}");
    println!("INFO j on_navigation (one-host pass) saw: {:?}", nav_log.iter().filter(|u| u.contains("localhost")).collect::<Vec<_>>());
    println!("INFO j on_navigation (deny pass) saw: {:?}", denied_log.iter().filter(|u| u.contains("localhost")).collect::<Vec<_>>());
    println!("LIMIT j DNS prefetch and WebRTC are not tested here; spike 09 left them open and nothing in this spike closes them");
    let mut bad = vec![];
    let missing: Vec<_> = want.iter().filter(|w| !control.iter().any(|c| c == *w)).collect();
    if !missing.is_empty() {
        bad.push(format!("bad control: B never got {missing:?} without a list (so the test proves little)"));
    }
    if !listed.is_empty() {
        bad.push(format!("with the one-host list B still received {listed:?}"));
    }
    if !saw_frame {
        bad.push("on_navigation did not see the frame navigation to B".into());
    }
    if !saw_redirect {
        bad.push("on_navigation did not see the server redirect to B".into());
    }
    if bad.is_empty() {
        Ok(format!("one-host list: 0 of {} request kinds (frame, redirect, image, script, fetch, XHR, sendBeacon, WebSocket) reached B (control without a list: all {}); on_navigation sees the frame and the redirect. With on_navigation denying B instead, B still received {denied:?}; block-third-party list: B received {tp:?}", want.len(), control.len()))
    } else {
        Err(bad.join("; "))
    }
}

// ---- k ----

fn check_k(ctx: &Ctx) -> Res {
    let store = new_store(ctx)?;
    let c = cfg(ctx, "k", Some(&store), std_opts())?;
    let wv = open(ctx, "hid", "k", &c, true, None)?;
    go(&wv, &format!("{}/hang?k=k", ctx.a()))?;
    if !ctx.fx.wait_hit(|h| h.target.starts_with("/hang?k=k"), 5) {
        return Err("the in-flight request never reached the server".into());
    }
    sleep(Duration::from_millis(300));
    let (s0, f0, b0) = (STARTED.load(Ordering::SeqCst), FINISHED.load(Ordering::SeqCst), mac::BRIDGE.lock().unwrap().len());
    let t = Instant::now();
    let r = wv.close();
    drop(c);
    drop(store);
    let close_ms = t.elapsed().as_millis();
    let gone = ctx.app.get_webview("k").is_none();
    let t2 = Instant::now();
    let mut closed_ms = None;
    while t2.elapsed() < Duration::from_secs(3) {
        if ctx.fx.closed.lock().unwrap().iter().any(|(t, _)| t.starts_with("/hang?k=k")) {
            closed_ms = Some(t2.elapsed().as_millis());
            break;
        }
        sleep(Duration::from_millis(20));
    }
    sleep(Duration::from_secs(2));
    let (s1, f1, b1) = (STARTED.load(Ordering::SeqCst), FINISHED.load(Ordering::SeqCst), mac::BRIDGE.lock().unwrap().len());
    let mut bad = vec![];
    if r.is_err() || close_ms >= 1000 {
        bad.push(format!("close took {close_ms} ms ({r:?})"));
    }
    if !gone {
        bad.push("the view is still registered after close".into());
    }
    match closed_ms {
        None => bad.push("the server never saw the connection close within 3 s".into()),
        Some(m) if m >= 1000 => bad.push(format!("the server saw the close only after {m} ms")),
        _ => {}
    }
    if (s1, f1, b1) != (s0, f0, b0) {
        bad.push(format!("callbacks after close: page-load started {s0}->{s1}, finished {f0}->{f1}, bridge {b0}->{b1}"));
    }
    if bad.is_empty() {
        Ok(format!("closing a view and dropping its store during an in-flight load: close returned in {close_ms} ms, view gone, server saw the connection close {} ms later, no page-load or bridge callback in the next 2 s. Not covered (app code, not in the spike): open_url waiting, read_page settling, a confirm, a cookie copy at a test gate", closed_ms.unwrap_or(0)))
    } else {
        Err(bad.join("; "))
    }
}
