//! `apw13 measure`: checks m, n, o, r (unpaired) and u. Hidden, no pairing, no code, no login.
//! Throwaway data in /tmp/iron-spike13-measure.*, deleted at the end. Ali's own Chrome is never touched.
use crate::sys::{self, Proc, HELPER};
use crate::{chrome_tree, crx, say, zip, StandIn};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

type Results = BTreeMap<&'static str, (&'static str, String)>;

fn res(r: &mut Results, k: &'static str, ok: &'static str, t: String) {
    say(format!("  [{k}] {ok} {t}"));
    r.insert(k, (ok, t));
}

fn mb(kb: u64) -> f64 {
    kb as f64 / 1024.0
}

pub fn run() -> i32 {
    let rundir = sys::tempdir("measure").unwrap();
    let marker = rundir.display().to_string();
    say(format!("throwaway folder: {marker}"));
    let ali_chrome = Command::new("/usr/bin/pgrep").args(["-x", "Google Chrome"]).output().map(|o| !o.stdout.is_empty()).unwrap_or(false);
    say(format!("Ali's own Chrome running now: {ali_chrome} (never touched)"));
    let helpers_before: HashSet<i32> = sys::ps().into_iter().filter(|p| p.cmd.contains(HELPER)).map(|p| p.pid).collect();
    let sampler = sys::Sampler::start(marker.clone());
    let mut r = Results::new();
    let mut n_run = 0;
    let mut next = || {
        n_run += 1;
        let d = rundir.join(format!("run{n_run}"));
        std::fs::create_dir(&d).unwrap();
        d
    };

    // ---- m ----
    say("== m (download, CRX3 proofs, refusals) ==");
    let cache = crate::cache_path();
    std::fs::create_dir_all(cache.parent().unwrap()).unwrap();
    let t = Instant::now();
    let fetched = crx::fetch();
    let dl_secs = t.elapsed().as_secs_f64();
    let m_ok;
    let mut m_txt = String::new();
    match fetched.as_ref().map_err(|e| e.clone()).and_then(|b| crx::store_cache(&cache, b).map(|v| (b, v))) {
        Ok((b, v)) => {
            say(format!("  fresh download {} bytes in {dl_secs:.2} s, {} proofs all verified (Security.framework), developer key -> {}, Web Store publisher proof present, sha256 {}", b.len(), v.proofs, crx::EXT_ID, v.sha256));
            m_txt += &format!("fresh CRX {} bytes, {} of {} proofs verified, key hashes to {}, publisher proof present", b.len(), v.proofs, v.proofs, crx::EXT_ID);
            let cases = crx::refusal_cases(b);
            let mut bad = vec![];
            for (name, x) in &cases {
                say(format!("    refuse {name}: {}", match x { Err(e) => format!("refused ({e})"), Ok(_) => "ACCEPTED".into() }));
                if x.is_ok() {
                    bad.push(*name);
                }
            }
            let tc = crx::tampered_cache_case(b, &rundir);
            say(format!("    refuse tampered cache file: {}", tc.as_ref().err().map(|e| format!("refused ({e})")).unwrap_or("ACCEPTED".into())));
            // End to end: a stand-in given a tampered cache must stop before unpacking or starting Chrome.
            let d = next();
            let tp = d.join("tampered.crx");
            let mut tb = b.clone();
            let at = tb.len() / 2;
            tb[at] ^= 1;
            std::fs::write(&tp, &tb).unwrap();
            let before: HashSet<i32> = sys::tree(&[], Some(&marker)).iter().map(|p| p.pid).collect();
            let e2e = StandIn::start(&d, &tp);
            let started_chrome = sys::tree(&[], Some(&marker)).iter().any(|p| !before.contains(&p.pid) && p.cmd.starts_with(sys::CHROME));
            let left: Vec<_> = std::fs::read_dir(&d).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| n != "tampered.crx").collect();
            let e2e_refused = match e2e {
                Err((msg, ch)) => {
                    if let Some(mut c) = ch {
                        let _ = c.wait();
                    }
                    say(format!("    stand-in with a tampered cache: refused (\"{msg}\"), Chrome started: {started_chrome}, files made: {left:?}"));
                    !started_chrome && left.is_empty()
                }
                Ok(s) => {
                    s.stop();
                    false
                }
            };
            m_ok = bad.is_empty() && tc.is_err() && e2e_refused;
            m_txt += &format!("; {} of {} damaged or forged copies refused{}; tampered cache refused at load: {}; stand-in with it loads nothing (no Chrome, no files): {e2e_refused}. Same cases run in cargo test", cases.len() - bad.len(), cases.len(), if bad.is_empty() { String::new() } else { format!(" (ACCEPTED: {bad:?})") }, tc.is_err());
        }
        Err(e) => {
            m_ok = false;
            m_txt = format!("download or check failed: {e}");
        }
    }
    res(&mut r, "m", if m_ok { "PASS" } else { "FAIL" }, m_txt);

    // ---- n, o, u (first start) ----
    say("== n (zip refusals, unpack, load over the pipe) ==");
    let zc = zip::refusal_cases();
    let zd = rundir.join("ziptest");
    std::fs::create_dir(&zd).unwrap();
    let mut zbad = vec![];
    for (i, (name, z)) in zc.iter().enumerate() {
        let out = zd.join(format!("o{i}"));
        let x = zip::unpack(z, &out);
        say(format!("    refuse zip with {name}: {}", x.as_ref().err().map(|e| format!("refused ({e})")).unwrap_or("ACCEPTED".into())));
        if x.is_ok() || out.exists() {
            zbad.push(*name);
        }
    }
    let wrote_any = std::fs::read_dir(&zd).unwrap().count() > 0;
    let mut starts = vec![];
    let mut u_lines = vec![];
    let first = start_and_measure(&next(), &cache, &marker, &sampler, &mut u_lines, true);
    let mut n_ok = zbad.is_empty() && !wrote_any;
    let mut n_txt = format!("{} of {} bad zips refused, nothing written for any of them", zc.len() - zbad.len(), zc.len());
    match &first {
        Some((s, _)) => {
            let rd = &s.ready;
            let up = &rd["unpacked"];
            let load_ok = rd["ext_id"] == crx::EXT_ID && up["mode"] == "700" && rd["profile_mode"] == "700" && rd["info"]["hello"] == true && rd["info"]["port"] == true;
            n_ok &= load_ok;
            n_txt += &format!(
                "; real archive: {} files, {} folders, {} bytes into a new folder mode {} (profile {}), every file hashed again against the verified zip right before the load ({:.0} ms); Extensions.loadUnpacked over the pipe -> {}; worker attached, bridge added, Apple's helper said Hello: {}",
                up["files"], up["dirs"], up["bytes"], up["mode"].as_str().unwrap_or("?"), rd["profile_mode"].as_str().unwrap_or("?"), up["recheck_ms"].as_f64().unwrap_or(-1.0), rd["ext_id"], rd["info"]["hello"]
            );
        }
        None => {
            n_ok = false;
            n_txt += "; the stand-in did not start";
        }
    }
    res(&mut r, "n", if n_ok { "PASS" } else { "FAIL" }, n_txt);

    say("== o (no attach point) ==");
    match first {
        Some((mut s, numbers)) => {
            starts.push(numbers);
            let (ok, txt) = check_o(&mut s, &marker, &sampler);
            res(&mut r, "o", ok, txt);
            let t = Instant::now();
            let tr: Vec<i32> = chrome_tree(s.chrome_pid()).iter().map(|p| p.pid).collect();
            let st = s.stop();
            let gone = wait_gone(&tr, 5.0);
            for p in sys::ps().iter().filter(|p| gone.contains(&p.pid)) {
                say(format!("    left after stop: {} ppid {} {}", p.pid, p.ppid, p.cmd.chars().take(160).collect::<String>()));
            }
            say(format!("  clean stop: stand-in says {:.2} s, whole tree gone after {:.2} s (leftover {})", st.as_ref().and_then(|v| v["secs"].as_f64()).unwrap_or(-1.0), t.elapsed().as_secs_f64(), gone.len()));
            u_lines.push(format!("clean stop {:.2} s, {} left", t.elapsed().as_secs_f64(), gone.len()));
        }
        None => res(&mut r, "o", "FAIL", "unresolved: the stand-in did not start".into()),
    }

    // ---- u: a second start for the numbers ----
    say("== u (second start) ==");
    if let Some((s, numbers)) = start_and_measure(&next(), &cache, &marker, &sampler, &mut u_lines, true) {
        starts.push(numbers);
        s.stop();
    }

    // ---- r: kill -9 of the stand-in, unpaired ----
    say("== r (kill -9 of the stand-in, unpaired) ==");
    match start_and_measure(&next(), &cache, &marker, &sampler, &mut vec![], false) {
        Some((mut s, _)) => {
            let snap: Vec<Proc> = chrome_tree(s.chrome_pid());
            let helper = snap.iter().any(|p| p.cmd.contains(HELPER));
            let pids: Vec<i32> = snap.iter().map(|p| p.pid).collect();
            let names: HashMap<i32, String> = snap.iter().map(|p| (p.pid, kind(&p.cmd))).collect();
            let t = Instant::now();
            unsafe { libc::kill(s.pid(), libc::SIGKILL) };
            let _ = s.child.wait();
            let mut gone_at: HashMap<i32, f64> = HashMap::new();
            while t.elapsed() < Duration::from_secs(10) && gone_at.len() < pids.len() {
                for p in &pids {
                    if !gone_at.contains_key(p) && !sys::alive(*p) {
                        gone_at.insert(*p, t.elapsed().as_secs_f64());
                    }
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            let last = gone_at.values().cloned().fold(0.0, f64::max);
            let left: Vec<String> = pids.iter().filter(|p| !gone_at.contains_key(p)).map(|p| format!("{p} {}", names[p])).collect();
            let helper_t = snap.iter().find(|p| p.cmd.contains(HELPER)).and_then(|p| gone_at.get(&p.pid)).cloned();
            let chrome_t = gone_at.get(&s.chrome_pid()).cloned();
            for p in &pids {
                say(format!("    {:>6} {:<28} gone at {}", p, names[p], gone_at.get(p).map(|x| format!("{x:.2} s")).unwrap_or("STILL ALIVE".into())));
            }
            // Clean up only after the measurement (never before): sweep by folder, then any helper we recorded.
            let swept = sys::sweep(&marker);
            for p in &snap {
                if p.cmd.contains(HELPER) && sys::alive(p.pid) && sys::ps().iter().any(|q| q.pid == p.pid && q.cmd.contains(HELPER)) {
                    unsafe { libc::kill(p.pid, libc::SIGKILL) };
                }
            }
            let ok = helper && left.is_empty() && last <= 2.0;
            res(
                &mut r,
                "r",
                if ok { "PASS" } else { "FAIL" },
                format!(
                    "unpaired. kill -9 of the stand-in (Chrome in its own process group, so only pipe EOF can end it): {} processes in Chrome's tree incl. Apple's helper ({helper}); Chrome main gone at {}, Apple's helper at {}, last at {last:.2} s (limit 2 s); left after 10 s: {left:?}; sweep afterwards killed {}",
                    pids.len(),
                    chrome_t.map(|x| format!("{x:.2} s")).unwrap_or("never".into()),
                    helper_t.map(|x| format!("{x:.2} s")).unwrap_or("never".into()),
                    swept.len()
                ),
            );
        }
        None => res(&mut r, "r", "FAIL", "unresolved: the stand-in did not start".into()),
    }

    // ---- u verdict ----
    let st = sampler.end();
    let (focus_ok, focus_txt) = st.verdict();
    for f in &st.front_changes {
        say(format!("  frontmost at +{:.1} s: pid {:?}{}", f.0, f.1, if f.2 { "  <== ours" } else { "" }));
    }
    let worst = |f: fn(&Numbers) -> f64| starts.iter().map(f).fold(0.0, f64::max);
    let u_ok = starts.len() == 2 && focus_ok && worst(|n| n.footprint) < 300.0 && worst(|n| n.cpu) < 2.0 && worst(|n| n.total) < 5.0;
    res(
        &mut r,
        "u",
        if u_ok { "PASS" } else if starts.len() == 2 && focus_ok { "FAIL" } else { "FAIL" },
        format!("{}. Targets: footprint < 300 MB, idle CPU averaged over 15 to 45 s after ready < 2%, ready < 5 s, no window, Dock icon or focus change. Focus: {focus_txt}", u_lines.join("; ")),
    );

    // ---- cleanup ----
    let swept = sys::sweep(&marker);
    let _ = std::fs::remove_dir_all(&rundir);
    let left = sys::tree(&[], Some(&marker));
    let new_helpers: Vec<i32> = sys::ps().into_iter().filter(|p| p.cmd.contains(HELPER) && !helpers_before.contains(&p.pid)).map(|p| p.pid).collect();
    let ups: Vec<String> = sys::ps().into_iter().filter(|p| p.cmd.contains("GoogleUpdater")).map(|p| p.cmd.split_whitespace().skip(1).take(2).collect::<Vec<_>>().join(" ")).collect();
    say(format!("Google's updater: woken by our Chrome during this run: {}; GoogleUpdater processes running now (launchd's, they exit on their own, not killed): {ups:?}", crate::UPDATER_SEEN.load(std::sync::atomic::Ordering::Relaxed)));
    say(format!("cleanup: final sweep killed {}, throwaway folder removed: {}, processes left with our folder: {}, Apple helpers that were not there before: {new_helpers:?}", swept.len(), !rundir.exists(), left.len()));
    say("\n== RESULT ==");
    for k in ["m", "n", "o", "r", "u"] {
        let (v, t) = r.get(k).cloned().unwrap_or(("FAIL", "did not run (unresolved)".into()));
        say(format!("{k} {v}: {t}"));
    }
    say("p q r(paired) s t: need Ali, run ./run.sh ali");
    0
}

fn kind(cmd: &str) -> String {
    if cmd.contains(HELPER) {
        "Apple's helper".into()
    } else if cmd.contains("crashpad") {
        "crashpad".into()
    } else if let Some(t) = cmd.split("--type=").nth(1) {
        format!("Chrome {}", t.split(' ').next().unwrap_or(""))
    } else if cmd.starts_with(sys::CHROME) {
        "Chrome main".into()
    } else {
        cmd.chars().take(28).collect()
    }
}

pub struct Numbers {
    footprint: f64,
    cpu: f64,
    total: f64,
}

/// Start a stand-in; if `numbers`, print and record RAM, CPU and start time for u.
fn start_and_measure(d: &Path, cache: &Path, marker: &str, sampler: &sys::Sampler, lines: &mut Vec<String>, numbers: bool) -> Option<(StandIn, Numbers)> {
    let s = match StandIn::start(d, cache) {
        Ok(s) => s,
        Err((e, ch)) => {
            say(format!("  stand-in failed: {e}"));
            if let Some(mut c) = ch {
                let _ = c.kill();
                let _ = c.wait();
            }
            sys::sweep(marker);
            return None;
        }
    };
    sampler.add([s.pid(), s.chrome_pid()]);
    let rd = &s.ready;
    say(format!(
        "  ready: total {:.2} s (check + unpack + Chrome + load + worker + Hello), Chrome up {:.2} s, ready {:.2} s after spawn; {}",
        rd["secs_total"].as_f64().unwrap_or(-1.0),
        rd["secs_chrome"].as_f64().unwrap_or(-1.0),
        rd["secs_ready_after_spawn"].as_f64().unwrap_or(-1.0),
        rd["chrome"]
    ));
    let mut n = Numbers { footprint: 0.0, cpu: 0.0, total: rd["secs_total"].as_f64().unwrap_or(99.0) };
    if numbers {
        std::thread::sleep(Duration::from_secs(5));
        let t = chrome_tree(s.chrome_pid());
        sampler.add(t.iter().map(|p| p.pid));
        let pids: Vec<i32> = t.iter().map(|p| p.pid).collect();
        let c0: HashMap<i32, f64> = t.iter().map(|p| (p.pid, p.cpu_s)).collect();
        let fp = sys::footprint_mb(&pids, d).unwrap_or(-1.0);
        std::thread::sleep(Duration::from_secs(10));
        let tm = chrome_tree(s.chrome_pid());
        let warm = tm.iter().filter_map(|p| c0.get(&p.pid).map(|c| (p.cpu_s - c).max(0.0))).sum::<f64>() / 10.0 * 100.0;
        // Idle = the 30 s average from 15 to 45 s after ready (the coordinator's pick, told to Ali).
        // The first 10 s are start-up settling (about 4% here, with or without the keep-alive).
        let mut prev: HashMap<i32, f64> = tm.iter().map(|p| (p.pid, p.cpu_s)).collect();
        let (mut wins, mut total) = (vec![], 0.0);
        let mut t1 = Vec::new();
        for _ in 0..3 {
            std::thread::sleep(Duration::from_secs(10));
            t1 = chrome_tree(s.chrome_pid());
            let w: f64 = t1.iter().filter_map(|p| prev.get(&p.pid).map(|c| (p.cpu_s - c).max(0.0))).sum();
            wins.push(w / 10.0 * 100.0);
            total += w;
            prev = t1.iter().map(|p| (p.pid, p.cpu_s)).collect();
        }
        let cpu = total / 30.0 * 100.0;
        let c0 = prev;
        let rss: u64 = t1.iter().map(|p| p.rss_kb).sum();
        let helper: Vec<&Proc> = t1.iter().filter(|p| p.cmd.contains(HELPER)).collect();
        let me = sys::ps().into_iter().find(|p| p.pid == s.pid()).map(|p| p.rss_kb).unwrap_or(0);
        let parent_ok = helper.first().is_some_and(|h| h.ppid == s.chrome_pid());
        let line = format!(
            "start: ready {:.2} s; tree {} procs, footprint {fp:.0} MB, RSS sum {:.0} MB (double counts shared pages), Apple's helper {} MB RSS (child of Chrome: {parent_ok}), CPU {warm:.1}% at 5 to 15 s after ready (settling), idle CPU {cpu:.2}% averaged over 15 to 45 s (10 s windows {:.1?}%; 2 s keep-alive on), stand-in itself {:.0} MB RSS",
            n.total,
            t1.len(),
            mb(rss),
            helper.iter().map(|p| mb(p.rss_kb).round()).sum::<f64>(),
            wins,
            mb(me)
        );
        say(format!("  {line}"));
        let mut by_rss: Vec<&Proc> = t1.iter().collect();
        by_rss.sort_by_key(|p| std::cmp::Reverse(p.rss_kb));
        let mut by_cpu: Vec<(f64, &Proc)> = t1.iter().filter_map(|p| c0.get(&p.pid).map(|c| ((p.cpu_s - c).max(0.0) / 10.0 * 100.0, p))).collect();
        by_cpu.sort_by(|a, b| b.0.total_cmp(&a.0));
        say(format!("    biggest RSS: {}", by_rss.iter().take(4).map(|p| format!("{} {:.0} MB", kind(&p.cmd), mb(p.rss_kb))).collect::<Vec<_>>().join(", ")));
        say(format!("    busiest (last 10 s window): {}", by_cpu.iter().take(4).map(|(c, p)| format!("{} {c:.1}%", kind(&p.cmd))).collect::<Vec<_>>().join(", ")));
        lines.push(line);
        n.footprint = fp;
        n.cpu = cpu;
    }
    Some((s, n))
}

fn wait_gone(pids: &[i32], secs: f64) -> Vec<i32> {
    let t = Instant::now();
    while t.elapsed().as_secs_f64() < secs && pids.iter().any(|p| sys::alive(*p)) {
        std::thread::sleep(Duration::from_millis(20));
    }
    pids.iter().copied().filter(|p| sys::alive(*p)).collect()
}

fn targets(s: &mut StandIn) -> Vec<(String, String)> {
    let v = s.ask(serde_json::json!({"op": "targets"}), "targets", 15.0).unwrap_or_default();
    v["targets"].as_array().into_iter().flatten().map(|t| (t["type"].as_str().unwrap_or("").to_string(), t["url"].as_str().unwrap_or("").to_string())).collect()
}

fn check_o(s: &mut StandIn, marker: &str, sampler: &sys::Sampler) -> (&'static str, String) {
    let t = chrome_tree(s.chrome_pid());
    let mut pids: Vec<i32> = t.iter().map(|p| p.pid).collect();
    pids.push(s.pid());
    let tcp = sys::tcp_listeners(&pids);
    let udp = sys::udp_unconnected(&pids);
    let inet = sys::inet_all(&pids);
    let unix = sys::unix_sockets(&pids);
    let profile = Path::new(s.ready["unpacked"]["dir"].as_str().unwrap_or("/nonexistent")).parent().unwrap().join("profile");
    let dtap = find_named(Path::new(marker), "DevToolsActivePort");
    let singleton: Vec<String> = ["SingletonSocket", "SingletonLock", "SingletonCookie"].iter().filter(|n| profile.join(n).symlink_metadata().is_ok()).map(|n| n.to_string()).collect();
    let python = t.iter().any(|p| p.cmd.to_lowercase().contains("python"));
    let apw_sock = find_named(Path::new(marker), "apw.sock").len() + unix.iter().filter(|l| l.contains("apw.sock")).count();
    say(format!("  tree {} procs; TCP listeners {}; UDP sockets with no peer {}; all inet sockets {} (outbound to Google expected); unix sockets {}", t.len(), tcp.len(), udp.len(), inet.len(), unix.len()));
    for l in tcp.iter().chain(udp.iter()) {
        say(format!("    listener: {l}"));
    }
    for l in inet.iter().take(12) {
        say(format!("    inet: {}", l.split_whitespace().skip(7).collect::<Vec<_>>().join(" ")));
    }
    let unix_named: Vec<String> = unix.iter().filter_map(|l| l.split_whitespace().nth(8).filter(|n| n.starts_with('/')).map(String::from)).collect();
    say(format!("  DevToolsActivePort files: {dtap:?}; singleton entries in the profile: {singleton:?}; named unix sockets: {unix_named:?}"));
    // Second launch on the same profile: headless first (what an attacker would do), then normal.
    let port = (9333..9400).find(|p| sys::port_listener(*p).is_empty()).unwrap_or(9333);
    // The second launch also forwards a URL and --load-extension=<a folder of ours>, to see what
    // a same-user process can push into the running (later paired) Chrome through its singleton.
    let probe = profile.parent().unwrap().join("probe-ext");
    std::fs::create_dir(&probe).unwrap();
    std::fs::write(probe.join("manifest.json"), r#"{"manifest_version":3,"name":"iron13 probe","version":"1","background":{"service_worker":"bg.js"}}"#).unwrap();
    std::fs::write(probe.join("bg.js"), "// spike 13 probe: does nothing\n").unwrap();
    let probe_url = "http://127.0.0.1:9/iron13-singleton-probe";
    let extra = vec![format!("--load-extension={}", probe.display()), probe_url.to_string()];
    let t0 = targets(s);
    let (h_exit, h_port, h_killed) = second_launch(&profile, port, true, &extra, sampler);
    say(format!("  second Chrome, headless, --remote-debugging-port={port}: exited after {}, port opened: {h_port}, had to be killed: {h_killed}", h_exit.map(|x| format!("{x:.2} s")).unwrap_or("-".into())));
    let (n_exit, n_port, n_killed, n_ran) = if h_exit.is_some() && !h_port {
        let (a, b, c) = second_launch(&profile, port, false, &extra, sampler);
        say(format!("  second Chrome, normal (no --headless), --remote-debugging-port={port}: exited after {}, port opened: {b}, had to be killed: {c}", a.map(|x| format!("{x:.2} s")).unwrap_or("-".into())));
        (a, b, c, true)
    } else {
        say("  normal second launch skipped: the headless one did not hand off, a normal one could open a window");
        (None, false, false, false)
    };
    let dtap2 = find_named(Path::new(marker), "DevToolsActivePort");
    std::thread::sleep(Duration::from_secs(2));
    let t1 = targets(s);
    let new: Vec<&(String, String)> = t1.iter().filter(|t| !t0.contains(t)).collect();
    let url_opened = new.iter().any(|t| t.1.contains("iron13-singleton-probe"));
    let other_ext = new.iter().any(|t| t.1.starts_with("chrome-extension://") && !t.1.contains(crx::EXT_ID));
    for t in &t1 {
        say(format!("    target after: {} {}", t.0, t.1));
    }
    say(format!("  targets before the second launches: {}, after: {}; new: {new:?}; forwarded URL opened a tab: {url_opened}; an extension other than Apple's appeared: {other_ext}", t0.len(), t1.len()));
    let still_running = sys::alive(s.chrome_pid());
    let ok = !other_ext && !t0.is_empty() && tcp.is_empty() && udp.is_empty() && dtap.is_empty() && dtap2.is_empty() && !python && apw_sock == 0 && h_exit.is_some() && !h_port && !h_killed && n_ran && n_exit.is_some() && !n_port && !n_killed && still_running;
    let verdict = if !ok { "FAIL" } else if url_opened { "RISK" } else { "PASS" };
    (
        verdict,
        format!(
            "TCP listeners in the tree: {}, UDP with no peer: {}, DevToolsActivePort: {} (before) / {} (after the second launches), Python: {python}, apw.sock: {apw_sock}. Second Chrome on the same profile with --remote-debugging-port={port}: headless {} with no port ({}); normal {} with no port ({}); our Chrome still running: {still_running}. Note: the profile has {:?} (Chrome's own one-instance socket; the second launch talks to it and exits). Through it, a same-user process forwarded a URL and --load-extension: URL opened a tab in our Chrome: {url_opened}; its extension loaded: {other_ext}. {} outbound inet sockets (Google), not listeners",
            tcp.len(),
            udp.len(),
            dtap.len(),
            dtap2.len(),
            h_exit.map(|x| format!("exited in {x:.2} s")).unwrap_or("did NOT exit".into()),
            !h_port,
            n_exit.map(|x| format!("exited in {x:.2} s")).unwrap_or(if n_ran { "did NOT exit".into() } else { "not run".into() }),
            !n_port,
            singleton,
            inet.len() - udp.len()
        ),
    )
}

fn find_named(dir: &Path, name: &str) -> Vec<String> {
    let mut out = vec![];
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if e.file_name() == name {
                out.push(p.display().to_string());
            }
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                out.extend(find_named(&p, name));
            }
        }
    }
    out
}

/// (exited after, port opened, had to be killed). Watched by the sampler; killed at 5 s.
fn second_launch(profile: &Path, port: u16, headless: bool, extra: &[String], sampler: &sys::Sampler) -> (Option<f64>, bool, bool) {
    use std::os::unix::process::CommandExt;
    let mut c = Command::new(sys::CHROME);
    if headless {
        c.arg("--headless=new");
    }
    c.arg(format!("--user-data-dir={}", profile.display()))
        .arg(format!("--remote-debugging-port={port}"))
        .args(["--no-first-run", "--no-default-browser-check"])
        .args(extra)
        .env_clear()
        .env("HOME", std::env::var("HOME").unwrap())
        .env("LANG", "en_US.UTF-8")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    let Ok(mut ch) = c.spawn() else { return (None, false, false) };
    sampler.add([ch.id() as i32]);
    let t = Instant::now();
    let (mut exited, mut port_open) = (None, false);
    while t.elapsed() < Duration::from_secs(5) {
        port_open |= !sys::port_listener(port).is_empty();
        if exited.is_none() {
            if let Ok(Some(_)) = ch.try_wait() {
                exited = Some(t.elapsed().as_secs_f64());
            }
        } else if t.elapsed().as_secs_f64() > exited.unwrap() + 1.0 {
            break; // one more second of watching the port after it handed off
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let killed = exited.is_none();
    if killed {
        unsafe { libc::killpg(ch.id() as i32, libc::SIGKILL) };
        let _ = ch.wait();
    }
    (exited, port_open, killed)
}
