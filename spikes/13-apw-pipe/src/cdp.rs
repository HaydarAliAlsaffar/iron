//! Google Chrome over --remote-debugging-pipe: fd 3 carries our commands in, fd 4 carries
//! replies out, each message JSON plus a NUL byte. No port, no socket. Chrome is our child in
//! its own process group, with an empty environment plus HOME (real, never fake) and LANG.
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

const MAX_MSG: usize = 16 << 20;

type Pending = Arc<Mutex<HashMap<u64, mpsc::Sender<Value>>>>;

pub struct Chrome {
    pub child: Child,
    w: Mutex<File>,
    pending: Pending,
    next: AtomicU64,
    pub dead: Arc<AtomicBool>,
}

/// Move a fd to 10 or above (close-on-exec), so dup2 onto 3 and 4 can never clobber it.
fn high(fd: OwnedFd) -> std::io::Result<OwnedFd> {
    let n = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 10) };
    if n < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(n) })
}

pub fn args(profile: &Path) -> Vec<String> {
    let mut a: Vec<String> = [
        "--headless=new",
        "--remote-debugging-pipe",
        "--enable-unsafe-extension-debugging",
        "--no-first-run",
        "--no-default-browser-check",
        // Same extras as spike 12 (h), so the numbers compare.
        "--disable-gpu",
        "--disable-background-networking",
        "--disable-sync",
        "--disable-component-update",
        "--disable-default-apps",
        "--disable-features=Translate",
        "--disable-background-timer-throttling",
        "--disable-backgrounding-occluded-windows",
        // Lean extras found in spike 13 (not in spike 12): no built-in component extension
        // workers, and a blank first page instead of chrome://newtab (which loads Google's bar).
        "--disable-component-extensions-with-background-pages",
        "about:blank",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    a.insert(3, format!("--user-data-dir={}", profile.display()));
    a
}

impl Chrome {
    pub fn spawn(profile: &Path, stderr: File) -> std::io::Result<Chrome> {
        let (r_in, w_in) = std::io::pipe()?; // we write w_in; Chrome reads fd 3
        let (r_out, w_out) = std::io::pipe()?; // Chrome writes fd 4; we read r_out
        let (a, b) = (high(r_in.into())?, high(w_out.into())?);
        let (fa, fb) = (a.as_raw_fd(), b.as_raw_fd());
        let home = std::env::var("HOME").map_err(|_| std::io::Error::other("no HOME"))?;
        let mut c = Command::new(crate::sys::CHROME);
        c.args(args(profile))
            .env_clear()
            .env("HOME", home)
            .env("LANG", "en_US.UTF-8")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(stderr)
            .process_group(0);
        // dup2 is async-signal-safe; it also clears close-on-exec on 3 and 4.
        unsafe {
            c.pre_exec(move || {
                if libc::dup2(fa, 3) < 0 || libc::dup2(fb, 4) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = c.spawn()?;
        drop((a, b)); // only Chrome holds its ends now, so our exit means EOF on its fd 3
        let pending: Pending = Arc::default();
        let dead = Arc::new(AtomicBool::new(false));
        let (p2, d2) = (pending.clone(), dead.clone());
        let mut rd = File::from(OwnedFd::from(r_out));
        std::thread::spawn(move || {
            let (mut buf, mut chunk) = (Vec::new(), vec![0u8; 1 << 16]);
            loop {
                let n = match rd.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                buf.extend_from_slice(&chunk[..n]);
                while let Some(i) = buf.iter().position(|&x| x == 0) {
                    let msg: Vec<u8> = buf.drain(..=i).collect();
                    let Ok(v) = serde_json::from_slice::<Value>(&msg[..msg.len() - 1]) else { continue };
                    if let Some(id) = v.get("id").and_then(Value::as_u64) {
                        if let Some(tx) = p2.lock().unwrap().remove(&id) {
                            let _ = tx.send(v);
                        }
                    } // events are not needed by this spike
                }
                if buf.len() > MAX_MSG {
                    break;
                }
            }
            d2.store(true, Ordering::SeqCst);
            p2.lock().unwrap().clear(); // waiting callers see a closed channel at once
        });
        Ok(Chrome { child, w: Mutex::new(File::from(OwnedFd::from(w_in))), pending, next: AtomicU64::new(1), dead })
    }

    pub fn call(&self, method: &str, params: Value, session: Option<&str>, timeout: Duration) -> Result<Value, String> {
        if self.dead.load(Ordering::SeqCst) {
            return Err("pipe closed".into());
        }
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = mpsc::channel();
        self.pending.lock().unwrap().insert(id, tx);
        let mut m = json!({"id": id, "method": method, "params": params});
        if let Some(s) = session {
            m["sessionId"] = json!(s);
        }
        let mut bytes = serde_json::to_vec(&m).unwrap();
        bytes.push(0);
        if self.w.lock().unwrap().write_all(&bytes).is_err() {
            self.pending.lock().unwrap().remove(&id);
            return Err("pipe closed".into());
        }
        // Overwrite our copy of the message (it can hold a code or a password).
        bytes.fill(0);
        let r = match rx.recv_timeout(timeout) {
            Ok(v) => v,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.pending.lock().unwrap().remove(&id);
                return Err(format!("{method}: timeout"));
            }
            Err(_) => return Err("pipe closed".into()),
        };
        if let Some(e) = r.get("error") {
            return Err(format!("{method}: {}", e.get("message").and_then(Value::as_str).unwrap_or("error")));
        }
        Ok(r.get("result").cloned().unwrap_or(Value::Null))
    }

    /// Call a function in the worker with real arguments (never pasted into source text).
    pub fn call_fn(&self, session: &str, decl: &str, arg: Value, timeout: Duration) -> Result<Value, String> {
        let g = self.call("Runtime.evaluate", json!({"expression": "globalThis", "silent": true}), Some(session), Duration::from_secs(10))?;
        let oid = g["result"]["objectId"].as_str().ok_or("no global object")?.to_string();
        let r = self.call(
            "Runtime.callFunctionOn",
            json!({"objectId": oid, "functionDeclaration": decl, "arguments": [{"value": arg}], "awaitPromise": true, "returnByValue": true, "silent": true}),
            Some(session),
            timeout,
        )?;
        if r.get("exceptionDetails").is_some() {
            return Err("the bridge threw".into());
        }
        Ok(r["result"]["value"].clone())
    }
}
