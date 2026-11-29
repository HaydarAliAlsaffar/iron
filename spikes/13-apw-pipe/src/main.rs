//! Spike 13 (Phase 5 gate): Apple's iCloud Passwords extension in a hidden Chrome driven over
//! --remote-debugging-pipe, from Rust. See docs/PHASE5-PLAN.md section 1 and docs/SPIKES.md 13.
//!   apw13 measure            checks m, n, o, r (unpaired), u. No pairing, no login, no code.
//!   apw13 ali                checks p, q, r (paired), s, t with Ali at the keyboard.
//!   apw13 standin <dir> <crx> the Iron stand-in (started by the two above).
//!   apw13 touchid can|ask    LocalAuthentication, run inside the ad-hoc .app.
//!   apw13 filltest           the WKWebView fill against the fixture with a random value (no Apple code).
//!   apw13 searchtest         one disk search moment with positive controls (no canary exists).
mod ali;
mod cdp;
mod crx;
mod fixture;
mod measure;
mod search;
mod sec;
mod standin;
mod sys;
mod touchid;
mod web;
mod zip;

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

pub fn spike_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}
pub fn cache_path() -> PathBuf {
    spike_dir().join("build/cache/apple.crx")
}

pub fn say(s: impl AsRef<str>) {
    println!("{}", s.as_ref());
    let _ = std::io::stdout().flush();
}

/// A running stand-in, seen from the supervisor.
pub struct StandIn {
    pub child: Child,
    stdin: Option<ChildStdin>,
    rx: mpsc::Receiver<Value>,
    pub ready: Value,
}

impl StandIn {
    pub fn start(rundir: &Path, cache: &Path) -> Result<StandIn, (String, Option<Child>)> {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .arg("standin")
            .arg(rundir)
            .arg(cache)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| (e.to_string(), None))?;
        let out = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for l in BufReader::new(out).lines().map_while(Result::ok) {
                if let Ok(v) = serde_json::from_str::<Value>(&l) {
                    if tx.send(v).is_err() {
                        break;
                    }
                }
            }
        });
        let stdin = child.stdin.take();
        let mut s = StandIn { child, stdin, rx, ready: Value::Null };
        match s.wait_any(&["ready", "error"], 90.0) {
            Some(v) if v["ev"] == "ready" => {
                s.ready = v;
                Ok(s)
            }
            Some(v) => Err((v["msg"].as_str().unwrap_or("error").to_string(), Some(s.child))),
            None => Err(("no ready event in 90 s".into(), Some(s.child))),
        }
    }
    pub fn pid(&self) -> i32 {
        self.child.id() as i32
    }
    pub fn chrome_pid(&self) -> i32 {
        self.ready["chrome_pid"].as_i64().unwrap_or(0) as i32
    }
    pub fn send(&mut self, v: Value) {
        if let Some(i) = self.stdin.as_mut() {
            let mut b = serde_json::to_vec(&v).unwrap();
            b.push(b'\n');
            let _ = i.write_all(&b).and_then(|_| i.flush());
            b.fill(0);
        }
    }
    pub fn wait_any(&self, evs: &[&str], secs: f64) -> Option<Value> {
        let end = std::time::Instant::now() + Duration::from_secs_f64(secs);
        loop {
            let left = end.saturating_duration_since(std::time::Instant::now());
            let v = self.rx.recv_timeout(left).ok()?;
            if evs.iter().any(|e| v["ev"] == *e) {
                return Some(v);
            }
        }
    }
    pub fn ask(&mut self, v: Value, ev: &str, secs: f64) -> Option<Value> {
        self.send(v);
        self.wait_any(&[ev, "error"], secs)
    }
    /// Clean stop; returns the stand-in's own "stopped" event.
    pub fn stop(mut self) -> Option<Value> {
        let r = self.ask(json!({"op": "stop"}), "stopped", 20.0);
        drop(self.stdin.take());
        let _ = self.child.wait();
        r
    }
}

/// Set when Chrome's tree held Google's updater (Chrome wakes it about 25 s after start).
pub static UPDATER_SEEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Snapshot of Chrome's tree plus Apple's helper under it. Google's updater is left out: Chrome
/// wakes Ali's system updater, which runs under launchd and exits on its own (reported apart).
pub fn chrome_tree(chrome_pid: i32) -> Vec<sys::Proc> {
    let (up, rest): (Vec<_>, Vec<_>) = sys::tree(&[chrome_pid], None).into_iter().partition(|p| p.cmd.contains("/GoogleUpdater"));
    if !up.is_empty() {
        UPDATER_SEEN.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    rest
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let code = match a.get(1).map(String::as_str) {
        Some("standin") if a.len() == 4 => standin::run(Path::new(&a[2]), Path::new(&a[3])),
        Some("measure") => measure::run(),
        Some("ali") => ali::run(),
        Some("touchid") => touchid::main(a.get(2).map(String::as_str).unwrap_or("can")),
        Some("filltest") => ali::filltest(),
        Some("searchtest") => ali::searchtest(),
        _ => {
            eprintln!("usage: apw13 measure | ali | standin <dir> <crx> | touchid can|ask | filltest | searchtest");
            2
        }
    };
    std::process::exit(code);
}
