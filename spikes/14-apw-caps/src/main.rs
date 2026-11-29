//! Spike 14 (Phase 6 step 0). Hidden Chrome over the pipe (spike 13's route), Apple's verified extension.
//!   caps  (a) capability values in Apple's cmd 14 hello, unpaired. Never sends a challenge.
//!   dry   (b, c, d) prints every planned send with secrets as hashes. Starts nothing, sends nothing.
//!   live  (b, c, d) with Ali at the keyboard: pairs, saves one canary login, reads it back. See live.rs.
//! Part (e) is Swift (e/main.swift), run by run.sh.
// crx, sec, sys and zip are spike 13's modules as they were; their measure and test helpers are unused here.
mod cdp;
#[allow(dead_code)]
mod crx;
mod guard;
mod live;
#[allow(dead_code)]
mod sec;
#[allow(dead_code)]
mod sys;
mod tty;
#[allow(dead_code)]
mod zip;

use serde_json::{json, Value};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

const APPLE_MANIFEST: &str = "/Library/Google/Chrome/NativeMessagingHosts/com.apple.passwordmanager.json";
// Read-only. Starts the native connection if Apple's code has not (that only makes the hello).
// Output allowlist: known capability keys only; booleans as they are, integers for the numeric keys,
// any other value as its type; unknown keys only as a count. No string from the helper is printed.
const READ: &str = r#"(() => {
  try {
    if (typeof g_nativeAppPort === "undefined" || !g_nativeAppPort) {
      if (typeof connectToBackgroundNativeAppAndSetUpListeners === "function") connectToBackgroundNativeAppAndSetUpListeners();
    }
    const c = typeof g_nativeAppCapabilities === "undefined" ? null : g_nativeAppCapabilities;
    // Before the hello the worker holds its own DefaultCapabilities; wait for the real object.
    if (!c || typeof c !== "object" || c === DefaultCapabilities) return null;
    const BOOL = ["shouldUseBase64", "canFillOneTimeCodes", "supportsSubURLs", "scanForOTPURI", "canSaveAccountWithEmptyUserName", "canOpenPasswordsAppToNewPasswordSheet"];
    const INT = ["secretSessionVersion", "operatingSystem.majorVersion", "operatingSystem.minorVersion"];
    const kind = (v) => (v === null ? "null" : Array.isArray(v) ? "array" : typeof v);
    const val = (k, v) => (BOOL.includes(k) && typeof v === "boolean") || (INT.includes(k) && Number.isInteger(v) && v >= 0 && v < 1e6) ? v : "(" + kind(v) + ")";
    const out = {};
    let other = 0;
    for (const k of Object.keys(c)) {
      if (k === "operatingSystem" && c[k] && typeof c[k] === "object") {
        for (const j of Object.keys(c[k])) {
          const kk = k + "." + j;
          if (INT.includes(kk) || kk === "operatingSystem.name") out[kk] = val(kk, c[k][j]);
          else other++;
        }
      } else if (BOOL.includes(k) || INT.includes(k)) out[k] = val(k, c[k]);
      else other++;
    }
    out.otherKeys = other;
    return out;
  } catch (e) { return null; }
})()"#;

/// Chrome plus an attached session on Apple's worker. Dropping it closes Chrome and deletes the
/// per-run temp folder (profile and unpacked extension), on every path out.
pub struct Worker {
    pub c: Arc<cdp::Chrome>,
    pub sess: String,
    root: PathBuf,
}

impl Worker {
    pub fn start() -> Result<Worker, String> {
        let (bytes, v) = crx::load_cache(&cache()).map_err(|e| format!("Apple's extension could not be checked ({e})"))?;
        let root = sys::tempdir("apw14").map_err(|e| e.to_string())?;
        guard::set_root(Some(root.clone()));
        let c = boot(&bytes, &v, &root).inspect_err(|_| {
            let _ = std::fs::remove_dir_all(&root);
            guard::set_root(None);
        })?;
        guard::set_chrome(Some(c.pid));
        let mut w = Worker { c: Arc::new(c), sess: String::new(), root };
        w.sess = attach(&w.c, &w.root.join("ext"))?;
        Ok(w)
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // Close, wait, then kill the whole group (Chrome is our child in its own process group).
        let _ = self.c.call("Browser.close", json!({}), None, Duration::from_secs(3));
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(5) {
            if unsafe { libc::waitpid(self.c.pid, &mut 0, libc::WNOHANG) } != 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        unsafe { libc::killpg(self.c.pid, libc::SIGKILL) };
        // Blocking reap: after SIGKILL it returns at once (or ECHILD if the loop above reaped it).
        unsafe { libc::waitpid(self.c.pid, &mut 0, 0) };
        let _ = std::fs::remove_dir_all(&self.root);
        guard::set_chrome(None);
        guard::set_root(None);
    }
}

fn boot(bytes: &[u8], v: &crx::Verified, root: &std::path::Path) -> Result<cdp::Chrome, String> {
    let ext = root.join("ext");
    let st = zip::unpack(&bytes[v.zip_start..], &ext).map_err(|e| format!("unpack: {e}"))?;
    let profile = root.join("profile");
    let mut db = std::fs::DirBuilder::new();
    db.mode(0o700);
    db.create(&profile).map_err(|e| e.to_string())?;
    db.create(profile.join("NativeMessagingHosts")).map_err(|e| e.to_string())?;
    let manifest = std::fs::read(APPLE_MANIFEST).map_err(|_| "no Apple manifest (Passwords in iCloud is off?)".to_string())?;
    std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(profile.join("NativeMessagingHosts/com.apple.passwordmanager.json")).and_then(|mut f| f.write_all(&manifest)).map_err(|e| e.to_string())?;
    // Chrome's stderr goes nowhere: no unfiltered helper or page text in any file.
    let err = std::fs::OpenOptions::new().write(true).open("/dev/null").map_err(|e| e.to_string())?;
    // Narrow the check-to-load window: every unpacked file hashed again against the verified zip.
    zip::recheck(&ext, &st).map_err(|e| format!("unpacked folder changed: {e}"))?;
    cdp::Chrome::spawn(&profile, err).map_err(|e| format!("Chrome did not start: {e}"))
}

fn attach(c: &cdp::Chrome, ext: &std::path::Path) -> Result<String, String> {
    let s15 = Duration::from_secs(15);
    c.call("Browser.getVersion", json!({}), None, s15)?;
    let id = c.call("Extensions.loadUnpacked", json!({"path": ext.to_str().unwrap()}), None, s15)?["id"].as_str().unwrap_or("").to_string();
    if id != crx::EXT_ID {
        return Err(format!("loaded id {id} is not Apple's"));
    }
    let prefix = format!("chrome-extension://{}/", crx::EXT_ID);
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(10) {
        let ts = c.call("Target.getTargets", json!({}), None, s15).unwrap_or_default();
        if let Some(w) = ts["targetInfos"].as_array().into_iter().flatten().find(|t| t["type"] == "service_worker" && t["url"].as_str().is_some_and(|u| u.starts_with(&prefix))) {
            if let Some(s) = c.call("Target.attachToTarget", json!({"targetId": w["targetId"], "flatten": true}), None, s15).ok().and_then(|r| r["sessionId"].as_str().map(String::from)) {
                return Ok(s);
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err("Apple's worker did not start".into())
}

fn caps() -> Result<Vec<String>, String> {
    let w = Worker::start()?;
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(20) {
        let r = w.c.call("Runtime.evaluate", json!({"expression": READ, "returnByValue": true, "silent": true}), Some(&w.sess), Duration::from_secs(15))?;
        if let Some(o) = r["result"]["value"].as_object() {
            let mut keys: Vec<(&String, &Value)> = o.iter().collect();
            keys.sort_by(|a, b| a.0.cmp(b.0));
            return Ok(keys.into_iter().map(|(k, v)| format!("{k}={v}")).collect());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Err("no hello with capabilities within 20 s (the worker still holds its defaults)".into())
}

fn cache() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("build/cache/apple.crx")
}

fn main() {
    let mode = std::env::args().nth(1);
    if matches!(mode.as_deref(), Some("caps" | "live" | "sigtest")) {
        guard::install(); // before any other thread starts
    }
    let code = match mode.as_deref() {
        Some("caps") => match caps() {
            Ok(l) => {
                l.iter().for_each(|x| println!("{x}"));
                0
            }
            Err(e) => {
                eprintln!("FAIL: {e}");
                1
            }
        },
        Some("dry") => live::dry(),
        Some("live") => live::live(),
        Some("sigtest") => live::sigtest(std::env::args().nth(2).as_deref().unwrap_or("")),
        _ => {
            eprintln!("usage: apw14 caps | dry | live");
            2
        }
    };
    std::process::exit(code);
}
