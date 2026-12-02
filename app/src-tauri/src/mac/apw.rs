//! The password helper (Phase 5 step 2, Sec): a hidden Google Chrome running Apple's iCloud
//! Passwords extension, driven over --remote-debugging-pipe (spike 13). No port, no socket.
//! - Chrome is started by path (/Applications/Google Chrome.app only) as Iron's child in its own
//!   process group, with an empty environment plus HOME and LANG, by posix_spawn. Our pipe ends
//!   become its fds 3 and 4 and /dev/null its 0 to 2; POSIX_SPAWN_CLOEXEC_DEFAULT closes every
//!   other fd, so nothing else leaks in. It is spawned with responsibility disclaimed, so macOS
//!   counts Chrome (Google-signed) as responsible for itself and for the Google updater it wakes,
//!   not Iron (that wake asked Ali for App Management on every new Iron build).
//! - The CDP client writes JSON plus a NUL and reads the same (each message capped at 1 MB, strict
//!   types, see passwords.rs). It only loads the checked extension, attaches to Apple's worker and
//!   calls Iron's bridge there (apw_bridge.js).
//! - Right before the load the unpacked files are hashed again (crx::rehash) and the load must
//!   answer Apple's id, or nothing goes on (fail closed).
//! - One request at a time. Every call has a timeout. Usernames first (Apple's names-only ghost
//!   search, no Touch ID); one password per call (Apple's helper asks Touch ID for it).
//! - Lifetime: starts on the first request, stops 24 h after its pairing (on a clock that counts
//!   sleep), at quit and `lock()`, and after any odd answer. Not at idle, sleep or screen lock
//!   (02/12/26): the pairing lives only in this Chrome's worker and Apple's helper process (nothing
//!   to save and restore), so every stop costs Ali a new code. Iron killed: pipe EOF ends Chrome (spike 13 r). Each start gets its
//!   own profile folder (apw-chrome-<n>, 0700), deleted at its stop. A booting Chrome is already
//!   in LIVE, so a stop kills it too. One lifecycle lock (LIFE) covers each start's setup and each
//!   stop from take to the last delete. The launch sweep (a leftover Chrome with our uid, Chrome's
//!   real path and one of our exact profile flags, then every apw-chrome* folder) finishes under
//!   LIFE before any start (recovery only).
//! - The bridge is the only sender of cmd 4, 5, 6 (save), 16 and 17 (codes) in this profile: no web page, no Apple page or popup
//!   (checked before each request). Apple's reply has no id to match, so one request is in flight
//!   at a time and a timeout or any odd reply stops the helper.
//! Values (passwords, usernames, codes) are never logged; Iron's copies are overwritten after use.
use crate::mac::crx;
use crate::passwords::{self, Frame, Names, Refused, Secret};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};

pub const CHROME: &str = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
const APPLE_MANIFEST: &str = "/Library/Google/Chrome/NativeMessagingHosts/com.apple.passwordmanager.json";
const MANIFEST_NAME: &str = "com.apple.passwordmanager";
const PROFILE: &str = "apw-chrome";
const BRIDGE: &str = include_str!("apw_bridge.js");
/// How long one pairing lasts (Ali, 02/12/26: a code at most once a day).
const PAIRED_FOR: Duration = Duration::from_secs(24 * 60 * 60);
/// A wall clock put back by less than this (a correction after a wake) does not end a pairing.
const WALL_SLACK: Duration = Duration::from_secs(60);
const PAIR_LIMIT: Duration = Duration::from_secs(120);
const WRONG_LIMIT: u32 = 3;
const STEP: Duration = Duration::from_secs(15);
const REQUEST: Duration = Duration::from_secs(25);
/// The password request waits for Apple's Touch ID sheet (the bridge gives it 60 s).
const PASSWORD_REQUEST: Duration = Duration::from_secs(65);
const KEEP_ALIVE: Duration = Duration::from_secs(2);

// Iron's sentences (step 4 shows them in the key menu).
pub const NO_CHROME: &str = "Passwords need Google Chrome. Iron runs it hidden, with its own empty profile.";
pub const NO_MANIFEST: &str = "Turn on Passwords in iCloud settings.";
pub const STOPPED: &str = "Passwords stopped. Try again.";
/// A challenge or code step got no answer: on 30/11/26 the Passwords app was waiting for the Mac password.
pub const LOCKED: &str = "Passwords stopped. If the Passwords app asks for your Mac password, enter it, then try again.";
pub const BUSY: &str = "Passwords are busy. Try again.";
pub const NO_LOGIN: &str = "No saved login for this site.";
pub const TWO_PASSWORDS: &str = "This login has more than one saved password.";
pub const TOO_MANY: &str = "This site has too many saved logins.";
pub const CANCELLED: &str = "Pairing was cancelled.";
pub const NO_CODE: &str = "No code came in 120 s, so Iron stopped.";
pub const WRONG3: &str = "That code did not work 3 times, so Iron stopped.";
/// Phase 6 step 4: Apple's helper gave no verification code for the picked login.
pub const NO_OTP: &str = "Passwords gave no verification code. Nothing was filled.";

// ---- the pipe ----

#[derive(Debug, PartialEq)]
pub(super) enum CallErr {
    /// The pipe is closed (Chrome gone, a bad message, or a stop).
    Closed,
    Timeout,
    /// Chrome answered with a protocol error.
    Refused,
    /// The answer had the wrong shape.
    Bad,
}

type Waiter = mpsc::Sender<Result<Value, i64>>;

/// A DevTools client over a pipe pair. Requests are numbered; a reader thread hands each reply to
/// its caller. A bad message closes the pipe (fail closed), and so does one over 1 MB.
pub(super) struct Cdp {
    w: Mutex<Option<File>>,
    pending: Mutex<HashMap<u64, Waiter>>,
    next: AtomicU64,
    dead: AtomicBool,
}

fn guard<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Cdp {
    fn start(r: File, w: File) -> Arc<Cdp> {
        let c = Arc::new(Cdp { w: Mutex::new(Some(w)), pending: Mutex::default(), next: AtomicU64::new(1), dead: AtomicBool::new(false) });
        let c2 = c.clone();
        std::thread::spawn(move || c2.read_loop(r));
        c
    }

    fn read_loop(&self, mut rd: File) {
        let (mut buf, mut chunk) = (Vec::with_capacity(1 << 16), vec![0u8; 1 << 16]);
        'outer: loop {
            let n = match rd.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            buf.extend_from_slice(&chunk[..n]);
            passwords::wipe_bytes(&mut chunk[..n]);
            let mut start = 0;
            while let Some(i) = buf[start..].iter().position(|&b| b == 0) {
                let end = start + i;
                let parsed = passwords::parse_frame(&buf[start..end]);
                start = end + 1;
                match parsed {
                    Ok(Frame::Reply { id, result }) => match guard(&self.pending).remove(&id) {
                        Some(tx) => {
                            let _ = tx.send(result);
                        }
                        // A late reply (its caller timed out): dropped, and overwritten.
                        None => {
                            if let Ok(mut v) = result {
                                passwords::wipe_value(&mut v);
                            }
                        }
                    },
                    Ok(Frame::Event) => {}
                    Err(e) => {
                        crate::crumbs::note("passwords", &format!("refused a pipe message ({e}), closing the pipe"));
                        break 'outer;
                    }
                }
            }
            if start > 0 {
                passwords::wipe_bytes(&mut buf[..start]);
                buf.drain(..start);
                wipe_spare(&mut buf);
            }
            if buf.len() > passwords::MAX_MSG {
                crate::crumbs::note("passwords", "a pipe message is over 1 MB, closing the pipe");
                break;
            }
        }
        passwords::wipe_vec(&mut buf);
        passwords::wipe_vec(&mut chunk);
        self.close();
        guard(&self.pending).clear(); // waiting callers see a closed channel at once
    }

    /// Close our end of Chrome's fd 3. Chrome reads EOF and exits (spike 13 r). If a write is stuck
    /// holding the lock, the caller's kill ends it.
    pub(super) fn close(&self) {
        self.dead.store(true, Ordering::SeqCst);
        if let Ok(mut g) = self.w.try_lock() {
            g.take();
        }
    }

    fn is_dead(&self) -> bool {
        self.dead.load(Ordering::SeqCst)
    }

    pub(super) fn call(&self, method: &str, mut params: Value, session: Option<&str>, timeout: Duration) -> Result<Value, CallErr> {
        if self.is_dead() {
            passwords::wipe_value(&mut params);
            return Err(CallErr::Closed);
        }
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = mpsc::channel();
        guard(&self.pending).insert(id, tx);
        let mut bytes = passwords::frame(id, method, params, session);
        let wrote = guard(&self.w).as_mut().is_some_and(|f| f.write_all(&bytes).is_ok());
        passwords::wipe_vec(&mut bytes);
        if !wrote {
            guard(&self.pending).remove(&id);
            return Err(CallErr::Closed);
        }
        match rx.recv_timeout(timeout) {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(code)) => {
                crate::crumbs::note("passwords", &format!("Chrome refused {method} (code {code})"));
                Err(CallErr::Refused)
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                guard(&self.pending).remove(&id);
                // A reply that came between the timeout and the remove.
                if let Ok(Ok(mut v)) = rx.try_recv() {
                    passwords::wipe_value(&mut v);
                }
                crate::crumbs::note("passwords", &format!("{method} timed out"));
                Err(CallErr::Timeout)
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(CallErr::Closed),
        }
    }
}

/// Overwrite the bytes past the length (a drain leaves copies of moved bytes there).
fn wipe_spare(v: &mut Vec<u8>) {
    for b in v.spare_capacity_mut() {
        // SAFETY: a valid, aligned slot of this allocation; writing a u8 into it is always fine.
        unsafe { std::ptr::write_volatile(b.as_mut_ptr(), 0) };
    }
    std::sync::atomic::compiler_fence(Ordering::SeqCst);
}

// ---- the process ----

/// Google's signature on Chrome (team EQHXZ8M8AV, id com.google.Chrome), checked by
/// Security.framework before each start. Fails closed on any error.
pub(super) fn signed_by_google(exe: &Path) -> bool {
    use std::ffi::c_void;
    use std::os::unix::ffi::OsStrExt;
    type Ref = *const c_void;
    #[link(name = "Security", kind = "framework")]
    extern "C" {
        fn SecStaticCodeCreateWithPath(path: Ref, flags: u32, code: *mut Ref) -> i32;
        fn SecRequirementCreateWithString(text: Ref, flags: u32, req: *mut Ref) -> i32;
        fn SecStaticCodeCheckValidity(code: Ref, flags: u32, req: Ref) -> i32;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFURLCreateFromFileSystemRepresentation(alloc: Ref, buf: *const u8, len: isize, dir: u8) -> Ref;
        fn CFStringCreateWithBytes(alloc: Ref, bytes: *const u8, len: isize, encoding: u32, bom: u8) -> Ref;
        fn CFRelease(r: Ref);
    }
    const REQ: &str = r#"anchor apple generic and identifier "com.google.Chrome" and certificate leaf[subject.OU] = "EQHXZ8M8AV""#;
    const UTF8: u32 = 0x0800_0100; // kCFStringEncodingUTF8
    let b = exe.as_os_str().as_bytes();
    // SAFETY: documented CF and Security calls; every object made here is released once below.
    unsafe {
        let url = CFURLCreateFromFileSystemRepresentation(std::ptr::null(), b.as_ptr(), b.len() as isize, 0);
        let text = CFStringCreateWithBytes(std::ptr::null(), REQ.as_ptr(), REQ.len() as isize, UTF8, 0);
        let (mut code, mut req): (Ref, Ref) = (std::ptr::null(), std::ptr::null());
        let ok = !url.is_null()
            && !text.is_null()
            && SecStaticCodeCreateWithPath(url, 0, &mut code) == 0
            && SecRequirementCreateWithString(text, 0, &mut req) == 0
            && SecStaticCodeCheckValidity(code, 0, req) == 0;
        for r in [url, text, code, req] {
            if !r.is_null() {
                CFRelease(r);
            }
        }
        ok
    }
}

/// Move a fd to 10 or above, close-on-exec, so dup2 onto 3 and 4 can never clobber it.
fn high(fd: OwnedFd) -> std::io::Result<OwnedFd> {
    // SAFETY: fcntl on a fd we own; the new fd is owned by the OwnedFd below.
    let n = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 10) };
    if n < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(n) })
}

/// Chrome's command line (spike 13's lean set: about 188 MB, 9 processes).
fn args(profile: &Path) -> Vec<String> {
    let mut a: Vec<String> = ["--headless=new", "--remote-debugging-pipe", "--enable-unsafe-extension-debugging"].iter().map(|s| s.to_string()).collect();
    a.push(format!("--user-data-dir={}", profile.display()));
    a.extend(
        [
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-gpu",
            "--disable-background-networking",
            "--disable-sync",
            "--disable-component-update",
            "--disable-default-apps",
            "--disable-features=Translate",
            "--disable-background-timer-throttling",
            "--disable-backgrounding-occluded-windows",
            "--disable-component-extensions-with-background-pages",
            // Chrome's updater scheduler wakes GoogleUpdater about 20 s after start; this stops it
            // (checked 26/11/26: updater.log untouched for 60 s with it, touched at 20 s without, 3 runs each).
            "--disable-updater-scheduler",
            "about:blank",
        ]
        .iter()
        .map(|s| s.to_string()),
    );
    a
}

/// Start Chrome with our pipe on its fds 3 (commands in) and 4 (replies out).
fn spawn(exe: &Path, profile: &Path) -> std::io::Result<(Proc, Arc<Cdp>)> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    // macOS has no pipe2: a new pipe is inheritable until std marks it close-on-exec. Held from
    // here through the spawn, and by every other spawn in Iron, so no fork can catch it open.
    let _spawning = crate::spawn_lock();
    let (r_in, w_in) = std::io::pipe()?; // we write w_in; Chrome reads fd 3
    let (r_out, w_out) = std::io::pipe()?; // Chrome writes fd 4; we read r_out
    let (a, b) = (high(r_in.into())?, high(w_out.into())?);
    let home = std::env::var_os("HOME").ok_or_else(|| std::io::Error::other("no HOME"))?;
    let cs = |s: &[u8]| CString::new(s).map_err(|_| std::io::Error::other("a NUL in Chrome's command line"));
    let path = cs(exe.as_os_str().as_bytes())?;
    let mut argv = vec![path.clone()];
    for x in args(profile) {
        argv.push(cs(x.as_bytes())?);
    }
    let env = [cs(&[b"HOME=", home.as_bytes()].concat())?, cs(b"LANG=en_US.UTF-8")?];
    let pid = posix_spawn(&path, &argv, &env, a.as_raw_fd(), b.as_raw_fd())?;
    drop((a, b)); // only Chrome holds its ends now, so our end closing means EOF on its fd 3
    Ok((Proc(pid), Cdp::start(File::from(OwnedFd::from(r_out)), File::from(OwnedFd::from(w_in)))))
}

/// Start Chrome with `args` (after the path) and our pipe on its fds 3 and 4: the same spawn as
/// `spawn` (pipe, empty environment plus HOME and LANG, own process group, responsibility
/// disclaimed), for a caller with its own command line (mac/passkey.rs). `spawn` itself is left as
/// it was, so the password helper's path does not change.
pub(super) fn spawn_with(exe: &Path, args: &[String]) -> std::io::Result<(Proc, Arc<Cdp>)> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let _spawning = crate::spawn_lock();
    let (r_in, w_in) = std::io::pipe()?;
    let (r_out, w_out) = std::io::pipe()?;
    let (a, b) = (high(r_in.into())?, high(w_out.into())?);
    let home = std::env::var_os("HOME").ok_or_else(|| std::io::Error::other("no HOME"))?;
    let cs = |s: &[u8]| CString::new(s).map_err(|_| std::io::Error::other("a NUL in Chrome's command line"));
    let path = cs(exe.as_os_str().as_bytes())?;
    let mut argv = vec![path.clone()];
    for x in args {
        argv.push(cs(x.as_bytes())?);
    }
    let env = [cs(&[b"HOME=", home.as_bytes()].concat())?, cs(b"LANG=en_US.UTF-8")?];
    let pid = posix_spawn(&path, &argv, &env, a.as_raw_fd(), b.as_raw_fd())?;
    drop((a, b));
    Ok((Proc(pid), Cdp::start(File::from(OwnedFd::from(r_out)), File::from(OwnedFd::from(w_in)))))
}

/// Chrome, our child, by pid (posix_spawn gives no std Child).
pub(super) struct Proc(libc::pid_t);

impl Proc {
    pub(super) fn id(&self) -> u32 {
        self.0 as u32
    }

    /// Reap it (blocks until it exits).
    pub(super) fn wait(&mut self) -> std::io::Result<()> {
        loop {
            let mut st = 0;
            // SAFETY: waitpid on our own child, `st` is a valid place for its status.
            if unsafe { libc::waitpid(self.0, &mut st, 0) } >= 0 {
                return Ok(());
            }
            let e = std::io::Error::last_os_error();
            if e.kind() != std::io::ErrorKind::Interrupted {
                return Err(e);
            }
        }
    }
}

/// libsystem's `int responsibility_spawnattrs_setdisclaim(posix_spawnattr_t *, int)`: private, but
/// Chromium, LLDB and Qt call it for the same reason. Looked up at run time, so a macOS without it
/// gets a normal spawn (and a log line) instead of a launch failure.
type Disclaim = unsafe extern "C" fn(*mut libc::posix_spawnattr_t, libc::c_int) -> libc::c_int;

fn disclaim_fn() -> Option<Disclaim> {
    // SAFETY: dlsym only looks up a symbol by a NUL-terminated name.
    let p = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"responsibility_spawnattrs_setdisclaim".as_ptr()) };
    // SAFETY: a non-null `p` is libsystem's responsibility_spawnattrs_setdisclaim, a C function with
    // exactly the `Disclaim` signature (as Chromium, LLDB and Qt declare it); a code pointer and a
    // data pointer are the same size on Apple platforms.
    (!p.is_null()).then(|| unsafe { std::mem::transmute::<*mut libc::c_void, Disclaim>(p) })
}

/// The attributes and file actions of one posix_spawn, freed on drop.
struct SpawnSet {
    attr: libc::posix_spawnattr_t,
    acts: libc::posix_spawn_file_actions_t,
}

impl Drop for SpawnSet {
    fn drop(&mut self) {
        // SAFETY: each is destroyed once, and only if its init succeeded (non-null).
        unsafe {
            if !self.attr.is_null() {
                libc::posix_spawnattr_destroy(&mut self.attr);
            }
            if !self.acts.is_null() {
                libc::posix_spawn_file_actions_destroy(&mut self.acts);
            }
        }
    }
}

/// posix_spawn `path` with `argv` and exactly `env`, `fd3` and `fd4` dup'ed onto 3 and 4, /dev/null
/// on 0 to 2, every other fd closed (POSIX_SPAWN_CLOEXEC_DEFAULT), its own process group, a clear
/// signal mask and SIGPIPE back to default (as std's Command does), responsibility disclaimed.
fn posix_spawn(path: &std::ffi::CStr, argv: &[std::ffi::CString], env: &[std::ffi::CString], fd3: i32, fd4: i32) -> std::io::Result<libc::pid_t> {
    let ok = |r: libc::c_int| if r == 0 { Ok(()) } else { Err(std::io::Error::from_raw_os_error(r)) };
    let list = |v: &[std::ffi::CString]| v.iter().map(|c| c.as_ptr().cast_mut()).chain(std::iter::once(std::ptr::null_mut())).collect::<Vec<*mut libc::c_char>>();
    let (argv, env) = (list(argv), list(env));
    let mut s = SpawnSet { attr: std::ptr::null_mut(), acts: std::ptr::null_mut() };
    // SAFETY: plain libc calls on our own attribute and action objects (freed by SpawnSet); every
    // string is NUL-terminated and both lists end with a null pointer.
    unsafe {
        ok(libc::posix_spawnattr_init(&mut s.attr))?;
        ok(libc::posix_spawn_file_actions_init(&mut s.acts))?;
        let flags = libc::POSIX_SPAWN_CLOEXEC_DEFAULT | libc::POSIX_SPAWN_SETPGROUP | libc::POSIX_SPAWN_SETSIGMASK | libc::POSIX_SPAWN_SETSIGDEF;
        ok(libc::posix_spawnattr_setflags(&mut s.attr, flags as libc::c_short))?;
        ok(libc::posix_spawnattr_setpgroup(&mut s.attr, 0))?;
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        ok(libc::posix_spawnattr_setsigmask(&mut s.attr, &set))?;
        libc::sigaddset(&mut set, libc::SIGPIPE);
        ok(libc::posix_spawnattr_setsigdefault(&mut s.attr, &set))?;
        for (fd, mode) in [(0, libc::O_RDONLY), (1, libc::O_WRONLY), (2, libc::O_WRONLY)] {
            ok(libc::posix_spawn_file_actions_addopen(&mut s.acts, fd, c"/dev/null".as_ptr(), mode, 0))?;
        }
        ok(libc::posix_spawn_file_actions_adddup2(&mut s.acts, fd3, 3))?;
        ok(libc::posix_spawn_file_actions_adddup2(&mut s.acts, fd4, 4))?;
        match disclaim_fn().map(|f| f(&mut s.attr, 1)) {
            Some(0) => {}
            r => crate::crumbs::note("passwords", &format!("Chrome starts without the responsibility disclaim ({r:?}), so macOS may ask about App Management")),
        }
        let mut pid: libc::pid_t = 0;
        ok(libc::posix_spawn(&mut pid, path.as_ptr(), &s.acts, &s.attr, argv.as_ptr(), env.as_ptr()))?;
        Ok(pid)
    }
}

/// Has `pid` (our child) exited? Does not reap it, so its process group id stays ours.
pub(super) fn exited(pid: i32) -> bool {
    // SAFETY: waitid with WNOWAIT only reads the child's state into `info`.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let r = unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT) };
    r != 0 || info.si_pid != 0
}

// ---- the helper ----

/// The helper. In LIVE from right after the spawn (so a stop kills a booting Chrome too); `booted`
/// once the bridge is in.
struct Live {
    id: u64,
    cdp: Arc<Cdp>,
    child: Proc,
    booted: bool,
    sess: String,
    global: String,
    worker: String,
    paired: bool,
    /// The hello said canOpenPasswordsAppToNewPasswordSheet === true (step 3). Read once, when the hello lands.
    strong: bool,
    /// The hello said canFillOneTimeCodes === true (step 4: cmd 16 and 17). Read once, like `strong`.
    codes: bool,
    /// When the pairing was made (None until then); `watch` stops the helper PAIRED_FOR later.
    paired_at: Option<crate::hidden::Clock>,
    /// When it finished booting (its spawn until then): an unpaired helper is over a code wait
    /// plus one step later (`over`).
    born: crate::hidden::Clock,
    ext: Option<crx::Unpacked>,
    profile: PathBuf,
}

/// What one request needs, copied out so LIVE is never held during a call.
#[derive(Clone)]
struct H {
    id: u64,
    cdp: Arc<Cdp>,
    sess: String,
    global: String,
    worker: String,
}

static LIVE: Mutex<Option<Live>> = Mutex::new(None);
/// One request (and so one start and one pairing) at a time.
static OP: Mutex<()> = Mutex::new(());
/// Bumped by every stop, so a start that was under way when Ali locked throws its helper away.
static EPOCH: AtomicU64 = AtomicU64::new(0);
static NEXT: AtomicU64 = AtomicU64::new(1);
static QUIT: AtomicBool = AtomicBool::new(false);
/// The lifecycle lock. Held by a start from the sweep check until its Chrome is in LIVE, and by
/// every stop from taking the helper until its folders are deleted. `true` once the launch sweep
/// finished. Lock order: OP, then LIFE, then LIVE, then confirm.rs's PAIR. Never the other way.
static LIFE: Mutex<bool> = Mutex::new(false);
static APP: OnceLock<AppHandle> = OnceLock::new();

/// Call once in setup, on the main thread: remember the app and sweep what a crash left (off the main thread; a start waits for it).
pub fn init(app: &AppHandle) {
    let _ = APP.set(app.clone());
    crate::mac::names::init(app);
    crate::mac::save::init(app);
    crate::confirm::pair_on_cancel(cancel_bar);
    std::thread::spawn(|| {
        let mut swept = guard(&LIFE);
        launch_sweep(&mut swept);
    });
}

/// The launch sweep, once, under LIFE.
fn launch_sweep(swept: &mut bool) {
    if !*swept {
        if let Some(d) = data_dir() {
            recover(&chrome_path(), &d);
        }
        *swept = true;
    }
}

/// The usernames saved for exactly this page's origin (https only), and whether Apple's helper
/// will ask Touch ID at the password request (`Names::apple_asks`). Starts and pairs the helper if
/// needed (the code bar). Blocks; never call it on the main thread.
pub fn usernames(url: &str) -> Result<Names, &'static str> {
    // First of all: a lock from here on (even one that finds no helper) wins over this request.
    let epoch = EPOCH.load(Ordering::SeqCst);
    let o = passwords::origin(url)?;
    request(epoch, |h| {
        let v = bridge(h, "usernames", json!({"origin": o.as_str()}), request_limit(REQUEST))?;
        passwords::parse_names(v).map(|r| r.map(|(n, a)| Names(n, a))).map_err(|e| bad(e, "usernames"))
    })
}

/// The one password saved for `username` on exactly this page's origin. Blocks, like `usernames`.
#[cfg(feature = "selftest")]
pub fn password(url: &str, username: &str) -> Result<Secret, &'static str> {
    let epoch = EPOCH.load(Ordering::SeqCst); // first, as in `usernames`
    let o = passwords::origin(url)?;
    if username.len() > passwords::MAX_NAME {
        return Err(NO_LOGIN);
    }
    request(epoch, |h| {
        let v = bridge(h, "password", json!({"origin": o.as_str(), "username": username}), request_limit(PASSWORD_REQUEST))?;
        passwords::parse_password(v).map_err(|e| bad(e, "password"))
    })
}

/// Phase 6 step 1, the field menu: the usernames for exactly this origin from the helper that is
/// already started, booted and paired right now, and that helper's id (its generation). With
/// `want`, only helper `want`. Never starts, boots or pairs a helper (so a click on a login field
/// never starts Chrome or shows the code bar): no such helper is STOPPED. OP is held from the
/// look at LIVE to the check after the reply, so no other request can start, pair or swap the
/// helper in between, and a stop meanwhile drops the reply (as in `request`). Blocks; never call
/// it on the main thread. `_touch` has no effect since the idle stop went (02/12/26: a pairing
/// lasts PAIRED_FOR whatever the use); kept so the callers in fill.rs, names.rs and save.rs stay as they are.
pub fn names_paired(url: &str, want: Option<u64>, _touch: bool) -> Result<(Names, u64), &'static str> {
    let epoch = EPOCH.load(Ordering::SeqCst); // first, as in `usernames`
    let o = passwords::origin(url)?;
    let mut id = 0;
    let n = request_on(epoch, |_| paired(want), |h| {
        id = h.id;
        let v = bridge(h, "usernames", json!({"origin": o.as_str()}), request_limit(REQUEST))?;
        passwords::parse_names(v).map(|r| r.map(|(n, a)| Names(n, a))).map_err(|e| bad(e, "usernames"))
    })?;
    Ok((n, id))
}

/// Phase 6 step 3: did helper `id`'s hello say it can open the Passwords app's New Password sheet?
/// False for anything else (no such helper, not booted or paired, dead, a held LIVE): fail closed.
/// Never waits (the main thread asks this when it builds a menu).
pub fn strong_cap(id: u64) -> bool {
    let Ok(g) = LIVE.try_lock() else { return false };
    g.as_ref().is_some_and(|l| l.id == id && l.strong && l.paired && l.booted && !l.cdp.is_dead())
}

/// Phase 6 step 3: ask helper `want` (the paired one only, never a start or pairing) to open the
/// Passwords app's New Password sheet for this page's origin: Apple's cmd 13, sent as "https://" and
/// the bare host. No reply is read: only whether the request went out. Blocks; never call it on the
/// main thread.
pub fn strong_paired(url: &str, want: u64) -> Result<(), &'static str> {
    let epoch = EPOCH.load(Ordering::SeqCst);
    let o = passwords::origin(url)?;
    // Always https (the selftest's http fixture is asked as https too, the bridge only takes https).
    let asked = format!("https://{}", o.as_str().split_once("://").map_or("", |(_, r)| r));
    request_on(epoch, |_| paired(Some(want)).and_then(|h| if strong_cap(want) { Ok(h) } else { Err(STOPPED) }), |h| {
        let v = bridge(h, "strong", json!({"origin": asked}), request_limit(REQUEST))?;
        passwords::parse_step(v).map_err(|e| bad(e, "strong"))
    })
}

/// Phase 6 step 4: did helper `id`'s hello say canFillOneTimeCodes? Same rules as `strong_cap`.
pub fn codes_cap(id: u64) -> bool {
    let Ok(g) = LIVE.try_lock() else { return false };
    g.as_ref().is_some_and(|l| l.id == id && l.codes && l.paired && l.booted && !l.cdp.is_dead())
}

/// Phase 6 step 4: the usernames of the verification codes Apple's helper has for exactly this
/// origin (cmd 16; any code in the reply is dropped inside the worker), from the paired helper
/// only, as `names_paired` (never a start or pairing; refused unless its hello said
/// canFillOneTimeCodes). `apple_asks`: the reply's RequiresUserAuthenticationToFill.
pub fn codes_paired(url: &str, want: Option<u64>, _touch: bool) -> Result<(Names, u64), &'static str> {
    let epoch = EPOCH.load(Ordering::SeqCst);
    let o = passwords::origin(url)?;
    let mut id = 0;
    let n = request_on(epoch, |_| paired(want).and_then(|h| if codes_cap(h.id) { Ok(h) } else { Err(STOPPED) }), |h| {
        id = h.id;
        let v = bridge(h, "codes", json!({"origin": o.as_str()}), request_limit(REQUEST))?;
        passwords::parse_names(v).map(|r| r.map(|(n, a)| Names(n, a))).map_err(|e| bad(e, "codes"))
    })?;
    Ok((n, id))
}

/// Phase 6 step 4: the verification code for `username` on exactly this origin (cmd 17, which
/// Apple's helper may guard with its own Touch ID), from helper `want` only. Only 4 to 10 ASCII
/// digits come back (the bridge checks, and so does `parse_code`; anything else stops the helper).
/// Blocks; never call it on the main thread.
pub fn code_paired(url: &str, username: &str, want: u64) -> Result<Secret, &'static str> {
    let epoch = EPOCH.load(Ordering::SeqCst);
    let o = passwords::origin(url)?;
    if username.len() > passwords::MAX_NAME {
        return Err(NO_OTP);
    }
    request_on(epoch, |_| paired(Some(want)).and_then(|h| if codes_cap(want) { Ok(h) } else { Err(STOPPED) }), |h| {
        let mut v = bridge(h, "code", json!({"origin": o.as_str(), "username": username}), request_limit(PASSWORD_REQUEST))?;
        // The bridge adds Apple's odd STATUS to a "no code" refusal: log the number only.
        if let Some(s) = v.as_object_mut().filter(|m| m.get("ok") == Some(&Value::Bool(false))).and_then(|m| m.remove("status")) {
            crate::crumbs::note("passwords", &format!("code reply STATUS {}", s.as_i64().unwrap_or(-1)));
        }
        passwords::parse_code(v).map_err(|e| bad(e, "code"))
    })
}

/// Phase 6 step 2: save one login for exactly this page's origin through helper `want` only (never
/// a start or pairing): Apple's cmd 6 ACT 4 with the bare host, `user` and `pw` (the bridge sends
/// it as Apple's own save does; the helper decides add or update and asks Ali with its own dialog or
/// Touch ID). No reply comes (spike 14 live run): Ok means it went out. `pw` is moved into the one
/// message and wiped after the write. Blocks; never call it on the main thread.
pub fn save_paired(url: &str, user: &str, pw: Secret, want: u64) -> Result<(), &'static str> {
    let epoch = EPOCH.load(Ordering::SeqCst);
    let o = passwords::origin(url)?;
    if user.is_empty() || user.len() > passwords::MAX_NAME || pw.expose().is_empty() || pw.expose().len() > passwords::MAX_SECRET {
        return Err(crate::mac::save::SAVE_FAILED);
    }
    request_on(epoch, |_| paired(Some(want)), move |h| {
        let mut a = serde_json::Map::new();
        a.insert("origin".into(), Value::String(o.as_str().to_string()));
        a.insert("username".into(), Value::String(user.to_string()));
        a.insert("password".into(), Value::String(pw.into_string()));
        let v = bridge(h, "save", Value::Object(a), request_limit(REQUEST))?;
        passwords::parse_step(v).map_err(|e| bad(e, "save"))
    })
}

/// The one password for `username` from helper `want` only, under the same rules as `names_paired`
/// (a pick from the field menu never starts or pairs a helper either).
pub fn password_paired(url: &str, username: &str, want: u64) -> Result<Secret, &'static str> {
    let epoch = EPOCH.load(Ordering::SeqCst);
    let o = passwords::origin(url)?;
    if username.len() > passwords::MAX_NAME {
        return Err(NO_LOGIN);
    }
    request_on(epoch, |_| paired(Some(want)), |h| {
        let v = bridge(h, "password", json!({"origin": o.as_str(), "username": username}), request_limit(PASSWORD_REQUEST))?;
        passwords::parse_password(v).map_err(|e| bad(e, "password"))
    })
}

/// The live, booted, paired helper's id, if there is one and it is not past its life (`over`:
/// the names cache is read with no OP, so this is where the day limit holds for it). Never waits: a held LIVE is None (the
/// main thread asks this on a page click).
pub fn paired_id() -> Option<u64> {
    paired_now().ok().flatten()
}

/// `paired_id`, but a LIVE held by another thread is Err (busy: ask again later), not "no helper".
/// LIVE is only ever held for a moment, so a few tries almost always get it; never waits long.
pub fn paired_now() -> Result<Option<u64>, ()> {
    for _ in 0..20 {
        if let Ok(g) = LIVE.try_lock() {
            return Ok(g.as_ref().filter(|l| l.paired && l.booted && !l.cdp.is_dead() && !over(l)).map(|l| l.id));
        }
        std::thread::yield_now();
    }
    Err(())
}

/// The live helper if it is booted and paired (and is `want`, if given). Under OP only.
fn paired(want: Option<u64>) -> Result<H, &'static str> {
    if QUIT.load(Ordering::SeqCst) {
        return Err(STOPPED);
    }
    guard(&LIVE).as_ref().filter(|l| l.paired && l.booted && !l.cdp.is_dead() && !over(l) && want.is_none_or(|w| w == l.id)).map(Live::handles).ok_or(STOPPED)
}

/// Is a paired helper running, not past its life? (The key button's dot, the Lock item.)
pub fn is_paired() -> bool {
    guard(&LIVE).as_ref().is_some_and(|l| l.paired && !over(l))
}

/// Tell the chrome whether a paired helper runs now (the key button's dot), and the field menu
/// (new page loads get its script only while one is paired). Never holds a lock.
fn tell_paired() {
    let paired = is_paired();
    crate::mac::names::paired(paired);
    if let Some(app) = APP.get() {
        use tauri::Emitter;
        let _ = app.emit_to(crate::ipc_guard::CHROME, "pw-paired", paired);
    }
}

/// "Lock passwords" (the key menu, the Passwords menu, pw_lock): stop the helper now, so the next
/// use asks a new code. A start under way is thrown away.
pub fn lock() {
    stop_if(None);
}

/// Iron is quitting: stop the helper and start no other.
pub fn quit() {
    QUIT.store(true, Ordering::SeqCst);
    stop_if(None);
}

fn bad(e: &'static str, what: &str) -> CallErr {
    crate::crumbs::note("passwords", &format!("bad {what} reply: {e}"));
    CallErr::Bad
}

/// Run one request on a paired helper. Bridge refusals map to Iron's sentences; anything that is
/// not a plain "no login" stops the helper (fail closed): the next click starts fresh.
/// `epoch` is EPOCH as the public call began.
fn request<T>(epoch: u64, f: impl FnOnce(&H) -> Result<Result<T, Refused>, CallErr>) -> Result<T, &'static str> {
    request_on(epoch, ready, f)
}

/// `request` with the helper from `get` (`ready`: start and pair if needed; `paired`: only the
/// paired one), taken under OP.
fn request_on<T>(epoch: u64, get: impl FnOnce(u64) -> Result<H, &'static str>, f: impl FnOnce(&H) -> Result<Result<T, Refused>, CallErr>) -> Result<T, &'static str> {
    if objc2::MainThreadMarker::new().is_some() {
        return Err(STOPPED);
    }
    let _op = match OP.try_lock() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return Err(BUSY),
    };
    let h = get(epoch)?;
    // Apple's reply carries no id, so nothing else may be able to send cmd 4 or 5 (see the top).
    if !only_ours(&h) {
        crate::crumbs::note("passwords", "request refused: another target is open");
        stop_if(Some(h.id));
        return Err(STOPPED);
    }
    // The day limit, right before the send (the target check above can take a while).
    if expired(h.id) {
        crate::crumbs::note("passwords", "the pairing ran out before the request, stopping the helper");
        stop_if(Some(h.id));
        return Err(STOPPED);
    }
    let r = f(&h);
    // A lock while the reply was on its way: the value is dropped (Secret and Names wipe
    // themselves) and nothing is given.
    let live = still(h.id) && EPOCH.load(Ordering::SeqCst) == epoch;
    if !live {
        drop(r);
        return Err(STOPPED);
    }
    // The limit passed while the reply was on its way: dropped the same way, and the helper stops.
    if expired(h.id) {
        drop(r);
        crate::crumbs::note("passwords", "the pairing ran out during the request, reply dropped, stopping the helper");
        stop_if(Some(h.id));
        return Err(STOPPED);
    }
    let out = match r {
        Ok(Ok(v)) => Ok(Ok(v)),
        Ok(Err(Refused(w))) => match w.as_str() {
            "no login" => Ok(Err(NO_LOGIN)),
            "none for this site" => {
                crate::crumbs::note("passwords", "Apple sent logins, none for this site");
                Ok(Err(NO_LOGIN))
            }
            "ambiguous" => Ok(Err(TWO_PASSWORDS)),
            "no code" => Ok(Err(NO_OTP)),
            "too many" => Ok(Err(TOO_MANY)),
            _ => {
                crate::crumbs::note("passwords", &format!("the bridge said {w:?}, stopping the helper"));
                Err(())
            }
        },
        Err(e) => {
            crate::crumbs::note("passwords", &format!("request failed ({e:?}), stopping the helper"));
            Err(())
        }
    };
    out.unwrap_or_else(|()| {
        stop_if(Some(h.id));
        Err(STOPPED)
    })
}

/// A started, paired helper: the live one, or a new one (start, then the code bar).
fn ready(epoch: u64) -> Result<H, &'static str> {
    if QUIT.load(Ordering::SeqCst) {
        return Err(STOPPED);
    }
    // A helper past its life (`over`) is replaced like a dead one: this click asks a new code.
    let cur = guard(&LIVE).as_ref().map(|l| (l.handles(), l.paired, l.cdp.is_dead() || !l.booted || over(l)));
    let (h, paired) = match cur {
        Some((h, p, false)) => (h, p),
        Some((h, _, true)) => {
            stop_if(Some(h.id));
            (start(epoch)?, false)
        }
        None => {
            #[cfg(feature = "selftest")]
            test::gate();
            (start(epoch)?, false)
        }
    };
    if !paired {
        pair(&h)?;
    }
    Ok(h)
}

impl Live {
    fn handles(&self) -> H {
        H { id: self.id, cdp: self.cdp.clone(), sess: self.sess.clone(), global: self.global.clone(), worker: self.worker.clone() }
    }
}

fn still(id: u64) -> bool {
    guard(&LIVE).as_ref().is_some_and(|l| l.id == id)
}

fn data_dir() -> Option<PathBuf> {
    // The profile's folder (each profile pairs on its own; `part_dir` is the selftest's control seam).
    APP.get().map(|a| crate::profiles::part_dir("apw", &a.state::<crate::db::DataDir>().0))
}

/// A profile folder name of ours: "apw-chrome-<n>", or "apw-chrome" (the first build's one name).
fn ours_name(name: &str) -> bool {
    name == PROFILE || name.strip_prefix(PROFILE).and_then(|r| r.strip_prefix('-')).is_some_and(|n| (1..=20).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Exactly `--user-data-dir=<data>/<one of our folder names>`.
fn ours_flag(a: &str, data: &Path) -> bool {
    let Some(p) = a.strip_prefix("--user-data-dir=").map(Path::new) else { return false };
    p.parent() == Some(data) && p.file_name().and_then(|n| n.to_str()).is_some_and(ours_name)
}

/// Delete every profile folder of ours. Only under LIFE with no helper.
fn remove_all_profiles(data: &Path) {
    let Ok(rd) = std::fs::read_dir(data) else { return };
    for e in rd.flatten() {
        if e.file_name().to_str().is_some_and(ours_name) {
            remove_profile(&e.path());
        }
    }
}

fn chrome_path() -> PathBuf {
    #[cfg(feature = "selftest")]
    if let Some(p) = guard(&test::CHROME).clone() {
        return p;
    }
    PathBuf::from(CHROME)
}

fn chrome_signed(exe: &Path) -> bool {
    // The selftest's fake Chrome is Iron's own binary, which Google did not sign.
    #[cfg(feature = "selftest")]
    if guard(&test::CHROME).is_some() {
        return true;
    }
    signed_by_google(exe)
}

fn manifest_path() -> PathBuf {
    #[cfg(feature = "selftest")]
    if let Some(p) = guard(&test::MANIFEST).clone() {
        return p;
    }
    PathBuf::from(APPLE_MANIFEST)
}

/// The checked extension. The selftest runner never downloads (its cache is the fixture).
fn extension(data: &Path) -> Result<crx::Verified, &'static str> {
    #[cfg(feature = "selftest")]
    if crate::mac::auth::RUNNER_ON.load(Ordering::SeqCst) {
        return crx::cached_only(data);
    }
    crx::fetch_or_cached(data)
}

/// A new empty profile (0700) with Apple's native messaging manifest copied in, as apwlib does.
fn fresh_profile(profile: &Path, manifest: &Path) -> Result<(), &'static str> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let m = std::fs::read(manifest).map_err(|_| NO_MANIFEST)?;
    let ok = m.len() <= 64 * 1024 && serde_json::from_slice::<Value>(&m).is_ok_and(|v| v["name"] == MANIFEST_NAME);
    if !ok {
        crate::crumbs::note("passwords", "Apple's manifest has an odd shape");
        return Err(NO_MANIFEST);
    }
    remove_profile(profile);
    let mut db = std::fs::DirBuilder::new();
    db.mode(0o700);
    db.create(profile)
        .and_then(|()| db.create(profile.join("NativeMessagingHosts")))
        .and_then(|()| {
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(profile.join(format!("NativeMessagingHosts/{MANIFEST_NAME}.json")))?
                .write_all(&m)
        })
        .map_err(|e| {
            crate::crumbs::note("passwords", &format!("profile: {e}"));
            STOPPED
        })
}

fn remove_profile(profile: &Path) {
    // remove_dir_all does not follow links.
    if let Err(e) = std::fs::remove_dir_all(profile) {
        if e.kind() != std::io::ErrorKind::NotFound {
            crate::crumbs::note("passwords", &format!("could not delete the helper profile: {e}"));
        }
    }
}

/// Start Chrome, load the checked extension, attach to Apple's worker, add the bridge. `epoch` is
/// EPOCH as the request began; any lock since then refuses the start.
fn start(epoch: u64) -> Result<H, &'static str> {
    let Some(data) = data_dir() else { return Err(STOPPED) };
    let exe = chrome_path();
    if !exe.is_file() {
        return Err(NO_CHROME);
    }
    if !chrome_signed(&exe) {
        crate::crumbs::note("passwords", "Chrome does not carry Google's signature, not starting it");
        return Err(NO_CHROME);
    }
    let id = NEXT.fetch_add(1, Ordering::SeqCst);
    let profile = data.join(format!("{PROFILE}-{id}"));
    // Outside LIFE: a download can take 30 s, and quit (main thread) must not wait on it.
    let verified = extension(&data)?;
    let (cdp, ext) = {
        let mut life = guard(&LIFE);
        launch_sweep(&mut life);
        // A stop since this request began (lock, quit) wins: no Chrome starts.
        if EPOCH.load(Ordering::SeqCst) != epoch || QUIT.load(Ordering::SeqCst) {
            return Err(STOPPED);
        }
        fresh_profile(&profile, &manifest_path())?;
        #[cfg(feature = "selftest")]
        {
            *guard(&test::LAST_PROFILE) = Some(profile.clone());
        }
        let ext = match crx::unpack(&verified) {
            Ok(u) => u,
            Err(e) => {
                remove_profile(&profile);
                return Err(e);
            }
        };
        let (child, cdp) = match spawn(&exe, &profile) {
            Ok(x) => x,
            Err(e) => {
                crate::crumbs::note("passwords", &format!("could not start Chrome: {e}"));
                remove_profile(&profile);
                return Err(NO_CHROME);
            }
        };
        // In LIVE before LIFE is let go: from here every stop finds and kills this Chrome.
        let live = Live { id, cdp: cdp.clone(), child, booted: false, sess: String::new(), global: String::new(), worker: String::new(), paired: false, strong: false, codes: false, paired_at: None, born: crate::hidden::Clock::now(), ext: None, profile };
        let mut g = guard(&LIVE);
        if g.is_some() {
            // Not reachable under OP; fail closed anyway.
            drop(g);
            shutdown(live);
            return Err(STOPPED);
        }
        *g = Some(live);
        (cdp, ext)
    };
    let booted = boot(&cdp, &ext, &data);
    let mut g = guard(&LIVE);
    let h = match (booted, g.as_mut().filter(|l| l.id == id)) {
        (Ok((sess, global, worker, strong, codes)), Some(l)) => {
            (l.booted, l.sess, l.global, l.worker, l.strong, l.codes, l.ext, l.born) = (true, sess, global, worker, strong, codes, Some(ext), crate::hidden::Clock::now());
            l.handles()
        }
        (r, l) => {
            let was_live = l.is_some();
            drop(g);
            stop_if(Some(id));
            drop(ext); // after Chrome is gone
            return Err(if was_live { r.err().unwrap_or(STOPPED) } else { STOPPED });
        }
    };
    drop(g);
    let h2 = h.clone();
    std::thread::spawn(move || watch(h2));
    Ok(h)
}

fn boot(c: &Cdp, ext: &crx::Unpacked, data: &Path) -> Result<(String, String, String, bool, bool), &'static str> {
    c.call("Browser.getVersion", json!({}), None, STEP).map_err(|_| NO_CHROME)?;
    // Right before the load: the folder must still hold exactly what was checked.
    if !crx::rehash(ext) {
        return Err(crx::CHECK_FAILED);
    }
    let path = ext.path().to_str().ok_or(crx::CHECK_FAILED)?;
    let loaded = c.call("Extensions.loadUnpacked", json!({"path": path}), None, STEP);
    // Chrome takes the id from the manifest key, not from Iron's check: it must be Apple's.
    if loaded.as_ref().ok().and_then(|v| v.get("id")).and_then(Value::as_str) != Some(crate::crxzip::EXT_ID) {
        crate::crumbs::note("passwords", "the extension load failed or gave another id");
        crx::load_failed(data);
        return Err(crx::CHECK_FAILED);
    }
    let worker = find_worker(c)?;
    if !targets_ok(c, &worker) {
        return Err(STOPPED);
    }
    let r = c.call("Target.attachToTarget", json!({"targetId": worker, "flatten": true}), None, STEP).map_err(|_| STOPPED)?;
    let sess = r.get("sessionId").and_then(Value::as_str).filter(|s| s.len() <= 128).ok_or(STOPPED)?.to_string();
    let s = Some(sess.as_str());
    let added = c.call("Runtime.evaluate", json!({"expression": BRIDGE, "returnByValue": true, "silent": true}), s, STEP).map_err(|_| STOPPED)?;
    if passwords::bridge_value(added) != Ok(json!("ok")) {
        crate::crumbs::note("passwords", "the bridge did not load");
        return Err(STOPPED);
    }
    let g = c.call("Runtime.evaluate", json!({"expression": "globalThis", "silent": true}), s, STEP).map_err(|_| STOPPED)?;
    let global = g.get("result").and_then(|r| r.get("objectId")).and_then(Value::as_str).filter(|s| s.len() <= 256).ok_or(STOPPED)?.to_string();
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(10) {
        if let Ok(i) = info_on(c, &sess, &global) {
            if i.hello {
                return Ok((sess, global, worker, i.strong, i.codes));
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    crate::crumbs::note("passwords", "Apple's helper did not say hello");
    Err(STOPPED)
}

fn apple_prefix() -> String {
    format!("chrome-extension://{}/", crate::crxzip::EXT_ID)
}

/// Apple's extension worker, and only it: a service worker on chrome-extension://<Apple's id>/.
fn find_worker(c: &Cdp) -> Result<String, &'static str> {
    let prefix = apple_prefix();
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(10) {
        let ts = c.call("Target.getTargets", json!({}), None, STEP).map_err(|_| STOPPED)?;
        let list = ts.get("targetInfos").and_then(Value::as_array).ok_or(STOPPED)?;
        let found = list.iter().find(|t| t.get("type").and_then(Value::as_str) == Some("service_worker") && t.get("url").and_then(Value::as_str).is_some_and(|u| u.starts_with(&prefix)));
        if let Some(id) = found.and_then(|t| t.get("targetId")).and_then(Value::as_str).filter(|s| s.len() <= 128) {
            return Ok(id.to_string());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    crate::crumbs::note("passwords", "Apple's worker did not start");
    Err(STOPPED)
}

/// Nothing but our worker could send cmd 4 or 5: no other target of Apple's extension (a page, a
/// popup, a second worker) and no web page (Apple's content script). Fail closed on a bad answer.
fn targets_ok(c: &Cdp, worker: &str) -> bool {
    let prefix = apple_prefix();
    let Ok(ts) = c.call("Target.getTargets", json!({}), None, STEP) else { return false };
    let Some(list) = ts.get("targetInfos").and_then(Value::as_array) else { return false };
    let bad = list.iter().find(|t| {
        let (id, url) = (t.get("targetId").and_then(Value::as_str), t.get("url").and_then(Value::as_str));
        let Some(url) = url else { return true };
        let web = url.starts_with("http:") || url.starts_with("https:");
        (url.starts_with(&prefix) && id != Some(worker)) || web
    });
    if bad.is_some() {
        crate::crumbs::note("passwords", "another Apple target or a web page is open in the helper, stopping");
    }
    bad.is_none()
}

fn only_ours(h: &H) -> bool {
    targets_ok(&h.cdp, &h.worker)
}

/// Call one bridge function with a real argument (never pasted into source text).
fn bridge(h: &H, f: &'static str, arg: Value, timeout: Duration) -> Result<Value, CallErr> {
    bridge_on(&h.cdp, &h.sess, &h.global, f, arg, timeout)
}

fn bridge_on(c: &Cdp, sess: &str, global: &str, f: &'static str, arg: Value, timeout: Duration) -> Result<Value, CallErr> {
    let decl = format!("function(a){{ return this.__ironpw.{f}(a); }}");
    let mut params = json!({"objectId": global, "functionDeclaration": decl, "awaitPromise": true, "returnByValue": true, "silent": true});
    // Moved in, not given to json! (which copies): `call` wipes the one copy once it is written.
    let mut a = serde_json::Map::new();
    a.insert("value".into(), arg);
    params["arguments"] = Value::Array(vec![Value::Object(a)]);
    let r = c.call("Runtime.callFunctionOn", params, Some(sess), timeout)?;
    passwords::bridge_value(r).map_err(|e| bad(e, f))
}

fn info_on(c: &Cdp, sess: &str, global: &str) -> Result<passwords::Info, CallErr> {
    passwords::parse_info(&bridge_on(c, sess, global, "info", Value::Null, STEP)?).map_err(|e| bad(e, "info"))
}

/// The time left until `end`, at most STEP (every pairing wait stops at the 120 s deadline).
fn left(end: Instant) -> Duration {
    end.saturating_duration_since(Instant::now()).min(STEP)
}

fn step(h: &H, f: &'static str, arg: Value, end: Instant) -> bool {
    let t = left(end);
    if t.is_zero() {
        return false;
    }
    match bridge(h, f, arg, t).map(passwords::parse_step) {
        Ok(Ok(Ok(()))) => true,
        Ok(Ok(Err(Refused(w)))) => {
            crate::crumbs::note("passwords", &format!("{f}: the bridge said {w:?}"));
            false
        }
        other => {
            crate::crumbs::note("passwords", &format!("{f}: {:?}", other.err()));
            false
        }
    }
}

/// Poll Apple's state until it is one of `want`, or `end` passes; the last state seen.
fn wait_state(h: &H, want: &[&str], end: Instant) -> Option<String> {
    loop {
        let t = left(end);
        if t.is_zero() {
            return None;
        }
        let s = passwords::parse_info(&bridge(h, "info", Value::Null, t).ok()?).ok()?.state;
        if s.as_deref().is_some_and(|s| want.contains(&s)) || Instant::now() >= end || !still(h.id) {
            return s;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn pair_limit() -> Duration {
    #[cfg(feature = "selftest")]
    if let ms @ 1.. = test::PAIR_MS.load(Ordering::SeqCst) {
        return Duration::from_millis(ms);
    }
    PAIR_LIMIT
}

fn request_limit(normal: Duration) -> Duration {
    #[cfg(feature = "selftest")]
    if let ms @ 1.. = test::REQUEST_MS.load(Ordering::SeqCst) {
        return Duration::from_millis(ms);
    }
    normal
}

fn paired_for() -> Duration {
    #[cfg(feature = "selftest")]
    if let ms @ 1.. = test::PAIRED_MS.load(Ordering::SeqCst) {
        return Duration::from_millis(ms);
    }
    PAIRED_FOR
}

/// Pairing: ask Apple for a challenge (macOS shows a code), show the code bar, send what Ali types.
/// 3 wrong codes, 120 s or Cancel stop the helper. Cancel stays set on the bar until it closes. The
/// switch to paired and the Cancel decision are one step under PAIR (`pair_commit`, inside LIVE):
/// either Cancel came first and the helper never counts as paired, or the commit came first and a
/// later Cancel is refused. An accepted Cancel stops the helper by its id (`cancel_bar`), so the
/// stop finds it even after the bar is gone.
fn pair(h: &H) -> Result<(), &'static str> {
    use crate::confirm::{pair_cancelled, PairAnswer};
    let Some(app) = APP.get() else { return Err(STOPPED) };
    let deadline = Instant::now() + pair_limit();
    let bar = crate::confirm::pair_open(app, h.id);
    let mut wrong = 0;
    let r = loop {
        if pair_cancelled(bar) {
            break Err(CANCELLED);
        }
        if !still(h.id) {
            break Err(STOPPED);
        }
        if !step(h, "challenge", Value::Null, deadline) {
            crate::crumbs::note("passwords", "pairing: the challenge step failed");
            break Err(LOCKED);
        }
        let got = wait_state(h, &["MSG1Set"], deadline.min(Instant::now() + Duration::from_secs(10)));
        if got.as_deref() != Some("MSG1Set") {
            crate::crumbs::note("passwords", &format!("pairing: no MSG1Set after the challenge (state {got:?})"));
            break Err(STOPPED);
        }
        let code = match crate::confirm::pair_wait(bar, deadline, || !still(h.id)) {
            PairAnswer::Code(c) => c,
            PairAnswer::Cancel => break Err(CANCELLED),
            PairAnswer::Timeout => break Err(NO_CODE),
            PairAnswer::Closed => break Err(STOPPED),
        };
        let sent = step(h, "pin", json!(code.as_str()), deadline);
        drop(code);
        if !sent {
            crate::crumbs::note("passwords", "pairing: the code step failed");
            break Err(LOCKED);
        }
        match wait_state(h, &["SessionKeySet", "NotInSession"], deadline.min(Instant::now() + Duration::from_secs(20))).as_deref() {
            Some("SessionKeySet") => {
                let mut g = guard(&LIVE);
                break match g.as_mut().filter(|l| l.id == h.id) {
                    Some(l) => match crate::confirm::pair_commit(bar, || (l.paired, l.paired_at) = (true, Some(crate::hidden::Clock::now()))) {
                        true => Ok(()),
                        false => Err(CANCELLED),
                    },
                    None => Err(STOPPED),
                };
            }
            Some("NotInSession") => crate::crumbs::note("passwords", "pairing: wrong code"),
            other => {
                crate::crumbs::note("passwords", &format!("pairing: no session after the code (state {other:?})"));
                break Err(STOPPED);
            }
        }
        wrong += 1;
        if wrong >= WRONG_LIMIT {
            break Err(WRONG3);
        }
        crate::confirm::pair_wrong(app, bar);
    };
    // Read before the close: a Cancel turns any failure into "cancelled".
    let r = match r {
        Err(_) if pair_cancelled(bar) => Err(CANCELLED),
        Err(STOPPED) if Instant::now() >= deadline => Err(NO_CODE), // a wait cut at the deadline
        r => r,
    };
    crate::crumbs::note("passwords", &format!("pairing: {}", if r.is_ok() { "paired" } else { "ended without pairing" }));
    crate::confirm::pair_close(app, bar);
    tell_paired();
    r.inspect_err(|_| stop_if(Some(h.id)))
}

/// An accepted Cancel (confirm.rs calls it on its own thread): stop helper `id`, if still live. A
/// newer helper has another id and is left alone.
fn cancel_bar(id: u64) {
    stop_if(Some(id));
}

/// Is helper `l` past its life? PAIRED_FOR after its pairing, or, never paired, the code wait plus
/// one step after it booted. On the clock that counts sleep (`hidden::Clock`; a failed read, a
/// sleep-counting clock that went back, or a wall clock put back by WALL_SLACK or more counts as over). The watcher stops such a helper once no request runs, and
/// every request checks it too (under OP, before it sends and before it gives a reply), so a
/// request that wins OP after a wake, or runs across the limit, gives nothing.
fn over(l: &Live) -> bool {
    let now = crate::hidden::Clock::now();
    match l.paired_at {
        Some(t) => t.since_with_slack(now, WALL_SLACK) >= paired_for(),
        None => l.born.since_with_slack(now, WALL_SLACK) >= pair_limit() + STEP,
    }
}

/// `over` for helper `id`; a helper that is gone counts as over.
fn expired(id: u64) -> bool {
    guard(&LIVE).as_ref().filter(|l| l.id == id).is_none_or(over)
}

/// One thread per helper: the worker keep-alive (an idle MV3 worker drops a half-done handshake
/// within seconds, apwlib's finding), the stop PAIRED_FOR after the pairing (on a clock that counts
/// sleep: Instant does not), and the reap of a helper whose pipe died. A helper still unpaired
/// past the code wait with no request running (pairing runs under OP, so only a pairing that
/// never finished) is stopped too: the old idle stop used to catch that one.
fn watch(h: H) {
    let mut poke = Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(100));
        let Some((since, dead, over)) = guard(&LIVE).as_ref().filter(|l| l.id == h.id).map(|l| (l.paired_at, l.cdp.is_dead(), over(l))) else { return };
        if dead {
            return stop_if(Some(h.id));
        }
        if over {
            // Not while a request runs: it ends first, then this stop.
            let op = match OP.try_lock() {
                Ok(g) => Some(g),
                Err(std::sync::TryLockError::Poisoned(p)) => Some(p.into_inner()), // as request() does
                Err(std::sync::TryLockError::WouldBlock) => None,
            };
            if let Some(op) = op {
                crate::crumbs::note("passwords", if since.is_some() { "the pairing is a day old, stopping the helper" } else { "never paired, stopping the helper" });
                let life = guard(&LIFE);
                let l = take(Some(h.id));
                drop(op); // a new request may start now; its start waits on LIFE for this shutdown
                shut(l);
                drop(life);
                return;
            }
        }
        if poke.elapsed() >= KEEP_ALIVE {
            poke = Instant::now();
            let _ = h.cdp.call("Runtime.evaluate", json!({"expression": "0", "silent": true}), Some(&h.sess), Duration::from_secs(5));
        }
    }
}

/// Stop the helper (only helper `id`, if given), from take to the last delete under LIFE. A stop of
/// every helper (lock, quit: `None`) bumps EPOCH even with no helper, so a request under way
/// starts nothing. A stop of one helper by id does not: it is the request's own cleanup (a dead or
/// failed helper) or Cancel's, and never concerns a start that has not begun. Returns once Chrome
/// is gone (quit relies on it).
fn stop_if(id: Option<u64>) {
    let _life = guard(&LIFE);
    shut(take(id));
}

fn take(id: Option<u64>) -> Option<Live> {
    // Every stop (lock, quit, the day limit, a dead or failed helper) forgets the field menu's names and
    // every login snapshot waiting for its Save bar.
    crate::mac::names::clear_cache();
    crate::mac::save::clear();
    let mut g = guard(&LIVE);
    let taken = match (g.as_ref(), id) {
        (Some(l), Some(i)) if l.id != i => None,
        (None, Some(_)) => None,
        _ => {
            if id.is_none() {
                EPOCH.fetch_add(1, Ordering::SeqCst);
            }
            g.take()
        }
    };
    drop(g);
    // Again after LIVE is empty: a names thread that pushed between the first clear and the take
    // checked paired_id before LIVE changed, so its entry is dropped here.
    crate::mac::names::clear_cache();
    taken
}

/// Only under LIFE.
fn shut(l: Option<Live>) {
    crate::confirm::pair_wake();
    if let Some(l) = l {
        // Before the waits: LIVE is already empty, so new page loads stop getting field.js now.
        tell_paired();
        shutdown(l);
    }
}

/// Only under LIFE. Close the pipe (Chrome exits on EOF), wait up to 2 s, kill the group, reap,
/// delete this helper's own folders.
fn shutdown(mut l: Live) {
    l.cdp.close();
    let pid = l.child.id() as i32;
    let t = Instant::now();
    while !exited(pid) && t.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(20));
    }
    // SAFETY: plain syscall. The leader is not reaped yet, so the group id is still ours.
    unsafe { libc::killpg(pid, libc::SIGKILL) };
    let _ = l.child.wait();
    #[cfg(feature = "selftest")]
    if let ms @ 1.. = test::SHUT_DELAY_MS.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(ms));
    }
    drop(l.ext.take());
    remove_profile(&l.profile);
}

// ---- recovery sweep ----

/// Kill a Chrome left by a crash, then delete every profile folder of ours in `data`. Recovery
/// only (pipe EOF is the protection); call it under LIFE with no helper. A match needs all of: our
/// uid, the real executable path (proc_pidpath, not argv) equal to Chrome's, and one of our exact
/// profile flags. The start time is read again right before the kill, so a pid that ended and was
/// reused in between is left alone. Returns how many were killed.
fn recover(exe: &Path, data: &Path) -> usize {
    let me = std::process::id() as i32;
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    let real = std::fs::canonicalize(exe).ok();
    let mut n = 0;
    for pid in all_pids() {
        if pid == me || pid <= 1 {
            continue;
        }
        let Some(first) = bsd_of(pid).filter(|b| b.pbi_uid == uid) else { continue };
        let Some(argv) = argv_of(pid) else { continue };
        if !argv.iter().skip(1).any(|a| ours_flag(a, data)) || real.is_none() || path_of(pid) != real {
            continue;
        }
        let same = |b: &libc::proc_bsdinfo| b.pbi_uid == uid && b.pbi_start_tvsec == first.pbi_start_tvsec && b.pbi_start_tvusec == first.pbi_start_tvusec;
        if !bsd_of(pid).is_some_and(|b| same(&b)) {
            continue;
        }
        // SAFETY: plain syscalls on the pid just matched. A group leader takes its group with it.
        unsafe {
            if libc::getpgid(pid) == pid {
                libc::killpg(pid, libc::SIGKILL);
            } else {
                libc::kill(pid, libc::SIGKILL);
            }
        }
        crate::crumbs::note("passwords", "swept a leftover helper");
        n += 1;
    }
    if n > 0 {
        std::thread::sleep(Duration::from_millis(200));
    }
    remove_all_profiles(data);
    n
}

/// The real path of the program a process runs (from the kernel, not from its argv).
pub(super) fn path_of(pid: i32) -> Option<PathBuf> {
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the buffer is valid for its size; the call writes at most that many bytes.
    let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if n <= 0 {
        return None;
    }
    buf.truncate(n as usize);
    String::from_utf8(buf).ok().map(PathBuf::from)
}

pub(super) fn all_pids() -> Vec<i32> {
    let mut v = vec![0i32; 8192];
    // SAFETY: the buffer is valid for its size in bytes; the call returns how many pids it wrote.
    let n = unsafe { libc::proc_listallpids(v.as_mut_ptr().cast(), (v.len() * 4) as libc::c_int) };
    v.truncate(n.max(0) as usize);
    v
}

/// uid and start time, among others.
pub(super) fn bsd_of(pid: i32) -> Option<libc::proc_bsdinfo> {
    // SAFETY: proc_pidinfo writes at most `size` bytes into `info`.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    let r = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&mut info as *mut libc::proc_bsdinfo).cast(), size) };
    (r == size).then_some(info)
}

/// A process's argv from KERN_PROCARGS2 (macOS only gives it for our own uid): argc, the exec path,
/// NUL padding, then argc NUL-terminated strings.
pub(super) fn argv_of(pid: i32) -> Option<Vec<String>> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut size: libc::size_t = 0;
    // SAFETY: the first call only asks for the size; the second writes at most `size` bytes.
    if unsafe { libc::sysctl(mib.as_mut_ptr(), 3, std::ptr::null_mut(), &mut size, std::ptr::null_mut(), 0) } != 0 || size < 4 || size > 1 << 20 {
        return None;
    }
    let mut buf = vec![0u8; size];
    if unsafe { libc::sysctl(mib.as_mut_ptr(), 3, buf.as_mut_ptr().cast(), &mut size, std::ptr::null_mut(), 0) } != 0 {
        return None;
    }
    buf.truncate(size);
    parse_procargs(&buf)
}

fn parse_procargs(buf: &[u8]) -> Option<Vec<String>> {
    let argc = i32::from_ne_bytes(buf.get(..4)?.try_into().ok()?);
    if !(1..=4096).contains(&argc) {
        return None;
    }
    let rest = &buf[4..];
    let exec_end = rest.iter().position(|&b| b == 0)?;
    let mut i = exec_end;
    while rest.get(i) == Some(&0) {
        i += 1;
    }
    let mut out = Vec::with_capacity(argc as usize);
    for part in rest.get(i..)?.split(|&b| b == 0).take(argc as usize) {
        out.push(String::from_utf8(part.to_vec()).ok()?);
    }
    (out.len() == argc as usize).then_some(out)
}

// ---- selftest seams (never in a normal build) ----

#[cfg(feature = "selftest")]
pub mod test {
    use super::*;
    /// The program started as Chrome (the selftest's fake), and Apple's manifest.
    pub static CHROME: Mutex<Option<PathBuf>> = Mutex::new(None);
    pub static MANIFEST: Mutex<Option<PathBuf>> = Mutex::new(None);
    /// Shorter pairing life, code wait and request limits (0: the real 24 h, 120 s and 25 s).
    pub static PAIRED_MS: AtomicU64 = AtomicU64::new(0);
    pub static PAIR_MS: AtomicU64 = AtomicU64::new(0);
    pub static REQUEST_MS: AtomicU64 = AtomicU64::new(0);
    /// A pause inside each shutdown, after the kill and before the deletes (a slow stop).
    pub static SHUT_DELAY_MS: AtomicU64 = AtomicU64::new(0);
    /// Hold a request in `ready()` after it saw no helper, before its start (`AT_GATE` says it is there).
    pub static HOLD: AtomicBool = AtomicBool::new(false);
    pub static AT_GATE: AtomicBool = AtomicBool::new(false);

    pub(super) fn gate() {
        while HOLD.load(Ordering::SeqCst) {
            AT_GATE.store(true, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(10));
        }
        AT_GATE.store(false, Ordering::SeqCst);
    }

    /// The profile folder of the last start.
    pub static LAST_PROFILE: Mutex<Option<PathBuf>> = Mutex::new(None);

    /// The running helper's pid and whether it is paired.
    pub fn live() -> Option<(i32, bool)> {
        guard(&LIVE).as_ref().map(|l| (l.child.id() as i32, l.paired))
    }

    /// The running helper's pid, profile and whether it is booted.
    pub fn live_profile() -> Option<(i32, PathBuf, bool)> {
        guard(&LIVE).as_ref().map(|l| (l.child.id() as i32, l.profile.clone(), l.booted))
    }

    pub fn last_profile() -> Option<PathBuf> {
        guard(&LAST_PROFILE).clone()
    }

    /// How many profile folders of ours are in the data folder.
    pub fn profiles_left() -> usize {
        let Some(d) = data_dir() else { return 0 };
        std::fs::read_dir(d).map(|rd| rd.flatten().filter(|e| e.file_name().to_str().is_some_and(ours_name)).count()).unwrap_or(0)
    }

    /// Close only Iron's end of the pipe (no kill) and time how long the helper takes to exit. Then
    /// the normal stop runs. Test only: it skips `tell_paired`, so the field script gate
    /// (`names::on`) keeps its old value until the next pairing or stop; its one line does not use it.
    pub fn close_pipe_and_time(limit: Duration) -> Option<Duration> {
        let _life = guard(&LIFE);
        let l = guard(&LIVE).take()?;
        EPOCH.fetch_add(1, Ordering::SeqCst);
        l.cdp.close();
        let pid = l.child.id() as i32;
        let t = Instant::now();
        while !exited(pid) && t.elapsed() < limit {
            std::thread::sleep(Duration::from_millis(5));
        }
        let took = exited(pid).then(|| t.elapsed());
        shutdown(l);
        took
    }

    /// Start the helper and load the extension, never pair (no challenge, so macOS shows nothing).
    pub fn start_only() -> Result<(), &'static str> {
        let _op = OP.try_lock().map_err(|_| BUSY)?;
        if guard(&LIVE).is_some() {
            return Err(BUSY);
        }
        start(EPOCH.load(Ordering::SeqCst)).map(|_| ())
    }

    pub fn unquit() {
        QUIT.store(false, Ordering::SeqCst);
    }

    /// Does `pid`'s argv carry one of our profile flags (the sweep's argv test alone)?
    pub fn argv_ours(pid: i32) -> bool {
        let (Some(d), Some(a)) = (data_dir(), argv_of(pid)) else { return false };
        a.iter().skip(1).any(|x| ours_flag(x, &d))
    }

    /// The launch sweep, by hand (none while a helper runs).
    pub fn sweep() -> usize {
        let _life = guard(&LIFE);
        if guard(&LIVE).is_some() {
            return 0;
        }
        data_dir().map(|d| recover(&chrome_path(), &d)).unwrap_or(0)
    }

    /// Post the sleep notification on NSWorkspace's own center (in this process only). Since 02/12/26
    /// nothing in Iron stops the helper on it; the selftest posts it to prove that.
    pub fn post_sleep() {
        use objc2::msg_send;
        use objc2::rc::Retained;
        use objc2::runtime::AnyObject;
        let nil: *const AnyObject = std::ptr::null();
        // SAFETY: a documented AppKit center and name; posting is synchronous on this thread.
        unsafe {
            let ws = objc2_app_kit::NSWorkspace::sharedWorkspace();
            let nc: Retained<AnyObject> = msg_send![&*ws, notificationCenter];
            let name = objc2_foundation::NSString::from_str("NSWorkspaceWillSleepNotification");
            let () = msg_send![&*nc, postNotificationName: &*name, object: nil];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair_of_pipes() -> (Arc<Cdp>, File, File) {
        let (r_in, w_in) = std::io::pipe().unwrap(); // the peer reads r_in
        let (r_out, w_out) = std::io::pipe().unwrap(); // the peer writes w_out
        let c = Cdp::start(File::from(OwnedFd::from(r_out)), File::from(OwnedFd::from(w_in)));
        (c, File::from(OwnedFd::from(r_in)), File::from(OwnedFd::from(w_out)))
    }

    /// Read one NUL-ended message from the peer side.
    fn read_msg(r: &mut File) -> Value {
        let mut b = vec![];
        let mut one = [0u8; 1];
        while r.read_exact(&mut one).is_ok() && one[0] != 0 {
            b.push(one[0]);
        }
        serde_json::from_slice(&b).unwrap()
    }

    #[test]
    fn a_reply_reaches_its_caller() {
        let (c, mut r, mut w) = pair_of_pipes();
        let t = std::thread::spawn(move || {
            let m = read_msg(&mut r);
            assert_eq!(m["method"], "Browser.getVersion");
            // An event and a reply for an unknown id first; both are ignored.
            w.write_all(b"{\"method\":\"Target.targetCreated\",\"params\":{}}\0{\"id\":999,\"result\":{}}\0").unwrap();
            w.write_all(format!("{{\"id\":{},\"result\":{{\"product\":\"x\"}}}}\0", m["id"]).as_bytes()).unwrap();
            (r, w)
        });
        assert_eq!(c.call("Browser.getVersion", json!({}), None, Duration::from_secs(5)), Ok(json!({"product": "x"})));
        let _keep = t.join().unwrap();
        assert!(!c.is_dead());
    }

    #[test]
    fn no_reply_times_out_and_a_late_one_is_dropped() {
        let (c, mut r, mut w) = pair_of_pipes();
        let t0 = Instant::now();
        assert_eq!(c.call("Runtime.evaluate", json!({}), None, Duration::from_millis(200)), Err(CallErr::Timeout));
        let took = t0.elapsed();
        assert!(took >= Duration::from_millis(200) && took < Duration::from_secs(2), "{took:?}");
        let m = read_msg(&mut r);
        w.write_all(format!("{{\"id\":{},\"result\":{{}}}}\0", m["id"]).as_bytes()).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert!(guard(&c.pending).is_empty());
        assert!(!c.is_dead());
    }

    #[test]
    fn chrome_error_is_refused() {
        let (c, mut r, mut w) = pair_of_pipes();
        let t = std::thread::spawn(move || {
            let m = read_msg(&mut r);
            w.write_all(format!("{{\"id\":{},\"error\":{{\"code\":-32000,\"message\":\"x\"}}}}\0", m["id"]).as_bytes()).unwrap();
            (r, w)
        });
        assert_eq!(c.call("Extensions.loadUnpacked", json!({}), None, Duration::from_secs(5)), Err(CallErr::Refused));
        let _keep = t.join().unwrap();
    }

    #[test]
    fn a_bad_message_closes_the_pipe_and_wakes_the_caller() {
        for bad in [&b"[1]\0"[..], b"{\"id\":\"1\",\"result\":{}}\0", b"not json\0", b"{\"id\":1,\"result\":{},\"x\":1}\0"] {
            let (c, mut r, mut w) = pair_of_pipes();
            let bad = bad.to_vec();
            let t = std::thread::spawn(move || {
                let _ = read_msg(&mut r);
                w.write_all(&bad).unwrap();
                // Our write end of fd 3 is closed: the peer reads EOF.
                let mut rest = vec![];
                let _ = r.read_to_end(&mut rest);
                w
            });
            let t0 = Instant::now();
            assert_eq!(c.call("Browser.getVersion", json!({}), None, Duration::from_secs(5)), Err(CallErr::Closed));
            assert!(t0.elapsed() < Duration::from_secs(2));
            assert!(c.is_dead());
            let _w = t.join().unwrap();
            assert_eq!(c.call("Browser.getVersion", json!({}), None, Duration::from_secs(1)), Err(CallErr::Closed));
        }
    }

    #[test]
    fn a_message_over_1_mb_closes_the_pipe() {
        let (c, mut r, mut w) = pair_of_pipes();
        let t = std::thread::spawn(move || {
            let _ = read_msg(&mut r);
            let big = vec![b'a'; passwords::MAX_MSG + 10];
            let _ = w.write_all(&big); // no NUL: the reader must give up, not grow forever
            let mut rest = vec![];
            let _ = r.read_to_end(&mut rest);
        });
        assert_eq!(c.call("Browser.getVersion", json!({}), None, Duration::from_secs(10)), Err(CallErr::Closed));
        assert!(c.is_dead());
        t.join().unwrap();
    }

    #[test]
    fn peer_gone_means_closed_at_once() {
        let (c, r, w) = pair_of_pipes();
        drop((r, w));
        std::thread::sleep(Duration::from_millis(100));
        let t0 = Instant::now();
        assert_eq!(c.call("Browser.getVersion", json!({}), None, Duration::from_secs(5)), Err(CallErr::Closed));
        assert!(t0.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn flags_are_the_lean_pipe_set() {
        let a = args(Path::new("/x/apw-chrome"));
        for f in ["--headless=new", "--remote-debugging-pipe", "--user-data-dir=/x/apw-chrome", "--disable-component-extensions-with-background-pages", "--disable-updater-scheduler", "about:blank"] {
            assert!(a.iter().any(|x| x == f), "{f}");
        }
        assert!(!a.iter().any(|x| x.starts_with("--remote-debugging-port")));
    }

    #[test]
    fn procargs_parse() {
        let mut b = 3i32.to_ne_bytes().to_vec();
        b.extend(b"/exe/path\0\0\0\0/exe/path\0--user-data-dir=/a b/apw-chrome\0about:blank\0HOME=/x\0");
        assert_eq!(parse_procargs(&b).unwrap(), vec!["/exe/path", "--user-data-dir=/a b/apw-chrome", "about:blank"]);
        assert_eq!(parse_procargs(&b[..10]), None);
        assert_eq!(parse_procargs(&0i32.to_ne_bytes()), None);
        let mut short = 5i32.to_ne_bytes().to_vec();
        short.extend(b"/e\0/e\0a\0");
        assert_eq!(parse_procargs(&short), None);
    }

    #[test]
    fn our_own_argv_reads_back() {
        let me = argv_of(std::process::id() as i32).unwrap();
        assert_eq!(me, std::env::args().collect::<Vec<_>>());
        let me = std::process::id() as i32;
        assert_eq!(bsd_of(me).map(|b| b.pbi_uid), Some(unsafe { libc::getuid() }));
        assert!(bsd_of(me).is_some_and(|b| b.pbi_start_tvsec > 0));
        assert_eq!(path_of(me), std::fs::canonicalize(std::env::current_exe().unwrap()).ok());
        assert_eq!(path_of(-5), None);
    }

    #[test]
    fn chrome_signature() {
        assert!(!signed_by_google(Path::new("/bin/ls")), "Apple's ls is not Google's");
        assert!(!signed_by_google(Path::new("/nonexistent/Google Chrome")));
        assert!(!signed_by_google(&std::env::current_exe().unwrap()));
        if Path::new(CHROME).is_file() {
            let t = Instant::now();
            assert!(signed_by_google(Path::new(CHROME)), "the installed Chrome");
            eprintln!("Chrome signature check took {} ms", t.elapsed().as_millis());
        }
    }

    #[test]
    fn only_our_profile_names_and_flags() {
        for n in ["apw-chrome", "apw-chrome-1", "apw-chrome-123456"] {
            assert!(ours_name(n), "{n}");
        }
        for n in ["apw-chrome-", "apw-chrome-1x", "apw-chrome-1-other", "apw-chromeX", "xapw-chrome-1", "apw-chrome-+1", "apw-chrome-123456789012345678901", ""] {
            assert!(!ours_name(n), "{n}");
        }
        let d = Path::new("/a b/data");
        assert!(ours_flag("--user-data-dir=/a b/data/apw-chrome-7", d));
        assert!(ours_flag("--user-data-dir=/a b/data/apw-chrome", d));
        for a in ["--user-data-dir=/a b/data/apw-chrome-7-other", "--user-data-dir=/a b/data/x/apw-chrome-7", "--user-data-dir=/a b/apw-chrome-7", "--user-data-dir=/a b/data", "/a b/data/apw-chrome-7", "--user-data-dir=apw-chrome-7"] {
            assert!(!ours_flag(a, d), "{a}");
        }
    }
}
