//! Google Chrome over --remote-debugging-pipe: fd 3 carries our commands in, fd 4 carries
//! replies out, each message JSON plus a NUL byte. No port, no socket. Chrome is our child in
//! its own process group, with an empty environment plus HOME (real, never fake) and LANG.
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

const MAX_MSG: usize = 16 << 20;

type Pending = Arc<Mutex<HashMap<u64, mpsc::Sender<Value>>>>;

pub struct Chrome {
    pub pid: i32,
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
        // Stops the GoogleUpdater wake about 20 s after start (checked in Iron 26/11/26).
        "--disable-updater-scheduler",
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
        let cs = |s: &str| std::ffi::CString::new(s).map_err(|_| std::io::Error::other("NUL in argument"));
        let path = cs(crate::sys::CHROME)?;
        let mut argv = vec![path.clone()];
        for x in args(profile) {
            argv.push(cs(&x)?);
        }
        let env = [cs(&format!("HOME={home}"))?, cs("LANG=en_US.UTF-8")?];
        let pid = posix_spawn(&path, &argv, &env, fa, fb, &stderr)?;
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
        Ok(Chrome { pid, w: Mutex::new(File::from(OwnedFd::from(w_in))), pending, next: AtomicU64::new(1), dead })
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
        wipe_strings(&mut m);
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

/// Overwrite every string in a JSON value (best effort: the message can hold a password).
pub fn wipe_strings(v: &mut Value) {
    match v {
        Value::String(s) => {
            unsafe { s.as_bytes_mut().fill(0) };
            s.clear();
        }
        Value::Array(a) => a.iter_mut().for_each(wipe_strings),
        Value::Object(o) => o.values_mut().for_each(wipe_strings),
        _ => {}
    }
}

type Disclaim = unsafe extern "C" fn(*mut libc::posix_spawnattr_t, libc::c_int) -> libc::c_int;

/// posix_spawn with fd3/fd4 as the pipe, stderr to `err`, own process group, responsibility
/// disclaimed (same as app/src-tauri/src/mac/apw.rs), so macOS does not blame this program.
fn posix_spawn(path: &std::ffi::CStr, argv: &[std::ffi::CString], env: &[std::ffi::CString], fd3: i32, fd4: i32, err: &File) -> std::io::Result<libc::pid_t> {
    let ok = |r: libc::c_int| if r == 0 { Ok(()) } else { Err(std::io::Error::from_raw_os_error(r)) };
    let list = |v: &[std::ffi::CString]| v.iter().map(|c| c.as_ptr().cast_mut()).chain(std::iter::once(std::ptr::null_mut())).collect::<Vec<*mut libc::c_char>>();
    let (argv, env) = (list(argv), list(env));
    unsafe {
        let mut attr: libc::posix_spawnattr_t = std::ptr::null_mut();
        let mut acts: libc::posix_spawn_file_actions_t = std::ptr::null_mut();
        ok(libc::posix_spawnattr_init(&mut attr))?;
        ok(libc::posix_spawn_file_actions_init(&mut acts))?;
        let flags = libc::POSIX_SPAWN_CLOEXEC_DEFAULT | libc::POSIX_SPAWN_SETPGROUP | libc::POSIX_SPAWN_SETSIGMASK | libc::POSIX_SPAWN_SETSIGDEF;
        ok(libc::posix_spawnattr_setflags(&mut attr, flags as libc::c_short))?;
        ok(libc::posix_spawnattr_setpgroup(&mut attr, 0))?;
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        ok(libc::posix_spawnattr_setsigmask(&mut attr, &set))?;
        libc::sigaddset(&mut set, libc::SIGPIPE);
        ok(libc::posix_spawnattr_setsigdefault(&mut attr, &set))?;
        ok(libc::posix_spawn_file_actions_addopen(&mut acts, 0, c"/dev/null".as_ptr(), libc::O_RDONLY, 0))?;
        ok(libc::posix_spawn_file_actions_addopen(&mut acts, 1, c"/dev/null".as_ptr(), libc::O_WRONLY, 0))?;
        ok(libc::posix_spawn_file_actions_adddup2(&mut acts, err.as_raw_fd(), 2))?;
        ok(libc::posix_spawn_file_actions_adddup2(&mut acts, fd3, 3))?;
        ok(libc::posix_spawn_file_actions_adddup2(&mut acts, fd4, 4))?;
        let p = libc::dlsym(libc::RTLD_DEFAULT, c"responsibility_spawnattrs_setdisclaim".as_ptr());
        if p.is_null() {
            return Err(std::io::Error::other("no responsibility disclaim on this macOS"));
        }
        let f: Disclaim = std::mem::transmute::<*mut libc::c_void, Disclaim>(p);
        ok(f(&mut attr, 1))?;
        let mut pid: libc::pid_t = 0;
        let r = libc::posix_spawn(&mut pid, path.as_ptr(), &acts, &attr, argv.as_ptr(), env.as_ptr());
        libc::posix_spawnattr_destroy(&mut attr);
        libc::posix_spawn_file_actions_destroy(&mut acts);
        ok(r)?;
        Ok(pid)
    }
}
