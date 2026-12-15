// The agent server (Phase 3 step 1): how Claude Code talks to Iron. It is off at every launch.
// On, it listens on a private Unix socket, `<data folder>/agent.sock`, and speaks MCP: one JSON-RPC
// message per line. Claude Code reaches it through `/usr/bin/nc -U <socket>` (spike 09).
//
// Who can connect: the data folder is 0700 and the socket 0600, and every connection's peer must be
// our own user (getpeereid). Web pages cannot reach a Unix socket at all.
// The sidebar job (step 7) has its own socket in its own private folder, made by `open_sidebar`
// for one `claude` job and gone with it. The global switch does not gate it (Ali's click in the
// sidebar is the consent); grants, confirms and Stop still apply. Each call carries a stop mark
// (`mark`): the Stop count, and for a sidebar call its job number, so the end of that job stops its
// calls too (`stopped`).
// Bounds: 2 outside connections (plus 1 for the sidebar job's own socket; when both are taken
// a new one pushes out the oldest idle one), a line of at most 1 MB, 5 s to finish a line once its
// first byte came, 10 s in all for one reply to be taken, 10 lines a second per connection, 20 broken
// lines in a row, and one call at a time (each connection has one thread that reads, answers, then
// reads again). An idle connection with nothing half sent may wait as long as it likes.
// Stop (the kill switch) never waits: it shuts every socket down, which wakes any thread blocked on
// it, and removes the socket file. No thread is ever joined.
//
// Windows: the same AF_UNIX socket through Winsock (win.rs), bridged by `iron.exe --mcp-bridge`, with
// the peer checked by its process's user (win::same_user) and, for the sidebar, by Claude's job object.
use crate::bucket::Bucket;
use serde::Serialize;
use serde_json::{json, Value};
use std::io::{ErrorKind, Read, Write};
use std::net::Shutdown;
#[cfg(windows)]
use crate::win::{UnixListener, UnixStream};
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(unix)]
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
#[cfg(unix)]
use std::os::unix::io::AsRawFd;
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};

pub const SOCKET: &str = "agent.sock";
/// Longest socket path in bytes. sun_path holds 104 with the closing NUL (spike 09 j).
pub const MAX_PATH: usize = 103;
/// Longest line in bytes. A longer one closes the connection.
pub const MAX_LINE: usize = 1 << 20;
/// Time to finish a line, from its first byte. A slow drip fails too.
pub const LINE_DEADLINE: Duration = Duration::from_secs(5);
/// Time for one reply to be taken by the client. A client that never reads is dropped.
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// Least time between two screenshots on one connection.
const SHOT_GAP: Duration = Duration::from_secs(1);
/// Calls per second per connection, and the burst a full bucket allows.
const RATE: f64 = 10.0;
const MAX_OUTSIDE: usize = 2;
const MAX_SIDEBAR: usize = 1;
/// Longest request id we echo back, in bytes.
const MAX_ID: usize = 128;
/// How often the listener looks for a new connection or a stop.
const POLL: Duration = Duration::from_millis(100);
/// Broken lines in a row before the connection is closed.
const MAX_BAD: u32 = 20;
/// Time to send "Iron already has 2 agent connections." to a refused client.
const FULL_WRITE: Duration = Duration::from_millis(100);
/// MCP versions Iron knows, newest first. Claude Code 2.1.331 asks for 2025-11-25.
const VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

pub const MENU_ON: &str = "agent_menu_on";
pub const MENU_STOP: &str = "agent_menu_stop";

// Iron's own fixed sentences. Errors never name a path or echo the request.
const START_FAILED: &str = "Could not turn on the agent server.";
const PATH_TOO_LONG: &str = "The agent socket path is too long.";
const STOPPED: &str = "Claude was stopped, so the agent stays off.";
const FULL: &str = "Iron already has 2 agent connections.";

/// Server threads still running (the listener and one per connection). Read by the selftest.
pub static THREADS: AtomicUsize = AtomicUsize::new(0);
/// The same for the sidebar job's socket.
pub static SIDE_THREADS: AtomicUsize = AtomicUsize::new(0);

/// Which slot a connection takes.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Outside,
    Sidebar,
}

struct Conn {
    id: u64,
    kind: Kind,
    /// A second handle to the same socket, so Stop can shut it down while its thread is blocked.
    stream: UnixStream,
    /// True while a call is being answered. Only idle connections may be pushed out.
    busy: Arc<AtomicBool>,
}

struct Live {
    path: PathBuf,
    /// Device and inode of the socket we bound. Stop removes the file only if it is still that one.
    file: (u64, u64),
    /// Set (under the LIVE lock) by Stop. The listener checks it before it admits anyone.
    stop: Arc<AtomicBool>,
    conns: Vec<Conn>,
}

static LIVE: Mutex<Option<Live>> = Mutex::new(None);
static NEXT: AtomicU64 = AtomicU64::new(1);
/// Bumped by every Stop (under LIVE). A start asked for before the latest Stop is dropped.
static STOPS: AtomicU64 = AtomicU64::new(0);

// Rule: nothing that can block (logging, a write to a client) runs while LIVE is held. Stop takes
// LIVE on the main thread.
fn live() -> MutexGuard<'static, Option<Live>> {
    LIVE.lock().unwrap_or_else(|e| e.into_inner())
}

// ---- stop marks ----

/// A stop mark's low half is the Stop count; its high half is the sidebar job's number (0 for an
/// outside call), so an outside call's mark is `stops()` itself.
const LOW: u64 = 0xFFFF_FFFF;

fn mark_of(stops: u64, job: u64) -> u64 {
    (job << 32) | (stops & LOW)
}

/// What `seen` must still equal for its call to go on. A Stop since changes the low half; for a
/// sidebar call, the end of its job (`side_job` is no longer its number) makes it never equal.
fn current(seen: u64, stops: u64, side_job: u64) -> u64 {
    let job = seen >> 32;
    if job != 0 && job != side_job {
        return !seen;
    }
    mark_of(stops, job)
}

/// The mark a call takes when it begins: `job` 0 for an outside call, else the sidebar job's number.
pub fn mark(job: u64) -> u64 {
    mark_of(STOPS.load(Ordering::SeqCst), job)
}

/// The sidebar job a mark belongs to (0: an outside call).
pub fn job_of(seen: u64) -> u64 {
    seen >> 32
}

/// `current` with the live values. Pure checks take this as their "stops" value.
pub fn now_mark(seen: u64) -> u64 {
    current(seen, STOPS.load(Ordering::SeqCst), SIDE_JOB.load(Ordering::SeqCst))
}

/// Has a Stop come since `seen` was taken, or has its sidebar job ended?
pub fn stopped(seen: u64) -> bool {
    now_mark(seen) != seen
}

/// Held by the main thread while it checks a call's mark and sends Claude's native input. Stop and
/// the end of a sidebar job take it once after they change the marks, so once they return no input
/// of a stopped call can go out. The main thread never waits on it (only it holds it), so a Stop
/// from the menu never blocks; a Stop from another thread waits at most for one send.
static INPUT: Mutex<()> = Mutex::new(());

/// Run `send` (on the main thread) only if `seen` is not stopped and the hidden page's store `gen`
/// (0 for a visible tab) is still live, with no Stop or retire able to land in between: the Stop
/// check under INPUT (Stop takes it once after its count), the store check and the send under the
/// retire gate (hidden::admit). None: stopped or torn down, nothing sent.
pub fn send_if_live<T>(seen: u64, gen: u64, send: impl FnOnce() -> T) -> Option<T> {
    let _g = INPUT.lock().unwrap_or_else(|e| e.into_inner());
    if stopped(seen) {
        return None;
    }
    crate::hidden::admit(gen, send)
}

pub fn input_barrier() {
    drop(INPUT.lock().unwrap_or_else(|e| e.into_inner()));
}

#[derive(Serialize, Clone, Copy, Debug, PartialEq)]
pub struct Status {
    pub on: bool,
    pub clients: usize,
}

pub fn status() -> Status {
    let g = live();
    Status { on: g.is_some(), clients: g.as_ref().map_or(0, |l| l.conns.len()) }
}

pub fn is_on() -> bool {
    live().is_some()
}

/// How many Stops so far, as an outside call's stop mark (`mark(0)`). Take it when a start is asked
/// for, and pass it to `start_if`. Every mark is made by `mark_of`, so all comparisons agree.
pub fn stops() -> u64 {
    mark(0)
}

// ---- the switch ----

/// The switch from the chrome or the menu. `seen` is `stops()` when the user asked. Off is the kill switch.
pub fn set(app: &AppHandle, on: bool, seen: u64) -> Result<Status, String> {
    let r = if on {
        // Tabs shared while the agent was off are frozen before the socket opens, then each goes
        // through the share decision once it is on.
        let fresh = (!is_on()).then(|| crate::tabs::freeze_shared(app)).unwrap_or_default();
        let r = start_if(&app.state::<crate::db::DataDir>().0, seen);
        if r.is_ok() {
            for (id, url, nav, freeze) in fresh {
                crate::agent_tools::shared(app, id, &url, nav, freeze, stops());
            }
        } else {
            crate::tabs::start_failed(app);
        }
        r
    } else {
        kill(app);
        Ok(())
    };
    sync_menu(app);
    r.map(|()| status())
}

/// The kill switch: "Stop Claude", `agent_stop`, or the switch off. Never blocks.
pub fn kill(app: &AppHandle) {
    // Let Claude Act Without Asking goes off with Stop and the agent switch (round 2).
    drop(crate::menu::full_click(app, false));
    stop();
    crate::claude::cancel();
    // Claude's tabs become normal tabs again (never blocks: no tab operation lock).
    crate::tabs::clear_agent(app);
    sync_menu(app);
}

/// Put the menu's check mark in step with the real state (a native check item flips itself on click).
pub fn sync_menu(app: &AppHandle) {
    if let Some(c) = crate::menu::check_item(app, MENU_ON) {
        let _ = c.set_checked(is_on());
    }
}

/// A failure: the fixed sentence for the caller, and the detail for the private log.
struct Fail(&'static str, String);

fn fail(what: &str, e: impl std::fmt::Display) -> Fail {
    Fail(START_FAILED, format!("{what}: {e}"))
}

#[cfg(unix)]
extern "C" {
    fn getuid() -> u32;
    fn getpeereid(fd: i32, uid: *mut u32, gid: *mut u32) -> i32;
    fn getsockopt(fd: i32, level: i32, name: i32, value: *mut std::ffi::c_void, len: *mut u32) -> i32;
    fn getpgid(pid: i32) -> i32;
    fn poll(fds: *mut PollFd, nfds: u32, timeout: i32) -> i32;
}

/// macOS <poll.h>: struct pollfd and its flags.
#[cfg(unix)]
#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}
#[cfg(unix)]
const POLLIN: i16 = 0x1;
#[cfg(unix)]
const POLLERR: i16 = 0x8;
#[cfg(unix)]
const POLLHUP: i16 = 0x10;
#[cfg(unix)]
const POLLNVAL: i16 = 0x20;

/// Has the client at the other end of `s` hung up? macOS poll says POLLHUP once the peer closed or
/// shut its side down, even with bytes still waiting (probed 26/11/26), so a pending line never hides it.
#[cfg(windows)]
fn hung_up(s: &UnixStream) -> bool {
    s.hung_up()
}
#[cfg(unix)]
fn hung_up(s: &UnixStream) -> bool {
    let mut p = PollFd { fd: s.as_raw_fd(), events: POLLIN, revents: 0 };
    // SAFETY: one valid pollfd for a socket this handle owns; a zero timeout never blocks.
    let n = unsafe { poll(&mut p, 1, 0) };
    (n < 0 && std::io::Error::last_os_error().kind() != ErrorKind::Interrupted) || (n > 0 && p.revents & (POLLHUP | POLLERR | POLLNVAL) != 0)
}

/// The outside connection a socket thread serves: its id, a second handle to its socket, and its
/// watch once it holds a borrow (`watch_conn`).
struct Me {
    id: u64,
    stream: UnixStream,
    watch: Option<Watch>,
}

thread_local! {
    /// The outside connection this thread serves. Dropped when the thread ends, which stops its watch.
    static ME: std::cell::RefCell<Option<Me>> = const { std::cell::RefCell::new(None) };
}

/// The outside connection the calling thread serves. 0: none (a sidebar job's, or a direct call).
pub fn this_conn() -> u64 {
    ME.with(|m| m.borrow().as_ref().map_or(0, |m| m.id))
}

/// How often a watch looks at the socket.
const WATCH_TICK: Duration = Duration::from_millis(50);

/// A running watch; it stops when this is dropped (with the connection's thread).
struct Watch(Arc<AtomicBool>);

impl Drop for Watch {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// Watch the outside connection the calling thread serves, from now until the connection ends (one
/// watch per connection; a second call finds it running). Whatever call is running, even one waiting
/// on a bar, once the client hangs up `gone(id)` runs, once, within 50 ms. False: not on an outside
/// connection, or no thread could start.
pub fn watch_conn(gone: fn(u64)) -> bool {
    ME.with(|m| {
        let mut m = m.borrow_mut();
        let Some(me) = m.as_mut() else { return false };
        if me.watch.is_some() {
            return true;
        }
        let (Ok(s), id) = (me.stream.try_clone(), me.id) else { return false };
        let stop = Arc::new(AtomicBool::new(false));
        let done = stop.clone();
        let spawned = std::thread::Builder::new().name("agent-watch".into()).spawn(move || {
            while !done.load(Ordering::SeqCst) {
                if hung_up(&s) {
                    gone(id);
                    return;
                }
                std::thread::sleep(WATCH_TICK);
            }
        });
        if spawned.is_err() {
            return false;
        }
        me.watch = Some(Watch(stop));
        true
    })
}

/// macOS <sys/un.h>: SOL_LOCAL and LOCAL_PEERPID.
#[cfg(unix)]
const SOL_LOCAL: i32 = 0;
#[cfg(unix)]
const LOCAL_PEERPID: i32 = 0x002;

/// The process group of the program at the other end of `s` (macOS LOCAL_PEERPID, then getpgid).
#[cfg(windows)]
fn peer_group(s: &UnixStream) -> Option<i32> {
    s.peer_pid().and_then(|p| i32::try_from(p).ok())
}
/// Is `peer` (from `peer_group`) in the sidebar job's group led by `leader`? macOS: the same process
/// group. Windows: the peer is in the job object of Claude's process (win.rs).
fn in_group(peer: Option<i32>, leader: Option<i32>) -> bool {
    match (peer, leader) {
        #[cfg(unix)]
        (Some(p), Some(l)) => p == l,
        #[cfg(windows)]
        (Some(p), Some(l)) => crate::win::in_tree(l as u32, p as u32),
        _ => false,
    }
}
#[cfg(unix)]
fn peer_group(s: &UnixStream) -> Option<i32> {
    let mut pid: i32 = 0;
    let mut len = std::mem::size_of::<i32>() as u32;
    // SAFETY: a live socket fd, and an out value and length of the right size (pid_t is i32).
    let r = unsafe { getsockopt(s.as_raw_fd(), SOL_LOCAL, LOCAL_PEERPID, (&mut pid as *mut i32).cast(), &mut len) };
    if r != 0 || pid <= 0 {
        return None;
    }
    // SAFETY: a plain system call with a plain number.
    let g = unsafe { getpgid(pid) };
    (g > 0).then_some(g)
}

#[cfg(unix)]
fn my_uid() -> u32 {
    // SAFETY: getuid takes nothing and cannot fail.
    unsafe { getuid() }
}

#[cfg(windows)]
fn peer_is_me(s: &UnixStream) -> bool {
    s.peer_pid().is_some_and(crate::win::same_user)
}
#[cfg(unix)]
fn peer_is_me(s: &UnixStream) -> bool {
    let (mut uid, mut gid) = (u32::MAX, u32::MAX);
    // SAFETY: a live socket fd, and two live out values of the right size (uid_t and gid_t are u32).
    let ok = unsafe { getpeereid(s.as_raw_fd(), &mut uid, &mut gid) } == 0;
    ok && uid == my_uid()
}

fn check_path(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    let len = path.as_os_str().as_bytes().len();
    #[cfg(windows)]
    let len = path.to_str().map_or(usize::MAX, str::len);
    if len > MAX_PATH {
        return Err(PATH_TOO_LONG.into());
    }
    Ok(())
}

/// None: nothing there. Some(true): a socket owned by us. Some(false): anything else.
fn ours_socket(path: &Path) -> Option<bool> {
    lstat(path).ok().map(|s| s.ours)
}

/// The folder the agent socket lives in for data folder `data`. macOS: the data folder itself.
/// Windows: a private folder under the user's Temp folder, because on some PCs an AF_UNIX socket
/// file under AppData can never be deleted again (error 1920, seen on Ali's PC 15/12/26), so the
/// next start could not bind.
pub fn socket_dir(data: &Path) -> std::path::PathBuf {
    #[cfg(windows)]
    return crate::win::sock_dir(data);
    #[cfg(not(windows))]
    data.to_path_buf()
}

/// Remove the socket file. Windows: by name (DeleteFileW); std opens the file first, which an
/// AF_UNIX socket file refuses.
fn unlink(path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    return crate::win::unlink(path);
    #[cfg(not(windows))]
    std::fs::remove_file(path)
}

/// What a look at the socket's place (links not followed) found: is it our socket, and what tells
/// this file from one put in its place later.
struct Lstat {
    ours: bool,
    id: (u64, u64),
}

/// macOS: a socket of our own user; its id is device and inode.
#[cfg(unix)]
fn lstat(path: &Path) -> std::io::Result<Lstat> {
    let m = std::fs::symlink_metadata(path)?;
    Ok(Lstat { ours: m.file_type().is_socket() && m.uid() == my_uid(), id: (m.dev(), m.ino()) })
}

/// Windows: an AF_UNIX socket file is a reparse point that no program can open (std's
/// symlink_metadata fails on it), so its attributes are read by name. In Iron's own private data
/// folder, anything that is not a folder counts as ours; its id is its creation time.
#[cfg(windows)]
fn lstat(path: &Path) -> std::io::Result<Lstat> {
    let (attrs, created) = crate::win::attrs(path)?;
    Ok(Lstat { ours: attrs & 0x10 == 0, id: (created, 0) })
}

/// A folder only we may use: macOS 0700 and ours. Windows: a folder under the user's own profile
/// (its default access list already keeps other users out).
fn private_dir(m: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    return m.is_dir() && m.uid() == my_uid() && m.mode() & 0o077 == 0;
    #[cfg(windows)]
    return m.is_dir();
}

/// Make the socket file owner-only (macOS 0600). Windows: it keeps the private folder's access list.
fn owner_only(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    return std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    #[cfg(windows)]
    {
        let _ = path;
        Ok(())
    }
}

/// A socket left by a crash is removed only if lstat shows it is ours. Anything else in its place
/// (a file, a link, another user's socket) is left alone and the server stays off.
fn clear_stale(path: &Path) -> Result<(), Fail> {
    match ours_socket(path) {
        None => Ok(()),
        Some(true) => unlink(path).map_err(|e| fail("remove the old socket", e)),
        Some(false) => Err(fail("start", "something that is not our socket is in its place")),
    }
}

/// At launch: the switch is off, so a socket left by a crash goes.
pub fn remove_stale(dir: &Path) {
    let dir = socket_dir(dir);
    if let Err(Fail(_, why)) = clear_stale(&dir.join(SOCKET)) {
        log(why);
    }
}

static LOG: OnceLock<SyncSender<String>> = OnceLock::new();

/// The private log (stderr), written by one logger thread. A stderr pipe nobody reads can block a
/// write, so no server thread, and never Stop, writes to stderr itself. With 64 lines waiting, new
/// ones are dropped.
fn log(msg: String) {
    let tx = LOG.get_or_init(|| {
        let (tx, rx) = sync_channel::<String>(64);
        let _ = std::thread::Builder::new().name("agent-log".into()).spawn(move || {
            for m in rx {
                eprintln!("agent: {m}");
            }
        });
        tx
    });
    let _ = tx.try_send(msg);
}

/// Turn the server on with its socket in `dir`, which must be our own private folder.
#[cfg(any(test, feature = "selftest"))]
pub fn start(dir: &Path) -> Result<(), String> {
    start_if(dir, stops())
}

/// Starts run one at a time. Stop never takes this lock.
static START: Mutex<()> = Mutex::new(());

/// `start`, unless a Stop came after `seen` (a queued click or call older than the latest Stop).
pub fn start_if(dir: &Path, seen: u64) -> Result<(), String> {
    let dir = socket_dir(dir);
    let r = {
        let _one = START.lock().unwrap_or_else(|e| e.into_inner());
        start_one(&dir, seen)
    };
    r.map_err(|Fail(say, why)| {
        log(why);
        say.to_string()
    })
}

/// Remove the socket at `path` only if it is still the one with this device and inode.
fn remove_if_same(path: &Path, file: (u64, u64)) {
    if lstat(path).is_ok_and(|s| s.ours && s.id == file) {
        let _ = unlink(path);
    }
}

// The slow part (lstat, unlink, bind, chmod, a thread spawn) runs without LIVE, so Stop on the main
// thread never waits for it. LIVE is held only to publish. A Stop that comes during the slow part has
// already bumped STOPS, so the new server is torn down instead of published.
fn start_one(dir: &Path, seen: u64) -> Result<(), Fail> {
    let stopped = || Fail(STOPPED, "a start asked for before the latest Stop was dropped".into());
    if stops() != seen {
        return Err(stopped());
    }
    if is_on() {
        return Ok(());
    }
    let path = dir.join(SOCKET);
    check_path(&path).map_err(|say| Fail(PATH_TOO_LONG, format!("{say} ({} bytes)", path.as_os_str().len())))?;
    let m = std::fs::symlink_metadata(dir).map_err(|e| fail("data folder", e))?;
    if !private_dir(&m) {
        return Err(fail("start", "the data folder is not private"));
    }
    clear_stale(&path)?;
    let l = UnixListener::bind(&path).map_err(|e| fail("bind", e))?;
    let stop = Arc::new(AtomicBool::new(false));
    let setup = owner_only(&path)
        .and_then(|()| lstat(&path))
        .and_then(|s| l.set_nonblocking(true).map(|()| s.id))
        .and_then(|file| {
            let (stop, run) = (stop.clone(), Running::new());
            std::thread::Builder::new()
                .name("agent-listen".into())
                .spawn(move || {
                    let _run = run;
                    listen(l, &stop);
                })
                .map(|_| file)
        });
    let file = match setup {
        Ok(file) => file,
        Err(e) => {
            if ours_socket(&path) == Some(true) {
                let _ = unlink(&path);
            }
            return Err(fail("start", e));
        }
    };
    let published = {
        let mut g = live();
        let ok = stops() == seen;
        if ok {
            *g = Some(Live { path: path.clone(), file, stop: stop.clone(), conns: vec![] });
        }
        ok
    };
    if !published {
        stop.store(true, Ordering::SeqCst);
        remove_if_same(&path, file);
        return Err(stopped());
    }
    Ok(())
}

/// Deny every waiting confirm, shut every connection, remove our socket, and let the threads end on
/// their own. STOPS goes up before the lock, so a start still binding sees it. Under the lock only quick calls run (shutdown,
/// lstat, unlink), and no start can publish in between. True if it was on.
pub fn stop() -> bool {
    // Under the session lock, so a session grant's Stop check (made under it) is final. Every hidden
    // page's store is retired in the same step, before anything else (hidden.rs).
    crate::grants::under_session(|| {
        STOPS.fetch_add(1, Ordering::SeqCst);
        crate::hidden::retire_all();
    });
    input_barrier();
    // Waiting confirms are a no at once (a wait never blocks on a socket, so shutdown cannot wake
    // it), "this session" grants end and Always grants being written are revoked, in one section.
    crate::confirm::deny_all();
    let mut g = live();
    let Some(l) = g.take() else { return false };
    l.stop.store(true, Ordering::SeqCst);
    for c in &l.conns {
        let _ = c.stream.shutdown(Shutdown::Both);
    }
    remove_if_same(&l.path, l.file);
    true
}

/// Counts a server thread while it runs (in THREADS or SIDE_THREADS). Made before the spawn, so
/// the count is never behind.
struct Running(&'static AtomicUsize);

impl Running {
    fn new() -> Running {
        Running::on(&THREADS)
    }

    fn on(count: &'static AtomicUsize) -> Running {
        count.fetch_add(1, Ordering::SeqCst);
        Running(count)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Frees a connection's slot when its thread ends, also by a panic.
struct Slot(u64, Kind);

impl Drop for Slot {
    fn drop(&mut self) {
        match self.1 {
            Kind::Outside => {
                if let Some(l) = live().as_mut() {
                    l.conns.retain(|c| c.id != self.0);
                }
                // A sign-in lent over this connection ends with it.
                crate::hidden::conn_closed(self.0);
            }
            Kind::Sidebar => {
                if let Some(s) = side().as_mut() {
                    s.conns.retain(|c| c.id != self.0);
                }
            }
        }
    }
}

fn has_room(kinds: impl Iterator<Item = Kind>, kind: Kind) -> bool {
    let cap = match kind {
        Kind::Outside => MAX_OUTSIDE,
        Kind::Sidebar => MAX_SIDEBAR,
    };
    kinds.filter(|k| *k == kind).count() < cap
}

/// The oldest (lowest id) connection with no call in flight, from (id, busy) pairs.
fn pick_idle(conns: impl Iterator<Item = (u64, bool)>) -> Option<u64> {
    conns.filter(|(_, busy)| !busy).map(|(id, _)| id).min()
}

// The listener is nonblocking and looks every POLL, so Stop never has to wake it.
fn listen(l: UnixListener, stop: &Arc<AtomicBool>) {
    while !stop.load(Ordering::SeqCst) {
        match l.accept() {
            Ok((s, _)) => admit(s, &stop),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => std::thread::sleep(POLL), // nothing waiting (or out of files for a moment)
        }
    }
}

fn admit(s: UnixStream, stop: &Arc<AtomicBool>) {
    // An accepted socket can inherit the listener's nonblocking flag on macOS.
    if s.set_nonblocking(false).is_err() {
        return;
    }
    if !peer_is_me(&s) {
        #[cfg(windows)]
        log(format!("refused a connection from another user ({})", crate::win::peer_why(&s)));
        #[cfg(not(windows))]
        log("refused a connection from another user".into());
        return;
    }
    let busy = Arc::new(AtomicBool::new(false));
    let id = NEXT.fetch_add(1, Ordering::SeqCst);
    let (admitted, pushed_out) = {
        let mut g = live();
        // Only into its own server (not one a later start published), and never after its Stop.
        let Some(l) = g.as_mut().filter(|l| Arc::ptr_eq(&l.stop, stop) && !stop.load(Ordering::SeqCst)) else { return };
        // Both outside slots taken: push out the oldest idle one (Claude Code idles between calls,
        // so a gone client would hold its slot forever). If every one is mid-call, refuse.
        let mut pushed_out = None;
        if !has_room(l.conns.iter().map(|c| c.kind), Kind::Outside) {
            if let Some(old) = pick_idle(l.conns.iter().filter(|c| c.kind == Kind::Outside).map(|c| (c.id, c.busy.load(Ordering::SeqCst)))) {
                if let Some(i) = l.conns.iter().position(|c| c.id == old) {
                    let _ = l.conns.remove(i).stream.shutdown(Shutdown::Both);
                    pushed_out = Some(old);
                }
            }
        }
        let room = has_room(l.conns.iter().map(|c| c.kind), Kind::Outside);
        let admitted = room && s.try_clone().map(|h| l.conns.push(Conn { id, kind: Kind::Outside, stream: h, busy: busy.clone() })).is_ok();
        (admitted, pushed_out)
    };
    if let Some(old) = pushed_out {
        log("a new connection pushed out the oldest idle one".into());
        // At once, not when its thread notices: the sign-ins lent over the old connection end.
        crate::hidden::client_left(old);
    }
    if !admitted {
        log(format!("refused a connection, {MAX_OUTSIDE} are busy"));
        let _ = s.set_write_timeout(Some(FULL_WRITE));
        let _ = (&s).write_all(format!("{}\n", error(&Value::Null, TOO_MANY, FULL)).as_bytes());
        return;
    }
    // Spawned after the lock is let go. A Stop in between has already shut `s` down.
    let (slot, run) = (Slot(id, Kind::Outside), Running::new());
    let spawned = std::thread::Builder::new().name("agent-conn".into()).spawn(move || {
        let (_slot, _run) = (slot, run);
        // Borrowed sign-ins are keyed to this connection (hidden.rs), and `watch` needs its socket.
        ME.with(|m| *m.borrow_mut() = s.try_clone().ok().map(|stream| Me { id, stream, watch: None }));
        serve(s, &busy, Session::new(Instant::now()));
        // Its GIF recordings and export count go with it (CiC round 5 fix round 1).
        crate::agent_tools::forget_owner(0, id);
    });
    if spawned.is_err() {
        log("could not start a connection thread".into());
    }
}

// ---- the sidebar job's own socket (step 7) ----

/// The live sidebar socket. One `claude` job at a time (claude.rs allows only one).
struct Side {
    job: u64,
    path: PathBuf,
    file: (u64, u64),
    stop: Arc<AtomicBool>,
    conns: Vec<Conn>,
    /// Its one connection came. No other is ever taken, even after that one goes.
    used: bool,
    /// The job's `claude` pid, which leads its process group (claude.rs, at spawn). Only a peer in
    /// that group (Claude Code's own nc) may connect.
    leader: Option<i32>,
    /// claude.rs checked Claude's init line (only Iron's tools and server). No call goes before.
    verified: bool,
}

static SIDE: Mutex<Option<Side>> = Mutex::new(None);
/// Rings when the job's leader is known (or its socket closes), for a connection that came first.
static LEADER: Condvar = Condvar::new();
/// How long a connection that came before the leader was known waits for it.
const LEADER_WAIT: Duration = Duration::from_secs(2);
/// The live sidebar job's number, 0 when there is none. A sidebar call whose job is not this one is
/// stopped. Set by `reserve_side` when the job is made, before its tab is shared.
static SIDE_JOB: AtomicU64 = AtomicU64::new(0);

/// The live sidebar job's number (0: none).
pub fn side_job() -> u64 {
    SIDE_JOB.load(Ordering::SeqCst)
}

/// A new agent job `job` (claude.rs, under its job lock): its marks are live from now until
/// `side_ended`. False for a bad number.
pub fn reserve_side(job: u64) -> bool {
    if job == 0 || job > LOW {
        return false;
    }
    SIDE_JOB.store(job, Ordering::SeqCst);
    true
}

/// The first, synchronous part of `side_ended`, for a caller that may hold the tab locks (a tab
/// close, claude.rs `tab_closing`): job `job`'s marks end now, so `stopped` is true for its calls
/// and `send_if_live` refuses their input. It takes no lock; `side_ended` (on the stop's thread)
/// does the rest, including the INPUT barrier.
pub fn revoke_side(job: u64) {
    let _ = SIDE_JOB.compare_exchange(job, 0, Ordering::SeqCst, Ordering::SeqCst);
}

/// Job `job`'s `claude` started as `pid`, the leader of its own process group (claude.rs, under its
/// job lock, right after the spawn and before Claude can start nc).
pub fn side_leader(job: u64, pid: u32) {
    if let Some(s) = side().as_mut().filter(|s| s.job == job) {
        s.leader = i32::try_from(pid).ok();
    }
    LEADER.notify_all();
}

/// Claude's init line for job `job` showed only Iron's tools and server: its calls may go.
pub fn side_verified(job: u64) {
    if let Some(s) = side().as_mut().filter(|s| s.job == job) {
        s.verified = true;
    }
}

/// What a sidebar tool call may do now.
#[derive(Debug, PartialEq)]
enum SideCall {
    Go,
    /// The job is not live (or has no socket).
    Gone,
    /// Claude's init line has not been checked yet.
    Unchecked,
}

/// May job `job` make a tool call now (its init line checked)? There is no call cap (CiC round 2,
/// like CiC); a call counts as the job being busy for its idle limit (claude.rs `touch`).
fn side_call(job: u64) -> SideCall {
    let go = match side().as_ref().filter(|s| s.job == job) {
        None => SideCall::Gone,
        Some(s) if !s.verified => SideCall::Unchecked,
        Some(_) => SideCall::Go,
    };
    // Outside the SIDE lock: claude.rs takes its own job lock.
    if go == SideCall::Go {
        crate::claude::touch(job);
    }
    go
}

const UNCHECKED: &str = "Iron has not checked Claude's tools yet.";

// Same rule as LIVE: only quick calls (shutdown, lstat, unlink) run while SIDE is held.
fn side() -> MutexGuard<'static, Option<Side>> {
    SIDE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Is a sidebar socket open? Read by the selftest.
#[cfg(any(test, feature = "selftest"))]
pub fn sidebar_open() -> bool {
    side().is_some()
}

/// Open job `job`'s socket, `<dir>/agent.sock`, 0600, in `dir`, the job's own private folder (0700,
/// ours). Whoever connects to it (our own user, one connection at a time) is that job. The global
/// switch does not gate it. Returns the socket's path.
pub fn open_sidebar(dir: &Path, job: u64) -> Result<PathBuf, String> {
    let path = dir.join(SOCKET);
    check_path(&path)?;
    let r = open_side(dir, &path, job);
    r.map_err(|Fail(say, why)| {
        log(why);
        close_sidebar(job);
        say.to_string()
    })
}

fn open_side(dir: &Path, path: &Path, job: u64) -> Result<PathBuf, Fail> {
    if job == 0 || job > LOW {
        return Err(fail("sidebar", "bad job number"));
    }
    let m = std::fs::symlink_metadata(dir).map_err(|e| fail("job folder", e))?;
    if !private_dir(&m) {
        return Err(fail("sidebar", "the job folder is not private"));
    }
    if side().is_some() {
        return Err(fail("sidebar", "a sidebar socket is already open"));
    }
    // The folder is new and private, so nothing may be in the socket's place.
    if lstat(path).is_ok() {
        return Err(fail("sidebar", "something is already in the socket's place"));
    }
    let l = UnixListener::bind(path).map_err(|e| fail("bind", e))?;
    let file = owner_only(path)
        .and_then(|()| lstat(path))
        .and_then(|s| l.set_nonblocking(true).map(|()| s.id));
    let file = match file {
        Ok(f) => f,
        Err(e) => {
            if ours_socket(path) == Some(true) {
                let _ = unlink(path);
            }
            return Err(fail("sidebar", e));
        }
    };
    let stop = Arc::new(AtomicBool::new(false));
    {
        let mut g = side();
        // Only for the live job: a job stopped since it was reserved gets no socket.
        if g.is_some() || side_job() != job {
            drop(g);
            remove_if_same(path, file);
            return Err(fail("sidebar", "a sidebar socket is already open, or the job ended"));
        }
        *g = Some(Side { job, path: path.to_path_buf(), file, stop: stop.clone(), conns: vec![], used: false, leader: None, verified: false });
    }
    let run = Running::on(&SIDE_THREADS);
    std::thread::Builder::new()
        .name("agent-side".into())
        .spawn(move || {
            let _run = run;
            listen_side(l, &stop);
        })
        .map_err(|e| fail("sidebar listener", e))?;
    Ok(path.to_path_buf())
}

/// The sidebar job `job` ended (or is ending): its calls are stopped from now on, and waiting
/// confirms wake to see it. Never blocks (claude.rs calls it under its job lock).
pub fn side_ended(job: u64) {
    // Under the session lock too: no grant of this job lands after its end. Its hidden pages' stores
    // are retired in the same step, first (hidden.rs).
    crate::grants::under_session(|| {
        let _ = SIDE_JOB.compare_exchange(job, 0, Ordering::SeqCst, Ordering::SeqCst);
        if job != 0 {
            crate::hidden::retire_owner(job);
        }
    });
    input_barrier();
    crate::confirm::wake();
    if job != 0 {
        crate::agent_tools::forget_owner(job, 0);
    }
}

/// Close job `job`'s socket: its calls stop, every connection is shut and the file goes (only if it
/// is still the one we bound). Never waits for a thread.
pub fn close_sidebar(job: u64) {
    side_ended(job);
    let mut g = side();
    let Some(s) = g.take_if(|s| s.job == job) else { return };
    s.stop.store(true, Ordering::SeqCst);
    LEADER.notify_all(); // a connection waiting for the leader gives up now
    for c in &s.conns {
        let _ = c.stream.shutdown(Shutdown::Both);
    }
    remove_if_same(&s.path, s.file);
}

fn listen_side(l: UnixListener, stop: &Arc<AtomicBool>) {
    while !stop.load(Ordering::SeqCst) {
        match l.accept() {
            Ok((s, _)) => admit_side(s, stop),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => std::thread::sleep(POLL),
        }
    }
}

fn admit_side(s: UnixStream, stop: &Arc<AtomicBool>) {
    if s.set_nonblocking(false).is_err() {
        return;
    }
    if !peer_is_me(&s) {
        log("refused a sidebar connection from another user".into());
        return;
    }
    let group = peer_group(&s);
    let busy = Arc::new(AtomicBool::new(false));
    let id = NEXT.fetch_add(1, Ordering::SeqCst);
    let job = {
        let mut g = side();
        // nc can connect before claude.rs has stored the leader (right after spawn): wait for it,
        // a little. The group check below still decides.
        let deadline = Instant::now() + LEADER_WAIT;
        while g.as_ref().is_some_and(|sd| Arc::ptr_eq(&sd.stop, stop) && sd.leader.is_none()) && !stop.load(Ordering::SeqCst) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            g = LEADER.wait_timeout(g, left).unwrap_or_else(|e| e.into_inner()).0;
        }
        let Some(sd) = g.as_mut().filter(|sd| Arc::ptr_eq(&sd.stop, stop) && !stop.load(Ordering::SeqCst)) else { return };
        // Only Claude Code's own nc (a process in the job's group), and only its first connection:
        // once one is taken the slot is closed for good. Another program's try does not use it up.
        if !in_group(group, sd.leader) {
            None
        } else {
            let room = !sd.used && has_room(sd.conns.iter().map(|c| c.kind), Kind::Sidebar);
            let took = room && s.try_clone().map(|h| sd.conns.push(Conn { id, kind: Kind::Sidebar, stream: h, busy: busy.clone() })).is_ok();
            sd.used |= took;
            took.then_some(sd.job)
        }
    };
    let Some(job) = job else {
        log("refused another sidebar connection".into());
        return;
    };
    let (slot, run) = (Slot(id, Kind::Sidebar), Running::on(&SIDE_THREADS));
    let spawned = std::thread::Builder::new().name("agent-side-conn".into()).spawn(move || {
        let (_slot, _run) = (slot, run);
        serve(s, &busy, Session::sidebar(Instant::now(), job));
    });
    if spawned.is_err() {
        log("could not start a sidebar connection thread".into());
    }
}

// ---- one connection ----

#[derive(Debug, PartialEq)]
enum Cut {
    /// A line over MAX_LINE.
    TooLong,
    /// A line whose newline came after its deadline.
    Late,
}

/// Bytes read but not yet a full line, and when the current partial line began.
/// Rule: `push` only after `take` gave Ok(None), so all of `buf` is one partial line and every byte
/// left over after a line came with the last push.
#[derive(Default)]
struct Lines {
    buf: Vec<u8>,
    /// Bytes of `buf` already searched for a newline.
    scanned: usize,
    since: Option<Instant>,
    last: Option<Instant>,
}

impl Lines {
    fn push(&mut self, data: &[u8], now: Instant) {
        debug_assert_eq!(self.scanned, self.buf.len(), "push before take found every line");
        if self.buf.is_empty() {
            self.since = Some(now);
        }
        self.last = Some(now);
        self.buf.extend_from_slice(data);
    }

    /// The next full line without its newline, None if there is none yet.
    fn take(&mut self) -> Result<Option<Vec<u8>>, Cut> {
        let Some(i) = self.buf[self.scanned..].iter().position(|&b| b == b'\n') else {
            self.scanned = self.buf.len();
            return if self.buf.len() > MAX_LINE { Err(Cut::TooLong) } else { Ok(None) };
        };
        let end = self.scanned + i;
        if end > MAX_LINE {
            return Err(Cut::TooLong);
        }
        // The newline came with the last push.
        if let (Some(d), Some(last)) = (self.deadline(), self.last) {
            if last > d {
                return Err(Cut::Late);
            }
        }
        let mut line: Vec<u8> = self.buf.drain(..=end).collect();
        line.pop();
        self.scanned = 0;
        // What is left came with the last push (the rule above).
        self.since = if self.buf.is_empty() { None } else { self.last };
        Ok(Some(line))
    }

    fn deadline(&self) -> Option<Instant> {
        self.since.map(|t| t + LINE_DEADLINE)
    }
}

/// Write one reply within WRITE_TIMEOUT in all (not per write call). False: drop the client.
fn write_reply(s: &mut UnixStream, out: &[u8]) -> bool {
    let deadline = Instant::now() + WRITE_TIMEOUT;
    let mut done = 0;
    while done < out.len() {
        let Some(left) = deadline.checked_duration_since(Instant::now()).filter(|t| !t.is_zero()) else { return false };
        if s.set_write_timeout(Some(left)).is_err() {
            return false;
        }
        match s.write(&out[done..]) {
            Ok(0) => return false,
            Ok(n) => done += n,
            Err(e) if matches!(e.kind(), ErrorKind::Interrupted | ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(_) => return false,
        }
    }
    true
}

/// Read, answer, read again, until the client goes, breaks a bound, or Stop shuts the socket.
fn serve(mut s: UnixStream, busy: &AtomicBool, mut session: Session) {
    session.peer = s.try_clone().ok();
    let mut lines = Lines::default();
    let mut chunk = vec![0u8; 16 * 1024];
    loop {
        let line = loop {
            match lines.take() {
                Ok(Some(l)) => break l,
                Ok(None) => {}
                Err(_) => return,
            }
            // Nothing half sent: wait as long as it takes. Half a line: only until its deadline.
            let timeout = match lines.deadline() {
                None => None,
                Some(d) => match d.checked_duration_since(Instant::now()).filter(|t| !t.is_zero()) {
                    Some(left) => Some(left),
                    None => return,
                },
            };
            if s.set_read_timeout(timeout).is_err() {
                return;
            }
            match s.read(&mut chunk) {
                Ok(0) => return,
                Ok(n) => lines.push(&chunk[..n], Instant::now()),
                Err(e) if matches!(e.kind(), ErrorKind::Interrupted | ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                Err(_) => return,
            }
        };
        busy.store(true, Ordering::SeqCst);
        let sent = match handle(&mut session, &line, Instant::now()) {
            Some(v) => write_reply(&mut s, format!("{}\n", deliverable(v, &std::mem::take(&mut session.gens))).as_bytes()),
            None => true,
        };
        busy.store(false, Ordering::SeqCst);
        // A call that waited long (a question to Ali) counts as busy at its end too.
        if session.job != 0 {
            crate::claude::touch(session.job);
        }
        if !sent || session.should_close() {
            return;
        }
    }
}

/// The last look before an answer goes to the socket: one with text from a hidden page whose store
/// was torn down since is replaced by "That tab was closed.". Not under the retire gate: nothing is
/// handed to WebKit here, and the write after this look cannot be under it (a slow client blocks it
/// up to WRITE_TIMEOUT). A retire after this look meets bytes already on their way (accepted limit).
fn deliverable(mut v: Value, gens: &[u64]) -> Value {
    if !gens.iter().all(|&g| crate::hidden::is_live(g)) {
        v["result"] = json!({"content": [{"type": "text", "text": crate::agent_tools::GONE}], "isError": true});
    }
    v
}

// ---- MCP over JSON-RPC 2.0 ----

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const NO_METHOD: i64 = -32601;
const BAD_PARAMS: i64 = -32602;
const TOO_MANY: i64 = -32000;

pub struct Session {
    /// Set by initialize. Tools are refused before it, and a second initialize is refused.
    ready: bool,
    bucket: Bucket,
    /// Broken or invalid lines in a row.
    bad: u32,
    /// When the last screenshot call began (one per second per connection).
    last_shot: Option<Instant>,
    /// The sidebar job this connection belongs to, or 0 for an outside client.
    job: u64,
    /// The hidden stores the answer being sent took its text from (`Reply.gens`).
    gens: Vec<u64>,
    /// A second handle to the client's socket, so a batch can see that it hung up (`serve` sets it).
    peer: Option<UnixStream>,
}

impl Session {
    pub fn new(now: Instant) -> Session {
        Session { ready: false, bucket: Bucket::new(now, RATE), bad: 0, last_shot: None, job: 0, gens: Vec::new(), peer: None }
    }

    fn sidebar(now: Instant, job: u64) -> Session {
        Session { job, ..Session::new(now) }
    }

    /// Too many broken lines in a row: the client is not speaking MCP.
    pub fn should_close(&self) -> bool {
        self.bad >= MAX_BAD
    }
}

fn reply(id: &Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn error(id: &Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

/// Absent or an object (`params` may be left out for these methods).
fn object_or_none(v: Option<&Value>) -> bool {
    v.is_none_or(Value::is_object)
}

fn initialize(s: &mut Session, params: Option<&Value>) -> Result<Value, &'static str> {
    let p = params.and_then(Value::as_object).ok_or("initialize needs params.")?;
    let asked = p.get("protocolVersion").and_then(Value::as_str).ok_or("Bad protocolVersion.")?;
    if !object_or_none(p.get("capabilities")) || !object_or_none(p.get("clientInfo")) {
        return Err("Bad capabilities or clientInfo.");
    }
    s.ready = true;
    // A version we know is kept; anything else gets our newest, and the client decides (MCP rule).
    let version = VERSIONS.iter().find(|v| **v == asked).unwrap_or(&VERSIONS[0]);
    Ok(json!({
        "protocolVersion": version,
        "capabilities": {"tools": {"listChanged": false}},
        "serverInfo": {"name": "iron", "version": env!("CARGO_PKG_VERSION")},
    }))
}

fn call_ok(params: Option<&Value>) -> bool {
    let Some(p) = params.and_then(Value::as_object) else { return false };
    let name = p.get("name").and_then(Value::as_str).filter(|n| (1..=64).contains(&n.len()));
    name.is_some() && object_or_none(p.get("arguments"))
}

/// Run one `tools/call` (its params are already checked) and shape the MCP result. The Stop count
/// is taken first: a Stop after this point is a no for the call. A picture is an MCP image next to
/// the text. A second `screenshot` within a second of the last one is refused (per connection).
fn tool_result(s: &mut Session, params: Option<&Value>, now: Instant) -> Value {
    let seen = mark(s.job);
    if let Some(why) = job_gate(s.job, seen) {
        return json!({"content": [text_item(why)], "isError": true});
    }
    let p = params.and_then(Value::as_object);
    let name = p.and_then(|p| p.get("name")).and_then(Value::as_str).unwrap_or("");
    let args = p.and_then(|p| p.get("arguments"));
    s.gens.clear();
    if name == "browser_batch" {
        return batch(s, args, seen);
    }
    let (content, error, gens) = one_call(s, name, args, seen, now, false);
    s.gens = gens;
    json!({"content": content, "isError": error})
}

/// A sidebar job: a stopped or ended job gets nothing, nor does one whose init line is not checked.
/// There is no call cap (CiC round 2).
fn job_gate(job: u64, seen: u64) -> Option<&'static str> {
    if job == 0 {
        return None;
    }
    if stopped(seen) {
        return Some(crate::confirm::STOPPED);
    }
    match side_call(job) {
        SideCall::Go => None,
        SideCall::Gone => Some(crate::confirm::STOPPED),
        SideCall::Unchecked => Some(UNCHECKED),
    }
}

fn text_item(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

/// One tool call: its MCP content (the text, then the picture if any), whether it is an error, and
/// the hidden stores its text came from. A second `screenshot` within a second of the last one is
/// refused, or in a batch (`wait`) waited out in short slices that hear Stop.
fn one_call(s: &mut Session, name: &str, args: Option<&Value>, seen: u64, now: Instant, wait: bool) -> (Vec<Value>, bool, Vec<u64>) {
    let mut now = now;
    if name == "screenshot" {
        if let Some(t) = s.last_shot.filter(|t| now.saturating_duration_since(*t) < SHOT_GAP) {
            if !wait {
                return (vec![text_item(crate::agent_tools::TOO_FAST)], true, Vec::new());
            }
            if !pause_until(t + SHOT_GAP, seen) {
                return (vec![text_item(crate::confirm::STOPPED)], true, Vec::new());
            }
            now = Instant::now();
        }
        s.last_shot = Some(now);
    }
    let r = crate::agent_tools::call(name, args, seen);
    let mut content = vec![text_item(&r.text)];
    if let Some(img) = r.image {
        content.push(json!({"type": "image", "data": img, "mimeType": "image/jpeg"}));
    }
    (content, r.error, r.gens)
}

/// Sleep until `t` in 50 ms slices. False if `seen` was stopped meanwhile.
fn pause_until(t: Instant, seen: u64) -> bool {
    loop {
        if stopped(seen) {
            return false;
        }
        let left = t.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return true;
        }
        std::thread::sleep(left.min(Duration::from_millis(50)));
    }
}

/// `browser_batch`: the most actions in one call.
pub const MAX_BATCH: usize = 50;
/// A batch's reply budget: pictures, and bytes of text (Iron's own lines included).
pub const BATCH_IMAGES: usize = 2;
pub const BATCH_TEXT: usize = 100_000;
pub const BLIND: &str = "In a batch, coordinates must come from a screenshot taken before the batch. A screenshot of this tab or a navigate earlier in this batch means Claude has not seen the page these coordinates point at. End the batch there, look at the screenshot, then send the next actions.";
const BAD_BATCH: &str = "Bad arguments for this tool. browser_batch takes {actions: [{name, input}, ...]}: 1 to 50 actions, each a tool name other than browser_batch and that tool's own input. Nothing ran.";

/// `browser_batch` takes `{actions: [{name, input}]}`: 1 to `MAX_BATCH` items, each exactly a known
/// tool's name (never browser_batch: no nesting) and an object. The whole list is checked before
/// anything runs.
pub fn parse_batch(args: Option<&Value>) -> Result<Vec<(&str, &Value)>, &'static str> {
    let m = args.and_then(Value::as_object).filter(|m| m.len() == 1).ok_or(BAD_BATCH)?;
    let items = m.get("actions").and_then(Value::as_array).filter(|a| (1..=MAX_BATCH).contains(&a.len())).ok_or(BAD_BATCH)?;
    let known = crate::agent_tools::list();
    let known: Vec<&str> = known.as_array().map(|l| l.iter().filter_map(|t| t["name"].as_str()).collect()).unwrap_or_default();
    items
        .iter()
        .map(|it| {
            let o = it.as_object().filter(|o| o.len() == 2).ok_or(BAD_BATCH)?;
            let name = o.get("name").and_then(Value::as_str).filter(|n| *n != "browser_batch" && known.contains(n)).ok_or(BAD_BATCH)?;
            let input = o.get("input").filter(|i| i.is_object()).ok_or(BAD_BATCH)?;
            Ok((name, input))
        })
        .collect()
}

/// Selftest negative control `IRON_BATCH_CONTROL=<what>`. Always false in a normal build.
fn batch_control(what: &str) -> bool {
    cfg!(feature = "selftest") && std::env::var("IRON_BATCH_CONTROL").is_ok_and(|v| v == what)
}

/// A computer action aimed by pixels in the latest screenshot (coordinate, start_coordinate, region).
fn aims_by_pixels(name: &str, input: &Value) -> bool {
    name == "computer" && ["coordinate", "start_coordinate", "region"].iter().any(|k| input.get(k).is_some())
}

/// Run a checked batch in order with the call's one stop mark: every action takes the same path as a
/// call of its own (its tool's checks and questions, the screenshot gap, one rate token each), and
/// the first error, a Stop or the client hanging up ends the batch. Each action's result follows a
/// line Iron writes with a number the page cannot guess, so page text cannot pass for the next
/// action's result.
/// Fix round 1: coordinates are refused once the batch took a screenshot of that tab or navigated
/// (Claude wrote them before it saw that picture); each action's hidden stores are checked as it
/// ends, so a torn-down store blanks only that action; the reply holds at most 2 pictures and about
/// 100 KB of text, later results are cut (the action still ran).
fn batch(s: &mut Session, args: Option<&Value>, seen: u64) -> Value {
    let list = match parse_batch(args) {
        Ok(l) => l,
        Err(e) => return json!({"content": [text_item(e)], "isError": true}),
    };
    let tag = crate::sync::new_id().chars().take(8).collect::<String>();
    let n = list.len();
    let shot0 = crate::agent_tools::shot_mark();
    let (mut navigated, mut images, mut text) = (false, 0usize, 0usize);
    let mut content = vec![];
    let mut failed = false;
    for (i, (name, input)) in list.into_iter().enumerate() {
        if i > 0 {
            // The client went away: nobody will read the rest.
            if s.peer.as_ref().is_some_and(hung_up) {
                failed = true;
                break;
            }
            // Each action after the first takes its own rate token (the line took the first one).
            while !s.bucket.take(Instant::now()) {
                if !pause_until(Instant::now() + Duration::from_millis(50), seen) {
                    break;
                }
            }
        }
        let tab = input.get("tabId").and_then(Value::as_u64).and_then(|t| u32::try_from(t).ok());
        let blind = aims_by_pixels(name, input) && (navigated || tab.is_some_and(|t| crate::agent_tools::shot_after(t, shot0))) && !batch_control("blind");
        let gate = job_gate(s.job, seen).or_else(|| stopped(seen).then_some(crate::confirm::STOPPED)).or_else(|| blind.then_some(BLIND));
        let (mut shots_from, mut frames_from) = (u64::MAX, u64::MAX);
        let (mut items, mut error) = match gate {
            Some(why) => (vec![text_item(why)], true),
            None => {
                (shots_from, frames_from) = (crate::agent_tools::shot_mark(), crate::agent_tools::frame_mark());
                let (items, error, gens) = one_call(s, name, Some(input), seen, Instant::now(), true);
                // Text from a hidden page torn down since: only this action's result goes.
                if gens.iter().all(|&g| crate::hidden::is_live(g)) {
                    for g in gens {
                        if !s.gens.contains(&g) {
                            s.gens.push(g);
                        }
                    }
                    (items, error)
                } else {
                    (vec![text_item(crate::agent_tools::GONE)], true)
                }
            }
        };
        if matches!(name, "navigate" | "open_url") {
            navigated = true;
        }
        let pics = items.iter().filter(|v| v["type"] == "image").count();
        let chars: usize = items.iter().filter_map(|v| v["text"].as_str()).map(str::len).sum::<usize>() + 120;
        if (images + pics > BATCH_IMAGES || text + chars > BATCH_TEXT) && !batch_control("nobudget") {
            // Fix round 2: Claude never sees a cut picture, so no screenshot this action took counts
            // for coordinates (any tab: no argument parsing to get wrong) or stays a GIF frame.
            if pics > 0 && !batch_control("cutkeeps") {
                crate::agent_tools::forget_shots_since(shots_from);
                crate::agent_tools::forget_frames_since(seen, frames_from);
            }
            items = vec![text_item(&format!("Iron batch {tag}: the result of action {} was cut (a batch gives at most {BATCH_IMAGES} pictures and about 100 KB of text). Call the tool on its own to see it.", i + 1))];
        } else {
            (images, text) = (images + pics, text + chars);
        }
        error = error || gate.is_some();
        content.push(text_item(&format!("Iron batch {tag}, action {} of {n} ({name}): {}", i + 1, if error { "error" } else { "done" })));
        content.append(&mut items);
        if error {
            content.push(text_item(&format!("Iron batch {tag}: stopped at action {} of {n}; the {} after it did not run.", i + 1, n - i - 1)));
            failed = true;
            break;
        }
    }
    crate::agent_tools::note("browser_batch", "", &format!("{n} action(s){}", if failed { ", stopped" } else { "" }));
    json!({"content": content, "isError": failed})
}

/// One line in, at most one message out. Notifications (no id) never get an answer. Every line
/// that is not blank takes a token. Over the limit, a request with an id gets "Too many calls";
/// anything else is dropped without an answer.
pub fn handle(s: &mut Session, line: &[u8], now: Instant) -> Option<Value> {
    if line.iter().all(u8::is_ascii_whitespace) {
        return None;
    }
    let token = s.bucket.take(now);
    let invalid = |s: &mut Session, code: i64, why: &str| {
        s.bad += 1;
        token.then(|| error(&Value::Null, code, why))
    };
    // serde_json refuses bad UTF-8 too.
    let Ok(v) = serde_json::from_slice::<Value>(line) else { return invalid(s, PARSE_ERROR, "Not valid JSON.") };
    let Value::Object(m) = v else {
        let why = if v.is_array() { "Batches are not supported." } else { "A request must be a JSON object." };
        return invalid(s, INVALID_REQUEST, why);
    };
    let id = match m.get("id") {
        None => None,
        Some(Value::Number(n)) if n.is_i64() || n.is_u64() => Some(Value::Number(n.clone())),
        Some(Value::String(t)) if t.len() <= MAX_ID => Some(Value::String(t.clone())),
        Some(_) => return invalid(s, INVALID_REQUEST, "Bad request id."),
    };
    let method = m.get("method").and_then(Value::as_str).filter(|_| m.get("jsonrpc").and_then(Value::as_str) == Some("2.0"));
    let Some(method) = method else {
        s.bad += 1;
        return id.filter(|_| token).map(|id| error(&id, INVALID_REQUEST, "Not a JSON-RPC 2.0 request."));
    };
    s.bad = 0;
    let Some(id) = id.as_ref() else { return None };
    if !token {
        return Some(error(id, TOO_MANY, "Too many calls. Slow down."));
    }
    let params = m.get("params");
    let bad = || error(id, BAD_PARAMS, "Bad params.");
    Some(match method {
        "initialize" if s.ready => error(id, INVALID_REQUEST, "Already initialized."),
        "initialize" => match initialize(s, params) {
            Ok(r) => reply(id, r),
            Err(why) => error(id, BAD_PARAMS, why),
        },
        "ping" if object_or_none(params) => reply(id, json!({})),
        "tools/list" | "tools/call" if !s.ready => error(id, INVALID_REQUEST, "Call initialize first."),
        "tools/list" if object_or_none(params) && params.and_then(|p| p.get("cursor")).is_none_or(Value::is_string) => reply(id, json!({"tools": crate::agent_tools::list()})),
        "tools/call" if call_ok(params) => reply(id, tool_result(s, params, now)),
        "ping" | "tools/list" | "tools/call" => bad(),
        _ => error(id, NO_METHOD, "Unknown method."),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(s: &mut Session, line: &str) -> Option<Value> {
        handle(s, line.as_bytes(), Instant::now())
    }

    fn code(v: &Option<Value>) -> Option<i64> {
        v.as_ref().and_then(|v| v["error"]["code"].as_i64())
    }

    const INIT: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#;

    #[test]
    fn protocol_table() {
        let mut s = Session::new(Instant::now());
        // Tools before initialize are refused.
        assert_eq!(code(&run(&mut s, r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#)), Some(INVALID_REQUEST));
        let r = run(&mut s, INIT).unwrap();
        assert_eq!(r["id"], 1);
        assert_eq!(r["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(r["result"]["serverInfo"]["name"], "iron");
        assert!(r["result"]["capabilities"]["tools"].is_object());
        let table: &[(&[u8], Option<i64>)] = &[
            (br#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#, None),
            (br#"{"jsonrpc":"2.0","method":"notifications/whatever"}"#, None),
            (b"   ", None),
            (br#"{"jsonrpc":"2.0","id":"a","method":"nope"}"#, Some(NO_METHOD)),
            (INIT.as_bytes(), Some(INVALID_REQUEST)), // a second initialize
            (br#"{"jsonrpc":"2.0","id":4,"method":"ping","params":[1]}"#, Some(BAD_PARAMS)),
            (br#"{"jsonrpc":"2.0","id":4,"method":"tools/list","params":{"cursor":5}}"#, Some(BAD_PARAMS)),
            (br#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"x","arguments":"y"}}"#, Some(BAD_PARAMS)),
            (br#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"arguments":{}}}"#, Some(BAD_PARAMS)),
            (br#"[{"jsonrpc":"2.0","id":6,"method":"ping"}]"#, Some(INVALID_REQUEST)),
            (br#"[]"#, Some(INVALID_REQUEST)),
            (b"7", Some(INVALID_REQUEST)),
            (br#"{"jsonrpc":"1.0","id":7,"method":"ping"}"#, Some(INVALID_REQUEST)),
            (br#"{"id":7,"method":"ping"}"#, Some(INVALID_REQUEST)),
            (br#"{"jsonrpc":"2.0","id":7}"#, Some(INVALID_REQUEST)),
            (br#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#, Some(INVALID_REQUEST)),
            (br#"{"jsonrpc":"2.0","id":1.5,"method":"ping"}"#, Some(INVALID_REQUEST)),
            (br#"{"jsonrpc":"2.0","id":{},"method":"ping"}"#, Some(INVALID_REQUEST)),
            (b"{not json", Some(PARSE_ERROR)),
            (b"{\"jsonrpc\":\"2.0\",\"id\":\"\xff\xfe\",\"method\":\"ping\"}", Some(PARSE_ERROR)),
            (b"\xc3\x28", Some(PARSE_ERROR)),
        ];
        for (line, want) in table {
            let mut s = Session::new(Instant::now());
            run(&mut s, INIT);
            let got = handle(&mut s, line, Instant::now());
            assert_eq!(code(&got), *want, "{}", String::from_utf8_lossy(line));
            if want.is_none() {
                assert!(got.is_none(), "{}", String::from_utf8_lossy(line));
            }
        }
        // initialize on a fresh session: bad params, and the version rule.
        for (line, want) in [
            (r#"{"jsonrpc":"2.0","id":3,"method":"initialize"}"#, Some(BAD_PARAMS)),
            (r#"{"jsonrpc":"2.0","id":3,"method":"initialize","params":{"protocolVersion":5}}"#, Some(BAD_PARAMS)),
            (r#"{"jsonrpc":"2.0","id":3,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":[]}}"#, Some(BAD_PARAMS)),
        ] {
            assert_eq!(code(&run(&mut Session::new(Instant::now()), line)), want, "{line}");
        }
        let version = |asked: &str| {
            let line = format!(r#"{{"jsonrpc":"2.0","id":3,"method":"initialize","params":{{"protocolVersion":"{asked}"}}}}"#);
            run(&mut Session::new(Instant::now()), &line).unwrap()["result"]["protocolVersion"].clone()
        };
        assert_eq!(version("2024-11-05"), "2024-11-05", "a known version is kept");
        assert_eq!(version("2025-11-25"), "2025-11-25");
        assert_eq!(version("2099-01-01"), VERSIONS[0], "an unknown one gets our newest");
        assert_eq!(version("latest"), VERSIONS[0]);
        // A long id is refused, not echoed.
        let long = format!(r#"{{"jsonrpc":"2.0","id":"{}","method":"ping"}}"#, "i".repeat(MAX_ID + 1));
        let r = run(&mut s, &long).unwrap();
        assert!(r["id"].is_null() && code(&Some(r.clone())) == Some(INVALID_REQUEST));
        // The good calls.
        assert_eq!(run(&mut s, r#"{"jsonrpc":"2.0","id":"p","method":"ping"}"#).unwrap()["result"], json!({}));
        let tools = run(&mut s, r#"{"jsonrpc":"2.0","id":8,"method":"tools/list","params":{}}"#).unwrap()["result"]["tools"].clone();
        assert_eq!(tools.as_array().map(|t| t.len()), Some(20));
        assert_eq!(tools[0]["name"], "list_tabs");
        assert_eq!(tools[1]["name"], "open_url");
        assert_eq!(tools[4]["name"], "screenshot");
        assert_eq!((tools[5]["name"].as_str(), tools[6]["name"].as_str()), (Some("click"), Some("type")));
        let r = run(&mut s, r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"click","arguments":{"tab":1}}}"#).unwrap();
        assert_eq!(r["result"]["isError"], true);
        assert_eq!(r["result"]["content"][0]["text"], "Bad arguments for this tool.");
        // A tool with bad arguments is an error result with Iron's own sentence, and the page text
        // of a good one is untrusted (checked in agent_tools).
        let r = run(&mut s, r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"open_url","arguments":{"url":"file:///etc/passwd"}}}"#).unwrap();
        assert_eq!(r["result"]["isError"], true);
        assert_eq!(r["result"]["content"][0]["text"], "Iron only opens http and https addresses.");
        let r = run(&mut s, r#"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"list_tabs","arguments":{"all":true}}}"#).unwrap();
        assert_eq!((r["result"]["isError"].clone(), r["result"]["content"][0]["text"].clone()), (json!(true), json!("Bad arguments for this tool.")));
    }

    #[test]
    fn batch_list_is_checked_before_anything_runs() {
        let a = |v: Value| parse_batch(Some(&v)).map(|l| l.len());
        let item = json!({"name": "list_tabs", "input": {}});
        assert_eq!(a(json!({"actions": [item.clone(), item.clone()]})), Ok(2));
        assert_eq!(a(json!({"actions": vec![item.clone(); MAX_BATCH]})), Ok(MAX_BATCH));
        for bad in [
            json!({"actions": vec![item.clone(); MAX_BATCH + 1]}),
            json!({"actions": []}),
            json!({"actions": [item.clone(), {"name": "browser_batch", "input": {"actions": [item.clone()]}}]}),
            json!({"actions": [{"name": "no_such_tool", "input": {}}]}),
            json!({"actions": [{"name": "list_tabs"}]}),
            json!({"actions": [{"name": "list_tabs", "input": []}]}),
            json!({"actions": [{"name": "list_tabs", "input": {}, "extra": 1}]}),
            json!({"actions": [item.clone()], "more": true}),
            json!([item.clone()]),
        ] {
            assert_eq!(a(bad.clone()), Err(BAD_BATCH), "{bad}");
        }
        assert_eq!(parse_batch(None), Err(BAD_BATCH));
        // Which actions aim by screenshot pixels (refused after an in-batch screenshot or navigate).
        assert!(aims_by_pixels("computer", &json!({"action": "left_click", "coordinate": [1, 2], "tabId": 1})));
        assert!(aims_by_pixels("computer", &json!({"action": "left_click_drag", "start_coordinate": [1, 2], "coordinate": [3, 4], "tabId": 1})));
        assert!(aims_by_pixels("computer", &json!({"action": "zoom", "region": [0, 0, 5, 5], "tabId": 1})));
        assert!(!aims_by_pixels("computer", &json!({"action": "left_click", "ref": "ref_123456789", "tabId": 1})));
        assert!(!aims_by_pixels("click", &json!({"tab": 1, "id": "ref_123456789"})));
        // A bad list runs nothing: one error item, no action lines.
        let mut s = Session::new(Instant::now());
        let r = tool_result(&mut s, Some(&json!({"name": "browser_batch", "arguments": {"actions": [item.clone(), {"name": "browser_batch", "input": {}}]}})), Instant::now());
        assert_eq!((r["isError"].clone(), r["content"].as_array().map(Vec::len)), (json!(true), Some(1)));
    }

    #[test]
    fn batch_stops_at_the_first_error_with_iron_lines_around_each_result() {
        // No app here, so the first action fails ("Iron is not ready.") and the second never runs.
        let mut s = Session::new(Instant::now());
        let item = json!({"name": "list_tabs", "input": {}});
        let r = tool_result(&mut s, Some(&json!({"name": "browser_batch", "arguments": {"actions": [item.clone(), item.clone(), item]}})), Instant::now());
        let c = r["content"].as_array().unwrap();
        assert_eq!(r["isError"], true);
        assert_eq!(c.len(), 3, "{c:?}");
        let (head, tail) = (c[0]["text"].as_str().unwrap(), c[2]["text"].as_str().unwrap());
        assert!(head.starts_with("Iron batch ") && head.ends_with("action 1 of 3 (list_tabs): error"), "{head}");
        assert_eq!(c[1]["text"], "Iron is not ready.");
        assert!(tail.ends_with("stopped at action 1 of 3; the 2 after it did not run."), "{tail}");
        // The tag is the same in both lines and differs per batch.
        let tag = |t: &str| t.split_whitespace().nth(2).unwrap().trim_end_matches([',', ':']).to_string();
        assert_eq!(tag(head), tag(tail));
        let r2 = tool_result(&mut s, Some(&json!({"name": "browser_batch", "arguments": {"actions": [{"name": "list_tabs", "input": {}}]}})), Instant::now());
        assert_ne!(tag(r2["content"][0]["text"].as_str().unwrap()), tag(head));
        // A sidebar job that is not live (ended, or never started) gets the stop answer and nothing runs.
        let mut side = Session::sidebar(Instant::now(), 0x7123_0001);
        let r3 = tool_result(&mut side, Some(&json!({"name": "browser_batch", "arguments": {"actions": [{"name": "list_tabs", "input": {}}]}})), Instant::now());
        assert_eq!((r3["isError"].clone(), r3["content"].as_array().map(Vec::len), r3["content"][0]["text"].clone()), (json!(true), Some(1), json!(crate::confirm::STOPPED)));
    }

    #[test]
    fn one_screenshot_per_second_per_connection() {
        let t0 = Instant::now();
        let mut s = Session::new(t0);
        let shot = |s: &mut Session, at: Instant| tool_result(s, Some(&json!({"name": "screenshot", "arguments": {"tab": 1}})), at)["content"][0]["text"].clone();
        assert_ne!(shot(&mut s, t0), json!(crate::agent_tools::TOO_FAST), "the first one is tried (no app here, so it fails for another reason)");
        assert_eq!(shot(&mut s, t0 + Duration::from_millis(900)), json!(crate::agent_tools::TOO_FAST));
        assert_ne!(shot(&mut s, t0 + Duration::from_millis(1000)), json!(crate::agent_tools::TOO_FAST));
        // Another connection has its own clock, and other tools are not limited.
        let mut other = Session::new(t0);
        assert_ne!(shot(&mut other, t0 + Duration::from_millis(900)), json!(crate::agent_tools::TOO_FAST));
        let list = |s: &mut Session| tool_result(s, Some(&json!({"name": "list_tabs", "arguments": {}})), t0)["content"][0]["text"].clone();
        assert_eq!(list(&mut s), list(&mut s));
    }

    #[test]
    fn rate_is_ten_per_second() {
        let t0 = Instant::now();
        let mut s = Session::new(t0);
        let ping = br#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
        let ok = (0..50).filter(|_| code(&handle(&mut s, ping, t0)).is_none()).count();
        assert_eq!(ok, 10);
        assert_eq!(code(&handle(&mut s, ping, t0)), Some(TOO_MANY));
        assert_eq!(code(&handle(&mut s, ping, t0 + Duration::from_millis(110))), None);
        // Broken lines and notifications take tokens too; over the limit they get no answer.
        let t1 = t0 + Duration::from_secs(10);
        let note = br#"{"jsonrpc":"2.0","method":"notifications/x"}"#;
        assert_eq!((0..50).filter(|_| handle(&mut s, note, t1).is_none()).count(), 50);
        assert!(handle(&mut s, b"{bad", t1).is_none(), "no tokens left, no answer");
        assert_eq!(code(&handle(&mut s, ping, t1)), Some(TOO_MANY));
    }

    #[test]
    fn broken_lines_in_a_row_close() {
        let t0 = Instant::now();
        let mut s = Session::new(t0);
        for i in 0..MAX_BAD {
            assert!(!s.should_close());
            handle(&mut s, b"[]", t0 + Duration::from_secs(u64::from(i)));
        }
        assert!(s.should_close());
        // A good line in between resets the count.
        let mut s = Session::new(t0);
        for i in 0..100u64 {
            let line: &[u8] = if i % 10 == 9 { br#"{"jsonrpc":"2.0","id":1,"method":"ping"}"# } else { b"x" };
            handle(&mut s, line, t0 + Duration::from_secs(i));
            assert!(!s.should_close(), "line {i}");
        }
    }

    #[test]
    fn lines_split_and_cap() {
        let t0 = Instant::now();
        let mut l = Lines::default();
        assert_eq!(l.deadline(), None);
        l.push(b"ab\ncd\nef", t0);
        assert_eq!(l.take(), Ok(Some(b"ab".to_vec())));
        assert_eq!(l.take(), Ok(Some(b"cd".to_vec())));
        assert_eq!(l.take(), Ok(None));
        assert_eq!(l.deadline(), Some(t0 + LINE_DEADLINE), "a partial line has a deadline");
        l.push(b"\n", t0 + Duration::from_secs(1));
        assert_eq!(l.take(), Ok(Some(b"ef".to_vec())));
        assert_eq!(l.deadline(), None, "no partial line, no deadline");
        // A newline that comes after the deadline does not make the line count.
        l.push(b"gh", t0);
        assert_eq!(l.take(), Ok(None));
        l.push(b"\n", t0 + LINE_DEADLINE + Duration::from_millis(1));
        assert_eq!(l.take(), Err(Cut::Late));
        // Exactly MAX_LINE fits; one more byte closes.
        let mut l = Lines::default();
        l.push(&vec![b' '; MAX_LINE], t0);
        assert_eq!(l.take(), Ok(None));
        l.push(b"\n", t0);
        assert_eq!(l.take().map(|o| o.map(|v| v.len())), Ok(Some(MAX_LINE)));
        let mut l = Lines::default();
        for _ in 0..=MAX_LINE / 4096 {
            l.push(&[b'x'; 4096], t0);
            if l.take() == Err(Cut::TooLong) {
                return;
            }
        }
        panic!("a line over 1 MB was not refused");
    }

    #[test]
    fn slots() {
        use Kind::*;
        assert!(has_room([].into_iter(), Outside));
        assert!(has_room([Outside].into_iter(), Outside));
        assert!(!has_room([Outside, Outside].into_iter(), Outside), "a 3rd outside connection is refused");
        assert!(has_room([Outside, Outside].into_iter(), Sidebar), "the sidebar slot stays free");
        assert!(!has_room([Outside, Sidebar].into_iter(), Sidebar));
        assert_eq!(pick_idle([(3, false), (2, false), (5, false)].into_iter()), Some(2), "the oldest idle one");
        assert_eq!(pick_idle([(2, true), (3, false)].into_iter()), Some(3), "never one mid-call");
        assert_eq!(pick_idle([(2, true), (3, true)].into_iter()), None, "all busy: refuse the new one");
    }

    #[test]
    fn path_cap() {
        let at = |n: usize| PathBuf::from(format!("/{}", "p".repeat(n - 1)));
        assert!(check_path(&at(103)).is_ok());
        assert_eq!(check_path(&at(104)), Err(PATH_TOO_LONG.to_string()));
    }

    // The real server in a private temp folder: Stop wakes an idle client and a client the server is
    // stuck writing to, removes the file, and every thread ends, without waiting on any of them.
    #[test]
    fn stop_closes_everything_at_once() {
        use std::os::unix::fs::DirBuilderExt;
        // Stop clears the session grants that grants.rs's tests count (a 1 in 4 flake before this).
        let _g = crate::grants::tests::SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("iron-agent-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        start(&dir).unwrap();
        let path = dir.join(SOCKET);
        assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        let connect = || {
            let s = UnixStream::connect(&path).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut r = std::io::BufReader::new(s.try_clone().unwrap());
            (&s).write_all(format!("{INIT}\n").as_bytes()).unwrap();
            assert_eq!(read_reply(&mut r)["id"], 1);
            (s, r)
        };
        let (idle, mut idle_r) = connect();
        let (stuck, _stuck_r) = connect();
        let w = stuck.try_clone().unwrap();
        std::thread::spawn(move || {
            let lines: String = (0..5000).map(|i| format!("{{\"jsonrpc\":\"2.0\",\"id\":{i},\"method\":\"ping\"}}\n")).collect();
            let _ = (&w).write_all(lines.as_bytes());
        });
        std::thread::sleep(Duration::from_millis(500));
        let t0 = Instant::now();
        assert!(stop());
        let mut b = [0u8; 16];
        let n = idle_r.read(&mut b);
        assert!(matches!(n, Ok(0)), "idle client: {n:?} after {:?}", t0.elapsed());
        while THREADS.load(Ordering::SeqCst) > 0 && t0.elapsed() < Duration::from_secs(1) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(THREADS.load(Ordering::SeqCst), 0, "threads left after 1 s");
        assert!(std::fs::symlink_metadata(&path).is_err(), "socket file left");
        assert!(!is_on());
        // A start asked for before that Stop is dropped.
        let seen = stops() - 1;
        assert_eq!(start_if(&dir, seen), Err(STOPPED.to_string()));
        assert!(!is_on() && std::fs::symlink_metadata(&path).is_err());
        // Stop removes only the socket it bound: a file put in its place stays.
        start(&dir).unwrap();
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, b"not ours").unwrap();
        assert!(stop());
        assert!(std::fs::symlink_metadata(&path).is_ok(), "Stop removed a file it did not bind");
        drop(idle);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stop_marks() {
        // An outside call's mark is the Stop count itself.
        assert_eq!(mark_of(7, 0), 7);
        assert_eq!(current(7, 7, 0), 7, "no Stop: still live");
        assert_ne!(current(7, 8, 0), 7, "a Stop since");
        assert_ne!(current(7, 8, 3), 7, "a sidebar job changes nothing for an outside call");
        // A sidebar call: its job must still be the live one, and no Stop may have come.
        let s = mark_of(7, 3);
        assert_eq!(s >> 32, 3);
        assert_eq!(current(s, 7, 3), s);
        assert_ne!(current(s, 8, 3), s, "a Stop stops sidebar calls too");
        assert_ne!(current(s, 7, 0), s, "its job ended");
        assert_ne!(current(s, 7, 4), s, "another job is live now");
        // Never equal once stopped, whatever the numbers.
        let top = mark_of(LOW, LOW);
        assert_ne!(current(top, LOW, 0), top);
        // The old selftest idiom `stops() - 1` reads as stopped.
        assert_ne!(current(6, 7, 0), 6);
        assert_ne!(current(u64::MAX, 0, 0), u64::MAX);
    }

    // The sidebar job's socket in a private temp folder: 0600, one connection, MCP works, the cap
    // refuses call 61, and close removes the file, ends the threads and stops the job's calls.
    #[test]
    fn sidebar_socket() {
        use std::os::unix::fs::DirBuilderExt;
        let job = 9_000_000 + u64::from(std::process::id() % 1000);
        let dir = std::env::temp_dir().join(format!("iron-side-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::DirBuilder::new().mode(0o755).create(&dir).unwrap();
        assert!(reserve_side(job));
        assert!(open_sidebar(&dir, job).is_err(), "a folder others can read is refused");
        assert!(!sidebar_open());
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(open_sidebar(&dir, job + 1).is_err(), "only the reserved job gets a socket");
        assert!(reserve_side(job));
        let path = open_sidebar(&dir, job).unwrap();
        // With no leader known for 2 s, a connection is refused, and that try does not use up the slot.
        let t0 = Instant::now();
        let early = UnixStream::connect(&path).unwrap();
        early.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
        assert!(matches!((&early).read(&mut [0u8; 8]), Ok(0)), "a peer was kept with no leader known");
        assert!(t0.elapsed() >= LEADER_WAIT - Duration::from_millis(100), "it did not wait for the leader");
        extern "C" {
            fn getpgrp() -> i32;
        }
        // Race 4: nc connects first, the leader comes 300 ms later; it waits and gets in.
        // SAFETY: getpgrp takes nothing and cannot fail. This test process plays Claude's group.
        let me = unsafe { getpgrp() } as u32;
        let s = UnixStream::connect(&path).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        side_leader(job, me);
        assert_eq!(path, dir.join(SOCKET));
        assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        assert!(open_sidebar(&dir, job + 1).is_err(), "one sidebar socket at a time");
        let seen = mark(job);
        assert!(!stopped(seen));
        s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut r = std::io::BufReader::new(s.try_clone().unwrap());
        (&s).write_all(format!("{INIT}\n{{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}}\n").as_bytes()).unwrap();
        assert_eq!(read_reply(&mut r)["id"], 1);
        assert_eq!(read_reply(&mut r)["result"]["tools"].as_array().map(Vec::len), Some(20));
        // A second connection while the first is open is closed at once.
        let two = UnixStream::connect(&path).unwrap();
        two.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        assert!(matches!((&two).read(&mut [0u8; 8]), Ok(0)), "a second sidebar connection was kept");
        // After the first connection goes, no new one is taken.
        drop(two);
        // No call before Claude's init line is checked.
        let mut sess = Session::sidebar(Instant::now(), job);
        let call = json!({"name": "list_tabs", "arguments": {}});
        assert_eq!(tool_result(&mut sess, Some(&call), Instant::now())["content"][0]["text"], UNCHECKED);
        side_verified(job);
        // No call cap (CiC round 2): call 61 and on still go to the tools (here: no app, "not ready").
        for i in 0..100 {
            let v = tool_result(&mut sess, Some(&call), Instant::now());
            assert_eq!(v["content"][0]["text"], "Iron is not ready.", "call {i}");
        }
        // Another job's leftover session gets no tools.
        let mut old = Session::sidebar(Instant::now(), job + 7);
        assert_eq!(tool_result(&mut old, Some(&call), Instant::now())["content"][0]["text"], crate::confirm::STOPPED);
        // Outside calls are not the job's.
        let mut out = Session::new(Instant::now());
        assert_ne!(tool_result(&mut out, Some(&call), Instant::now())["content"][0]["text"], UNCHECKED);
        close_sidebar(job + 1); // another job's close changes nothing
        assert!(sidebar_open() && !stopped(seen));
        let t0 = Instant::now();
        close_sidebar(job);
        assert!(stopped(seen), "the job's calls are stopped");
        let mut b = [0u8; 8];
        assert!(matches!(r.read(&mut b), Ok(0)), "the connection is shut");
        assert!(send_if_live(seen, 0, || ()).is_none(), "no input for a stopped call");
        assert!(send_if_live(stops(), 0, || ()).is_some());
        assert!(send_if_live(stops(), u64::MAX, || ()).is_none(), "no input for a store that is not live");
        let v = json!({"jsonrpc": "2.0", "id": 1, "result": {"content": [{"type": "text", "text": "page text"}], "isError": false}});
        assert_eq!(deliverable(v.clone(), &[]), v, "no hidden store: sent as it is");
        let gone = deliverable(v, &[u64::MAX]);
        assert_eq!(gone["result"]["content"][0]["text"], crate::agent_tools::GONE, "a torn-down store's text is never sent");
        assert_eq!(gone["result"]["isError"], true);
        assert_eq!(gone["id"], 1);
        assert!(!reserve_side(0) && !reserve_side(LOW + 1));
        while SIDE_THREADS.load(Ordering::SeqCst) > 0 && t0.elapsed() < Duration::from_secs(1) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(SIDE_THREADS.load(Ordering::SeqCst), 0, "sidebar threads left after 1 s");
        assert!(std::fs::symlink_metadata(&path).is_err(), "socket file left");
        assert!(!sidebar_open());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // The real read loop over a socket pair.
    fn pair() -> (UnixStream, std::thread::JoinHandle<()>) {
        let (a, b) = UnixStream::pair().unwrap();
        a.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        (a, std::thread::spawn(move || serve(b, &AtomicBool::new(false), Session::new(Instant::now()))))
    }

    fn read_reply(r: &mut impl std::io::BufRead) -> Value {
        let mut s = String::new();
        r.read_line(&mut s).unwrap();
        serde_json::from_str(&s).unwrap()
    }

    #[test]
    fn serve_answers_and_closes_on_a_long_line() {
        use std::io::BufRead;
        let (mut a, t) = pair();
        let mut r = std::io::BufReader::new(a.try_clone().unwrap());
        a.write_all(format!("{INIT}\n").as_bytes()).unwrap();
        assert_eq!(read_reply(&mut r)["result"]["serverInfo"]["name"], "iron");
        a.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}\n\xff\xfe\n").unwrap();
        assert_eq!(read_reply(&mut r)["result"]["tools"].as_array().map(|t| t.len()), Some(20));
        assert_eq!(read_reply(&mut r)["error"]["code"], PARSE_ERROR, "bad UTF-8 gets a parse error");
        // Over 1 MB with no newline: the server closes.
        let w = a.try_clone().unwrap();
        std::thread::spawn(move || {
            let _ = (&w).write_all(&vec![b'x'; MAX_LINE + 2]);
        });
        let mut rest = String::new();
        assert_eq!(r.read_line(&mut rest).unwrap(), 0, "EOF after an over-long line");
        t.join().unwrap();
    }
}
