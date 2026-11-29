// --selftest: open 10 tabs, switch through them, close 5, print timings and RAM, exit 0.
use crate::{close, open_tab, switch, with_state};
use std::collections::HashSet;
use std::process::Command;
use std::thread::sleep;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};

const SITES: [&str; 10] = [
    "https://example.com",
    "https://www.wikipedia.org",
    "https://news.ycombinator.com",
    "https://github.com",
    "https://www.apple.com",
    "https://developer.mozilla.org",
    "https://www.bbc.com",
    "https://www.rust-lang.org",
    "https://tauri.app",
    "https://duckduckgo.com",
];

// (pid, rss in KB, command path) for every process, from `ps`.
fn ps_rows() -> Vec<(u32, u64, String)> {
    let out = Command::new("ps").args(["-axo", "pid=,rss=,comm="]).output().map(|o| o.stdout).unwrap_or_default();
    String::from_utf8_lossy(&out)
        .lines()
        .filter_map(|l| {
            let mut p = l.trim().splitn(3, char::is_whitespace);
            let pid = p.next()?.parse().ok()?;
            let rss = p.next()?.trim().parse().ok()?;
            Some((pid, rss, p.next()?.trim().to_string()))
        })
        .collect()
}

pub fn webkit_pids() -> HashSet<u32> {
    ps_rows().into_iter().filter(|r| r.2.contains("com.apple.WebKit.")).map(|r| r.0).collect()
}

fn ram_line(baseline: &HashSet<u32>) -> String {
    let me = std::process::id();
    let rows = ps_rows();
    let mb = |kb: u64| kb as f64 / 1024.0;
    let app: u64 = rows.iter().filter(|r| r.0 == me).map(|r| r.1).sum();
    let wk: Vec<_> = rows.iter().filter(|r| r.2.contains("com.apple.WebKit.") && !baseline.contains(&r.0)).collect();
    let wk_kb: u64 = wk.iter().map(|r| r.1).sum();
    format!(
        "RAM app={:.0} MB, WebKit={:.0} MB ({} procs), total={:.0} MB",
        mb(app),
        mb(wk_kb),
        wk.len(),
        mb(app + wk_kb)
    )
}

fn tab_title(app: &AppHandle, id: u32) -> String {
    with_state(app, |i| i.tabs.iter().find(|t| t.id == id).map(|t| t.title.clone()).unwrap_or_default())
}

fn is_loaded(app: &AppHandle, id: u32) -> bool {
    with_state(app, |i| i.tabs.iter().find(|t| t.id == id).is_some_and(|t| t.loaded))
}

pub fn spawn(app: AppHandle, baseline: HashSet<u32>) {
    std::thread::spawn(move || {
        let t0 = Instant::now();
        let log = |s: String| println!("[{:6.2}s] {s}", t0.elapsed().as_secs_f64());
        let mut ids = vec![];

        for url in SITES {
            let s = Instant::now();
            match open_tab(&app, url) {
                Ok(id) => {
                    log(format!("open tab {id} {url} ({:.0} ms)", s.elapsed().as_secs_f64() * 1000.0));
                    ids.push((id, url, Instant::now()));
                }
                Err(e) => log(format!("FAIL open {url}: {e}")),
            }
        }

        for (id, url, opened) in &ids {
            while !is_loaded(&app, *id) && opened.elapsed() < Duration::from_secs(20) {
                sleep(Duration::from_millis(100));
            }
            let state = if is_loaded(&app, *id) { "loaded" } else { "NOT LOADED after 20 s" };
            log(format!("tab {id} {url}: {state} ({:.1} s) title={:?}", opened.elapsed().as_secs_f64(), tab_title(&app, *id)));
        }
        log(ram_line(&baseline));

        // Proof for the hooks: did the init script run, and is Tauri IPC closed to a tab?
        if let Some((id, _, _)) = ids.first() {
            let probe = "(async()=>{let ipc='none';if(window.__TAURI_INTERNALS__){try{await window.__TAURI_INTERNALS__.invoke('list_tabs');ipc='OPEN'}catch(e){ipc='DENIED'}}document.title='PROBE inj='+document.documentElement.dataset.injected+' ipc='+ipc})()";
            if let Some(w) = app.get_webview(&format!("tab-{id}")) {
                let _ = w.eval(probe);
            }
            sleep(Duration::from_secs(2));
            log(format!("probe tab {id}: {}", tab_title(&app, *id)));
        }

        for (id, _, _) in &ids {
            let s = Instant::now();
            let r = switch(&app, *id);
            log(format!("switch to tab {id}: {r:?} ({:.0} ms)", s.elapsed().as_secs_f64() * 1000.0));
            sleep(Duration::from_secs(1));
        }

        for (id, _, _) in ids.iter().take(5) {
            let s = Instant::now();
            let r = close(&app, *id);
            log(format!("close tab {id}: {r:?} ({:.0} ms)", s.elapsed().as_secs_f64() * 1000.0));
        }
        sleep(Duration::from_secs(2)); // let WebKit release the closed tabs
        log(ram_line(&baseline));
        log("done".into());
        app.exit(0);
    });
}
