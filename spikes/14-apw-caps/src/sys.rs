//! Process, window and focus helpers for the checks. Read-only: they never activate anything.
use core_foundation::array::CFArray;
use core_foundation::base::{CFType, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::CFDictionary;
use core_foundation::number::CFNumber;
use core_foundation::string::CFString;
use core_foundation_sys::array::CFArrayRef;
use std::collections::{BTreeMap, HashSet};
use std::ffi::CString;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const CHROME: &str = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
pub const HELPER: &str = "PasswordManagerBrowserExtensionHelper";

/// mkdtemp under /tmp: a new 0700 folder no one else made. /tmp, not the spike folder:
/// Documents is synced by iCloud here, and a canary must never be uploaded.
pub fn tempdir(tag: &str) -> std::io::Result<PathBuf> {
    let t = CString::new(format!("/tmp/iron-spike13-{tag}.XXXXXX")).unwrap();
    let mut b = t.into_bytes_with_nul();
    if unsafe { libc::mkdtemp(b.as_mut_ptr() as *mut libc::c_char) }.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    b.pop();
    Ok(PathBuf::from(String::from_utf8(b).unwrap()).canonicalize()?)
}

pub fn random_bytes(n: usize) -> Vec<u8> {
    use std::io::Read;
    let mut v = vec![0u8; n];
    std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut v)).expect("urandom");
    v
}

/// Letters and digits only, by rejection sampling (no modulo bias).
pub fn random_text(n: usize) -> String {
    const A: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
    let mut s = String::new();
    while s.len() < n {
        for b in random_bytes(64) {
            if (b as usize) < 256 - 256 % A.len() && s.len() < n {
                s.push(A[b as usize % A.len()] as char);
            }
        }
    }
    s
}

#[derive(Clone, Debug)]
pub struct Proc {
    pub pid: i32,
    pub ppid: i32,
    pub rss_kb: u64,
    pub cpu_s: f64,
    pub cmd: String,
}

pub fn ps() -> Vec<Proc> {
    let o = Command::new("/bin/ps").args(["-axo", "pid=,ppid=,rss=,cputime=,command="]).output().map(|o| o.stdout).unwrap_or_default();
    String::from_utf8_lossy(&o)
        .lines()
        .filter_map(|l| {
            // Four number columns, then the command line with its own spaces kept.
            let (mut rest, mut p) = (l.trim_start(), vec![]);
            for _ in 0..4 {
                let i = rest.find(char::is_whitespace)?;
                p.push(&rest[..i]);
                rest = rest[i..].trim_start();
            }
            let cpu = p[3].split(':').rev().zip([1.0, 60.0, 3600.0]).map(|(x, m)| x.parse::<f64>().unwrap_or(0.0) * m).sum();
            Some(Proc { pid: p[0].parse().ok()?, ppid: p[1].parse().ok()?, rss_kb: p[2].parse().ok()?, cpu_s: cpu, cmd: rest.to_string() })
        })
        .collect()
}

/// Descendants of `roots` plus anything whose command line holds `marker` (not ps, not us).
pub fn tree(roots: &[i32], marker: Option<&str>) -> Vec<Proc> {
    let rows = ps();
    let me = std::process::id() as i32;
    let mut keep: HashSet<i32> = roots.iter().copied().collect();
    if let Some(m) = marker {
        keep.extend(rows.iter().filter(|r| r.cmd.contains(m) && !r.cmd.starts_with("/bin/ps")).map(|r| r.pid));
    }
    loop {
        let n = keep.len();
        for r in &rows {
            if keep.contains(&r.ppid) {
                keep.insert(r.pid);
            }
        }
        if keep.len() == n {
            break;
        }
    }
    rows.into_iter().filter(|r| keep.contains(&r.pid) && r.pid != me && !r.cmd.starts_with("/bin/ps")).collect()
}

pub fn alive(pid: i32) -> bool {
    unsafe { libc::kill(pid, 0) == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM) }
}

pub fn footprint_mb(pids: &[i32], scratch: &std::path::Path) -> Option<f64> {
    let f = scratch.join(format!("fp-{}.json", random_text(6)));
    let mut c = Command::new("/usr/bin/footprint");
    c.arg("-j").arg(&f).args(pids.iter().map(|p| p.to_string()));
    c.output().ok()?;
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(&f).ok()?).ok()?;
    let _ = std::fs::remove_file(&f);
    Some(v["total footprint"].as_f64()? / 1e6)
}

fn lsof(pids: &[i32], what: &[&str]) -> Vec<String> {
    if pids.is_empty() {
        return vec![];
    }
    let list = pids.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(",");
    let o = Command::new("/usr/sbin/lsof").args(["-nP", "-a", "-p", &list]).args(what).output().map(|o| o.stdout).unwrap_or_default();
    String::from_utf8_lossy(&o).lines().skip(1).map(str::to_string).collect()
}

pub fn tcp_listeners(pids: &[i32]) -> Vec<String> {
    lsof(pids, &["-iTCP", "-sTCP:LISTEN"])
}

/// UDP sockets with no peer (`*:port` or `addr:port` with no `->`): they could receive from anyone.
pub fn udp_unconnected(pids: &[i32]) -> Vec<String> {
    lsof(pids, &["-iUDP"]).into_iter().filter(|l| !l.contains("->")).collect()
}

pub fn inet_all(pids: &[i32]) -> Vec<String> {
    lsof(pids, &["-i"])
}

pub fn unix_sockets(pids: &[i32]) -> Vec<String> {
    lsof(pids, &["-U"])
}

pub fn port_listener(port: u16) -> Vec<String> {
    let o = Command::new("/usr/sbin/lsof").args(["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN"]).output().map(|o| o.stdout).unwrap_or_default();
    String::from_utf8_lossy(&o).lines().skip(1).map(str::to_string).collect()
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGWindowListCopyWindowInfo(option: u32, relative: u32) -> CFArrayRef;
}

/// (windows, on screen) owned by these pids, across all spaces.
pub fn windows(pids: &HashSet<i32>) -> (usize, usize) {
    let arr: CFArray<CFDictionary<CFString, CFType>> = unsafe {
        let r = CGWindowListCopyWindowInfo(0, 0);
        if r.is_null() {
            return (0, 0);
        }
        CFArray::wrap_under_create_rule(r)
    };
    let (kp, ko) = (CFString::from_static_string("kCGWindowOwnerPID"), CFString::from_static_string("kCGWindowIsOnscreen"));
    let (mut n, mut on) = (0, 0);
    for d in arr.iter() {
        let pid = d.find(&kp).and_then(|v| v.downcast::<CFNumber>()).and_then(|n| n.to_i32());
        if pid.is_some_and(|p| pids.contains(&p)) {
            n += 1;
            if d.find(&ko).and_then(|v| v.downcast::<CFBoolean>()).is_some_and(bool::from) {
                on += 1;
            }
        }
    }
    (n, on)
}

fn lsappinfo(args: &[&str]) -> String {
    Command::new("/usr/bin/lsappinfo").args(args).output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default()
}

pub fn front_pid() -> Option<i32> {
    let asn = lsappinfo(&["front"]);
    let i = lsappinfo(&["info", "-only", "pid", &asn]);
    i.split("pid\"=").nth(1).or_else(|| i.split("pid = ").nth(1))?.trim().split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
}

/// LaunchServices type for a pid ("Foreground" means it can have a Dock icon), or "not registered".
pub fn ls_type(pid: i32) -> String {
    let asn = lsappinfo(&["find", &format!("pid={pid}")]);
    if asn.is_empty() {
        return "not registered".into();
    }
    let i = lsappinfo(&["info", &asn]);
    i.split("type=\"").nth(1).and_then(|r| r.split('"').next()).unwrap_or("registered").to_string()
}

/// Samples the frontmost app every 100 ms and our windows and LaunchServices types every 500 ms.
/// "Ours" = the tree of `roots` plus anything with `marker` in its command line, plus Apple's helper.
pub struct Sampler {
    stop: Arc<AtomicBool>,
    pub st: Arc<Mutex<SampleState>>,
    th: Vec<std::thread::JoinHandle<()>>,
}

#[derive(Default)]
pub struct SampleState {
    pub ours: HashSet<i32>,
    pub front_changes: Vec<(f64, Option<i32>, bool)>,
    pub win_max: usize,
    pub win_on_max: usize,
    pub win_samples: usize,
    pub reg: BTreeMap<i32, String>,
}

impl Sampler {
    pub fn start(marker: String) -> Sampler {
        let stop = Arc::new(AtomicBool::new(false));
        let st = Arc::new(Mutex::new(SampleState::default()));
        let t0 = Instant::now();
        let (s1, st1) = (stop.clone(), st.clone());
        let front = std::thread::spawn(move || {
            let mut last = None;
            while !s1.load(Ordering::Relaxed) {
                let p = front_pid();
                if p != last || st1.lock().unwrap().front_changes.is_empty() {
                    let ours = p.is_some_and(|p| st1.lock().unwrap().ours.contains(&p));
                    st1.lock().unwrap().front_changes.push((t0.elapsed().as_secs_f64(), p, ours));
                    last = p;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        let (s2, st2) = (stop.clone(), st.clone());
        let win = std::thread::spawn(move || {
            while !s2.load(Ordering::Relaxed) {
                let t = tree(&[], Some(&marker));
                let mut pids: HashSet<i32> = t.iter().map(|p| p.pid).collect();
                pids.extend(ps().into_iter().filter(|p| p.cmd.contains(HELPER)).map(|p| p.pid));
                st2.lock().unwrap().ours.extend(pids.iter().copied());
                if !pids.is_empty() {
                    let (n, on) = windows(&pids);
                    let mut s = st2.lock().unwrap();
                    s.win_samples += 1;
                    s.win_max = s.win_max.max(n);
                    s.win_on_max = s.win_on_max.max(on);
                    let new: Vec<i32> = pids.iter().filter(|p| !s.reg.contains_key(p)).copied().collect();
                    drop(s);
                    for p in new {
                        let ty = ls_type(p);
                        st2.lock().unwrap().reg.insert(p, ty);
                    }
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        });
        Sampler { stop, st, th: vec![front, win] }
    }
    pub fn add(&self, pids: impl IntoIterator<Item = i32>) {
        self.st.lock().unwrap().ours.extend(pids);
    }
    pub fn end(self) -> SampleState {
        self.stop.store(true, Ordering::Relaxed);
        for t in self.th {
            let _ = t.join();
        }
        Arc::try_unwrap(self.st).ok().unwrap().into_inner().unwrap()
    }
}

impl SampleState {
    /// (ok, text) for the focus part of u.
    pub fn verdict(&self) -> (bool, String) {
        let bad = self.front_changes.iter().filter(|f| f.2).count();
        let mut regs: BTreeMap<&str, usize> = BTreeMap::new();
        for t in self.reg.values() {
            *regs.entry(t.as_str()).or_default() += 1;
        }
        let fg = regs.keys().any(|t| t.to_lowercase().starts_with("foreground"));
        let ok = bad == 0 && self.win_on_max == 0 && !fg;
        (
            ok,
            format!(
                "windows of ours: max {} (on screen max {}) in {} samples; LaunchServices types of our pids: {:?} (Foreground = Dock icon); frontmost changed {} times, {} to one of ours",
                self.win_max,
                self.win_on_max,
                self.win_samples,
                regs,
                self.front_changes.len().saturating_sub(1),
                bad
            ),
        )
    }
}

/// TERM then KILL anything whose command line holds `marker` (Iron's launch sweep, recovery only).
pub fn sweep(marker: &str) -> Vec<i32> {
    let mut killed = vec![];
    for sig in [libc::SIGTERM, libc::SIGKILL] {
        for p in tree(&[], Some(marker)).into_iter().filter(|p| p.cmd.contains(marker)) {
            if unsafe { libc::kill(p.pid, sig) } == 0 {
                killed.push(p.pid);
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    killed.sort();
    killed.dedup();
    killed
}
