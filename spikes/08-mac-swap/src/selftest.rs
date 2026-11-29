// --selftest: one tab per check, one PASS or FAIL line each, exit 0 only if all pass.
use crate::fixture::{Fixture, HOST_A, HOST_B};
use crate::mac::{self, Cfg, Scripts};
use serde_json::Value;
use std::sync::atomic::Ordering;
use std::sync::mpsc::channel;
use std::sync::Arc;
use std::thread::{self, sleep};
use std::time::{Duration, Instant};
use tauri::webview::WebviewBuilder;
use tauri::{AppHandle, LogicalPosition, LogicalSize, Manager, WebviewUrl};

const NONE: Cfg = Cfg { swap_list: false, static_list: None, scripts: Scripts::None, bridge: false };
const T: Duration = Duration::from_secs(10);

struct Ctx {
    app: AppHandle,
    fx: Arc<Fixture>,
}

pub fn spawn(app: AppHandle, fx: Arc<Fixture>) {
    thread::spawn(move || {
        let ctx = Ctx { app, fx };
        let mut results: Vec<(&str, bool)> = Vec::new();
        let start = Instant::now();
        while mac::COMPILED.load(Ordering::SeqCst) < 3 && start.elapsed() < T {
            sleep(Duration::from_millis(50));
        }
        for e in mac::COMPILE_ERRORS.lock().unwrap().iter() {
            println!("INFO rule list compile error: {e}");
        }
        println!("INFO lists compiled: {}/3 in {} ms", mac::COMPILED.load(Ordering::SeqCst), start.elapsed().as_millis());
        let mut report = |name: &'static str, r: Result<String, String>| {
            let (word, msg) = match &r {
                Ok(m) => ("PASS", m),
                Err(m) => ("FAIL", m),
            };
            println!("{word} {name}: {msg}");
            results.push((name, r.is_ok()));
        };
        report("a (swap on navigation)", check_a(&ctx));
        report("b (Tauri scripts survive remove/re-add)", check_b(&ctx));
        report("c (page-world scriptlet, private-world bridge)", check_c(&ctx));
        let d = check_d(&ctx, Scripts::Dynamic);
        if d.is_err() {
            println!("INFO d fallback (one script, all hosts, keyed by host name): {:?}", check_d(&ctx, Scripts::Prefilled));
        }
        report("d (cross-origin iframe gets its own host's scriptlet)", d);
        report("e (list blocks ad URL, exception unblocks it)", check_e(&ctx));
        report("f (if-top-url exempts a whole site)", check_f(&ctx));
        let us = mac::INSTALL_US.lock().unwrap();
        let max = us.iter().max().copied().unwrap_or(0);
        println!("INFO on_navigation installs: {} calls, max {} us, mean {} us", us.len(), max, us.iter().sum::<u128>() / us.len().max(1) as u128);
        let ok = results.iter().all(|r| r.1);
        println!("{}", if ok { "ALL PASS" } else { "SOME FAILED" });
        ctx.app.exit(if ok { 0 } else { 1 });
    });
}

// ---- helpers ----

fn open(ctx: &Ctx, label: &str, cfg: Cfg, init: Option<&str>) -> Result<tauri::Webview, String> {
    let l = label.to_string();
    let mut b = WebviewBuilder::new(label, WebviewUrl::External("about:blank".parse().unwrap())).on_navigation(move |url| {
        mac::on_navigation(&l, url);
        true
    });
    if let Some(js) = init {
        b = b.initialization_script(js);
    }
    let win = ctx.app.get_window("main").ok_or("no window")?;
    let wv = win.add_child(b, LogicalPosition::new(0.0, 0.0), LogicalSize::new(800.0, 500.0)).map_err(|e| e.to_string())?;
    let (tx, rx) = channel();
    let l = label.to_string();
    wv.with_webview(move |pw| {
        mac::prepare(&l, pw.controller(), cfg, &[HOST_A, HOST_B]);
        let _ = tx.send(());
    })
    .map_err(|e| e.to_string())?;
    rx.recv_timeout(T).map_err(|_| "prepare did not run")?;
    Ok(wv)
}

fn close(ctx: &Ctx, wv: tauri::Webview) {
    let l = wv.label().to_string();
    let _ = wv.close();
    let _ = ctx.app.run_on_main_thread(move || mac::forget(&l));
}

fn go(wv: &tauri::Webview, url: &str) -> Result<(), String> {
    wv.navigate(url.parse().map_err(|_| "bad url")?).map_err(|e| e.to_string())
}

fn on_main(ctx: &Ctx, f: impl FnOnce() + Send + 'static) {
    let (tx, rx) = channel();
    let _ = ctx.app.run_on_main_thread(move || {
        f();
        let _ = tx.send(());
    });
    let _ = rx.recv_timeout(T);
}

// Poll the page until it says it is done and its name is `n`. Read with eval_with_callback.
fn result(wv: &tauri::Webview, n: &str) -> Result<(Value, Duration), String> {
    let start = Instant::now();
    let js = format!("(window.__done && window.__result.n === '{n}') ? JSON.stringify(window.__result) : null");
    while start.elapsed() < T {
        let (tx, rx) = channel();
        wv.eval_with_callback(js.clone(), move |s| {
            let _ = tx.send(s);
        })
        .map_err(|e| e.to_string())?;
        if let Ok(s) = rx.recv_timeout(Duration::from_secs(2)) {
            // The callback gives JSON of the returned string, so parse twice.
            if let Some(Ok(v)) = serde_json::from_str::<Value>(&s).ok().and_then(|v| v.as_str().map(serde_json::from_str::<Value>)) {
                return Ok((v, start.elapsed()));
            }
        }
        sleep(Duration::from_millis(20));
    }
    Err(format!("no result for {n} (page never finished)"))
}

fn report_of(ctx: &Ctx, n: &str) -> Result<Value, String> {
    let start = Instant::now();
    while start.elapsed() < T {
        if let Some(v) = ctx.fx.reports.lock().unwrap().iter().rev().find(|r| r["n"] == n) {
            return Ok(v.clone());
        }
        sleep(Duration::from_millis(30));
    }
    Err(format!("no report for {n}"))
}

// A page is right when the scriptlet written for THIS navigation ran (tag = host|path)
// and the ad was blocked on 127.0.0.1 (list attached) and loaded on localhost (list detached).
fn swap_ok(r: &Value) -> Result<(), String> {
    let (host, path) = (r["host"].as_str().unwrap_or(""), r["path"].as_str().unwrap_or(""));
    let want_tag = format!("{host}|{path}");
    if r["tag"] != want_tag.as_str() {
        return Err(format!("{} tag {} want {want_tag}", r["n"], r["tag"]));
    }
    let want_ad = host == HOST_B;
    if r["ad"] != want_ad {
        return Err(format!("{} on {host}: ad loaded={} want {want_ad}", r["n"], r["ad"]));
    }
    Ok(())
}

fn step(ctx: &Ctx, wv: &tauri::Webview, host: &str, path: &str, n: &str) -> Result<Duration, String> {
    go(wv, &ctx.fx.url(host, path))?;
    let (r, d) = result(wv, n)?;
    swap_ok(&r)?;
    Ok(d)
}

// ---- checks ----

fn check_a(ctx: &Ctx) -> Result<String, String> {
    let cfg = Cfg { swap_list: true, scripts: Scripts::Dynamic, ..NONE };
    let wv = open(ctx, "tab-a", cfg, None)?;
    let ms = std::cell::RefCell::new(Vec::<String>::new());
    let t = |what: &str, r: Result<Duration, String>| -> Result<(), String> {
        let d = r.map_err(|e| format!("{what}: {e}"))?;
        ms.borrow_mut().push(format!("{what} {}ms", d.as_millis()));
        Ok(())
    };
    let r = (|| {
        t("first load (list on)", step(ctx, &wv, HOST_A, "/page?n=a1", "a1"))?;
        t("swap to list off", step(ctx, &wv, HOST_B, "/page?n=a2", "a2"))?;
        // 302: starts on localhost (off), redirects to 127.0.0.1 (on). Then the other way round.
        t("302 off to on", step(ctx, &wv, HOST_B, &format!("/redir?h={HOST_A}&n=a3"), "a3"))?;
        t("302 on to off", step(ctx, &wv, HOST_A, &format!("/redir?h={HOST_B}&n=a4"), "a4"))?;
        // History: a3 final page was on 127.0.0.1, a4 on localhost. Back and forward must re-apply.
        wv.eval("history.back()").map_err(|e| e.to_string())?;
        let (r, d) = result(&wv, "a3").map_err(|e| format!("back: {e}"))?;
        swap_ok(&r).map_err(|e| format!("back: {e}"))?;
        ms.borrow_mut().push(format!("back {}ms", d.as_millis()));
        wv.eval("history.forward()").map_err(|e| e.to_string())?;
        let (r, d) = result(&wv, "a4").map_err(|e| format!("forward: {e}"))?;
        swap_ok(&r).map_err(|e| format!("forward: {e}"))?;
        ms.borrow_mut().push(format!("forward {}ms", d.as_millis()));
        // 5 fast navigations, no waiting, alternating hosts. Last one is on 127.0.0.1.
        let t0 = Instant::now();
        for i in 1..=5 {
            let h = if i % 2 == 1 { HOST_A } else { HOST_B };
            go(&wv, &ctx.fx.url(h, &format!("/page?n=fast{i}")))?;
        }
        let (r, _) = result(&wv, "fast5").map_err(|e| format!("fast: {e}"))?;
        swap_ok(&r).map_err(|e| format!("fast: {e}"))?;
        sleep(Duration::from_millis(500));
        for r in ctx.fx.reports.lock().unwrap().iter().filter(|r| r["n"].as_str().is_some_and(|n| n.starts_with("fast"))) {
            swap_ok(r).map_err(|e| format!("fast (a page that committed): {e}"))?;
        }
        ms.borrow_mut().push(format!("5 fast {}ms", t0.elapsed().as_millis()));
        Ok(())
    })();
    close(ctx, wv);
    r.map(|_| ms.borrow().join(", "))
}

fn check_b(ctx: &Ctx) -> Result<String, String> {
    let wv = open(ctx, "tab-b", NONE, Some("window.__init_marker = 'tauri-init';"))?;
    let read = |n: &str| -> Result<Value, String> {
        go(&wv, &ctx.fx.url(HOST_A, &format!("/page?n={n}")))?;
        Ok(result(&wv, n)?.0)
    };
    let r = (|| {
        let before = read("b0")?;
        let ctrl = {
            let l = "tab-b".to_string();
            on_main(ctx, move || mac::remove_all_scripts(&l));
            read("b1")?
        };
        let l = "tab-b".to_string();
        on_main(ctx, move || mac::restore_base(&l));
        let after = read("b2")?;
        let detail = format!(
            "marker before={} removed={} re-added={}; __TAURI_INTERNALS__ before={} removed={} re-added={}",
            before["marker"], ctrl["marker"], after["marker"], before["tauri"], ctrl["tauri"], after["tauri"]
        );
        if before["marker"] != "tauri-init" {
            return Err(format!("init script did not run at all. {detail}"));
        }
        if !ctrl["marker"].is_null() {
            return Err(format!("control: removeAllUserScripts did not remove it, so the test proves nothing. {detail}"));
        }
        if after["marker"] != "tauri-init" || after["tauri"] != before["tauri"] {
            return Err(detail);
        }
        Ok(detail)
    })();
    close(ctx, wv);
    r
}

fn check_c(ctx: &Ctx) -> Result<String, String> {
    let cfg = Cfg { scripts: Scripts::Dynamic, bridge: true, ..NONE };
    let wv = open(ctx, "tab-c", cfg, None)?;
    let r = (|| {
        go(&wv, &ctx.fx.url(HOST_A, &format!("/page?n=c&frame={HOST_B}")))?;
        let (page, _) = result(&wv, "c")?;
        if page["tag"].is_null() {
            return Err("scriptlet did not set a page global".into());
        }
        if page["bridge"] != "undefined" {
            return Err(format!("page world sees messageHandlers.bridge: {}", page["bridge"]));
        }
        let start = Instant::now();
        let want_main = format!("main=true host={HOST_A} body=");
        let want_frame = format!("main=false host={HOST_B} body=");
        loop {
            let msgs = mac::BRIDGE.lock().unwrap().clone();
            let main = msgs.iter().find(|m| m.starts_with(&want_main) && m.contains("n=c&frame"));
            let frame = msgs.iter().find(|m| m.starts_with(&want_frame));
            if let (Some(m), Some(f)) = (main, frame) {
                if !m.contains(r#"\"sawTag\":\"undefined\""#) && !m.contains(r#""sawTag":"undefined""#) {
                    return Err(format!("private world can see the page global: {m}"));
                }
                return Ok(format!("page tag={}, page bridge={}, main message ok, iframe message ok (frameInfo says main=false host={HOST_B}); {f}", page["tag"], page["bridge"]));
            }
            if start.elapsed() > T {
                return Err(format!("bridge messages missing. got: {msgs:?}"));
            }
            sleep(Duration::from_millis(50));
        }
    })();
    close(ctx, wv);
    r
}

fn check_d(ctx: &Ctx, scripts: Scripts) -> Result<String, String> {
    let n = if scripts == Scripts::Dynamic { "d" } else { "dfb" };
    let wv = open(ctx, "tab-d", Cfg { scripts, ..NONE }, None)?;
    let r = (|| {
        go(&wv, &ctx.fx.url(HOST_A, &format!("/page?n={n}&frame={HOST_B}")))?;
        let top = report_of(ctx, n)?;
        let frame = report_of(ctx, &format!("{n}-frame"))?;
        for (who, r) in [("top", &top), ("iframe", &frame)] {
            let host = r["host"].as_str().unwrap_or("");
            let tag = r["tag"].as_str().unwrap_or("");
            if !tag.starts_with(&format!("{host}|")) {
                return Err(format!("{who} on {host} got tag {tag:?}"));
            }
            if scripts == Scripts::Dynamic && tag != format!("{host}|{}", r["path"].as_str().unwrap_or("")) {
                return Err(format!("{who} tag {tag:?} is not for its own navigation"));
            }
        }
        Ok(format!("top tag={} iframe tag={}", top["tag"], frame["tag"]))
    })();
    close(ctx, wv);
    r
}

fn check_e(ctx: &Ctx) -> Result<String, String> {
    let control = open(ctx, "tab-e0", NONE, None)?;
    go(&control, &ctx.fx.url(HOST_A, "/page?n=e0&allow=0"))?;
    let c = result(&control, "e0");
    close(ctx, control);
    if c?.0["ad"] != true {
        return Err("control (no list): ad did not load, so the fixture is broken".into());
    }
    let wv = open(ctx, "tab-e", Cfg { static_list: Some("exc"), ..NONE }, None)?;
    let hits_before = ctx.fx.ad_hits.lock().unwrap().len();
    let r = (|| {
        go(&wv, &ctx.fx.url(HOST_A, "/page?n=e1&allow=0"))?;
        let blocked = result(&wv, "e1")?.0;
        let hits = ctx.fx.ad_hits.lock().unwrap().iter().skip(hits_before).filter(|h| h.contains("n=e1")).count();
        go(&wv, &ctx.fx.url(HOST_A, "/page?n=e2&allow=1"))?;
        let allowed = result(&wv, "e2")?.0;
        if blocked["ad"] != false || hits != 0 {
            return Err(format!("not blocked: ad={} server hits={hits}", blocked["ad"]));
        }
        if allowed["ad"] != true {
            return Err("exception rule did not unblock allow=1".into());
        }
        Ok("control loads; blocked (0 server hits); exception unblocks same file with allow=1".into())
    })();
    close(ctx, wv);
    r
}

fn check_f(ctx: &Ctx) -> Result<String, String> {
    let wv = open(ctx, "tab-f", Cfg { static_list: Some("top"), ..NONE }, None)?;
    let r = (|| {
        go(&wv, &ctx.fx.url(HOST_A, "/page?n=f1"))?;
        let other = result(&wv, "f1")?.0;
        go(&wv, &ctx.fx.url(HOST_B, "/page?n=f2"))?;
        let exempt = result(&wv, "f2")?.0;
        // Exempt top site embeds a frame from the blocked site: the frame's ad loads too.
        go(&wv, &ctx.fx.url(HOST_B, &format!("/page?n=f3&frame={HOST_A}")))?;
        let frame_in_exempt = report_of(ctx, "f3-frame")?;
        // Blocked top site embeds a frame from the exempt site: still blocked.
        go(&wv, &ctx.fx.url(HOST_A, &format!("/page?n=f4&frame={HOST_B}")))?;
        let frame_in_blocked = report_of(ctx, "f4-frame")?;
        let d = format!(
            "ad on 127.0.0.1 top={}, on localhost top={}, 127.0.0.1 iframe under localhost={}, localhost iframe under 127.0.0.1={}",
            other["ad"], exempt["ad"], frame_in_exempt["ad"], frame_in_blocked["ad"]
        );
        if other["ad"] == false && exempt["ad"] == true && frame_in_exempt["ad"] == true && frame_in_blocked["ad"] == false {
            Ok(d)
        } else {
            Err(d)
        }
    })();
    close(ctx, wv);
    r
}
