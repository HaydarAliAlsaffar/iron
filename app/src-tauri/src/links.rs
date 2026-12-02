// Links from other apps (Phase 7 item 1). Mail or Slack hand Iron a web address (macOS "Opened"
// event), or a second Iron process is started with one. Nothing here runs per page.
//
// Flow: the event only queues the address (never inside the event callback: that runs on the main
// thread, and tab work waits for it). A worker thread opens the queue once session restore has
// finished (`ready`). A second process (started while Iron runs) sends its addresses over a private
// Unix socket in the data folder and exits.
//
// Input is untrusted: web addresses only (tabs::check_target), at most MAX_INPUT bytes each, at
// most MAX_QUEUED waiting. A local web page (tabs::local_page) is taken only from the Opened event in
// the first Iron, never from the socket or the command line (DECISIONS 30/11/26). The socket is
// 0600 inside the 0700 data folder and every peer must be our own user (getpeereid). No TCP port.
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Url};

use crate::ipc_guard::CHROME;
use crate::nav::MAX_INPUT;

/// Addresses waiting for the restore to finish. Extra ones are dropped and counted.
pub const MAX_QUEUED: usize = 20;
/// Lines the socket reads at most from one second process.
const MAX_LINES: usize = 64;
pub const SOCKET: &str = "open.sock";
/// What the chrome shows when the tab cap stops a link.
pub const CAP_NOTE: &str = "Too many tabs open";
/// One whole request (connect to answer) gets this long, however slowly the sender writes.
const REQUEST_TIME: Duration = Duration::from_secs(2);
/// A second Iron waits this long for the first one's socket to appear.
const CONNECT_TIME: Duration = Duration::from_secs(5);
/// A second Iron collects its links (command line and Opened events) this long, then sends once.
const COLLECT_TIME: Duration = Duration::from_millis(500);

#[derive(Default)]
struct State {
    ready: bool,
    queue: Vec<Url>,
}

static STATE: Mutex<State> = Mutex::new(State { ready: false, queue: Vec::new() });
/// Wakes the one drain worker: something was queued, or the restore finished.
static WAKE: Condvar = Condvar::new();
/// Addresses refused (not web, too long) and dropped (queue full, tab cap), for the log and the selftest.
pub static REFUSED: AtomicUsize = AtomicUsize::new(0);
pub static DROPPED: AtomicUsize = AtomicUsize::new(0);
/// Notes sent to the chrome (the selftest reads it).
pub static NOTES: AtomicUsize = AtomicUsize::new(0);
/// Set in a second process: where the running Iron's socket is.
static SECONDARY: OnceLock<PathBuf> = OnceLock::new();
/// A second process's collected links (command line plus Opened events), without repeats.
static PENDING: Mutex<Vec<Url>> = Mutex::new(Vec::new());

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Selftest negative controls: IRON_LINKS_CONTROL=<name> turns one fix off. Never in a normal build.
#[cfg(feature = "selftest")]
pub(crate) fn control(name: &str) -> bool {
    std::env::var("IRON_LINKS_CONTROL").is_ok_and(|v| v == name)
}
#[cfg(not(feature = "selftest"))]
pub(crate) fn control(_: &str) -> bool {
    false
}

/// Keep what fits under the cap, in order. Returns how many were dropped.
fn admit(queue: &mut Vec<Url>, urls: Vec<Url>) -> usize {
    let room = MAX_QUEUED.saturating_sub(queue.len());
    let dropped = urls.len().saturating_sub(room);
    queue.extend(urls.into_iter().take(room));
    dropped
}

/// Add links not already in the list, in order, up to the cap.
fn merge(list: &mut Vec<Url>, more: impl IntoIterator<Item = Url>) {
    for u in more {
        if list.len() < MAX_QUEUED && !list.contains(&u) {
            list.push(u);
        }
    }
}

/// Addresses from a second process: one per line, only complete lines (ending in "\n"), at most
/// MAX_LINES, each a web-looking address of at most MAX_INPUT bytes. Anything else is skipped.
fn parse_lines(bytes: &[u8]) -> Vec<Url> {
    let Some(end) = bytes.iter().rposition(|&b| b == b'\n') else { return vec![] };
    bytes[..end]
        .split(|&b| b == b'\n')
        .take(MAX_LINES)
        .filter(|l| l.len() <= MAX_INPUT)
        .filter_map(|l| std::str::from_utf8(l).ok())
        .filter_map(|s| Url::parse(s.trim()).ok())
        .collect()
}

fn log(msg: &str) {
    eprintln!("links: {msg}");
}

/// May this address be queued? Web addresses always; a file: URL on this Mac only when macOS handed it
/// over. No disk access here (this runs on the event thread): the worker checks a file with
/// `tabs::local_page` before it opens anything.
fn admissible(u: &Url, web: bool, from_macos: bool) -> bool {
    u.as_str().len() <= MAX_INPUT && (web || (from_macos && u.scheme() == "file" && u.to_file_path().is_ok()))
}

/// Queue addresses and wake the worker. `from_macos`: the Opened event in this (first) Iron, the only
/// source a local page may come from. Returns (accepted, dropped). Accepted means queued, not opened:
/// the tab cap or a failed load can still stop it later.
fn accept(urls: Vec<Url>, app: &AppHandle, from_macos: bool) -> (usize, usize) {
    let (good, bad): (Vec<Url>, Vec<Url>) = urls.into_iter().partition(|u| admissible(u, crate::tabs::check_target(app, u).is_ok(), from_macos));
    if !bad.is_empty() {
        REFUSED.fetch_add(bad.len(), Ordering::SeqCst);
        log(&format!("refused {} address(es) that are not web addresses (or local pages from macOS) or are too long", bad.len()));
    }
    let mut s = state();
    let before = s.queue.len();
    let dropped = admit(&mut s.queue, good);
    let accepted = s.queue.len() - before;
    drop(s);
    if dropped > 0 {
        DROPPED.fetch_add(dropped, Ordering::SeqCst);
        log(&format!("{dropped} address(es) dropped, {MAX_QUEUED} are already waiting"));
    }
    WAKE.notify_one();
    (accepted, dropped)
}

/// The macOS "Opened" event. Runs on the event thread: it only queues. In a second Iron it adds to
/// the list the second process sends once (see `secondary_run`).
pub fn opened(app: &AppHandle, urls: Vec<Url>) {
    if SECONDARY.get().is_some() {
        merge(&mut PENDING.lock().unwrap_or_else(|e| e.into_inner()), urls);
        return;
    }
    accept(urls, app, true);
}

/// Session restore has finished: from now on queued addresses open. Runs on the start thread.
pub fn ready(_app: &AppHandle) {
    state().ready = true;
    WAKE.notify_one();
}

/// The one worker that opens queued links, started once with the socket. Each address opens in
/// order (each is active when it opens, so the last one ends up shown). At the tab cap the rest
/// are dropped and the chrome says so.
fn start_worker(app: &AppHandle) {
    static ONCE: OnceLock<()> = OnceLock::new();
    if ONCE.set(()).is_err() {
        return;
    }
    let app = app.clone();
    let _ = std::thread::Builder::new().name("links-open".into()).spawn(move || loop {
        let batch = {
            let mut s = state();
            while !(s.ready && !s.queue.is_empty()) {
                s = WAKE.wait(s).unwrap_or_else(|e| e.into_inner());
            }
            std::mem::take(&mut s.queue)
        };
        let total = batch.len();
        for (n, url) in batch.into_iter().enumerate() {
            // A file: URL is only queued from the Opened event; here, off the event thread, it must be
            // a local web page (`tabs::local_page`), or it is refused and counted before anything shows.
            if url.scheme() == "file" && crate::tabs::local_page(&url).is_none() {
                REFUSED.fetch_add(1, Ordering::SeqCst);
                log("refused a file that is not a local web page Iron may open");
                continue;
            }
            // A closed (hidden) window comes back before the tab opens.
            #[cfg(target_os = "macos")]
            if !crate::mac::window::control("nolinkshow") && crate::mac::window::show(&app).is_err() {
                log("a link was not opened: the window could not be shown");
                continue;
            }
            // A link Ali opened in another app: its page may ask about an app link once with no click.
            crate::applinks::real_input();
            // open_file checks the file again, under the tab lock, and again right before the load.
            let opened = if url.scheme() == "file" { crate::tabs::open_file(&app, &url) } else { crate::tabs::open(&app, url) };
            match opened {
                Ok(_) => {}
                Err(e) if e == crate::tabs::TOO_MANY => {
                    DROPPED.fetch_add(total - n, Ordering::SeqCst);
                    NOTES.fetch_add(1, Ordering::SeqCst);
                    let _ = app.emit_to(CHROME, "note", CAP_NOTE);
                    break;
                }
                Err(e) => log(&format!("a link did not open: {e}")),
            }
        }
    });
}

/// Start what the first Iron needs, as early as possible after it took the data folder lock: the
/// worker and the socket a second Iron sends links to.
pub fn start(app: &AppHandle, dir: &Path) {
    start_worker(app);
    serve(app, dir);
}

#[cfg(feature = "selftest")]
pub fn is_ready() -> bool {
    state().ready
}

#[cfg(feature = "selftest")]
pub fn queued() -> usize {
    state().queue.len()
}

// ---- the socket (Unix) ----

#[cfg(unix)]
pub use unix::{forward, serve};
#[cfg(all(unix, feature = "selftest"))]
pub use unix::rebind;

#[cfg(not(unix))]
pub fn serve(_: &AppHandle, _: &Path) {}
#[cfg(not(unix))]
pub fn forward(_: &Path, _: &[Url]) -> Result<(usize, usize), String> {
    Err("not available on Windows yet".into())
}

#[cfg(unix)]
mod unix {
    use super::*;
    use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
    use std::os::unix::io::AsRawFd;
    use std::os::unix::net::{UnixListener, UnixStream};

    /// sun_path holds 104 bytes on macOS, with the final NUL.
    const MAX_PATH: usize = 100;

    fn peer_is_me(s: &UnixStream) -> bool {
        let (mut uid, mut gid) = (u32::MAX, u32::MAX);
        // SAFETY: a live socket fd and two live out values of the right size (uid_t and gid_t are u32).
        let ok = unsafe { libc::getpeereid(s.as_raw_fd(), &mut uid, &mut gid) } == 0;
        // SAFETY: getuid takes nothing and cannot fail.
        ok && uid == unsafe { libc::getuid() }
    }

    /// Listen on `dir/open.sock` (the folder is ours and locked: any socket of ours there is a leftover).
    /// A failure is logged and the app runs on without the socket.
    pub fn serve(app: &AppHandle, dir: &Path) {
        if let Err(e) = start(app, dir) {
            log(&format!("no socket for links from a second Iron: {e}"));
        }
    }

    /// Selftest: bind the socket again (after the test removed the name), as a late first Iron would.
    #[cfg(feature = "selftest")]
    pub fn rebind(app: &AppHandle, dir: &Path) -> Result<(), String> {
        start(app, dir)
    }

    fn start(app: &AppHandle, dir: &Path) -> Result<(), String> {
        let path = dir.join(SOCKET);
        if path.as_os_str().len() > MAX_PATH {
            return Err("the data folder path is too long for a socket".into());
        }
        match std::fs::symlink_metadata(&path) {
            Ok(m) if m.file_type().is_socket() && m.uid() == unsafe { libc::getuid() } => std::fs::remove_file(&path).map_err(|e| e.to_string())?,
            Ok(_) => return Err("something that is not our socket is in its place".into()),
            Err(_) => {}
        }
        let l = UnixListener::bind(&path).map_err(|e| e.to_string())?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).map_err(|e| e.to_string())?;
        let app = app.clone();
        std::thread::Builder::new()
            .name("links-listen".into())
            .spawn(move || {
                for s in l.incoming().flatten() {
                    handle(&app, s);
                }
            })
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// Read the whole request before `deadline` (an absolute time, so a sender that drips one byte at
    /// a time is cut off too). None: too slow or a read error. At most `limit` bytes.
    fn read_request(s: &UnixStream, deadline: Instant, limit: usize) -> Option<Vec<u8>> {
        let (mut buf, mut chunk, mut r) = (Vec::new(), [0u8; 4096], s);
        loop {
            // Selftest control "drip": the old rule, a fresh 2 s for every read.
            let left = if control("drip") { REQUEST_TIME } else { deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero())? };
            s.set_read_timeout(Some(left)).ok()?;
            match r.read(&mut chunk) {
                Ok(0) => return Some(buf),
                Ok(n) => {
                    buf.extend_from_slice(&chunk[..n]);
                    if buf.len() >= limit {
                        return Some(buf);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return None,
            }
        }
    }

    fn handle(app: &AppHandle, s: UnixStream) {
        let deadline = Instant::now() + REQUEST_TIME;
        // An accepted socket can inherit the listener's flags on macOS.
        if s.set_nonblocking(false).is_err() || !peer_is_me(&s) {
            log("refused a connection from another user");
            return;
        }
        // The sender closes its writing side when done; the deadline and the limit bound a slow or endless one.
        let Some(buf) = read_request(&s, deadline, (MAX_INPUT + 1) * MAX_LINES) else {
            log("a request was too slow or broke off; dropped");
            return;
        };
        let urls = parse_lines(&buf);
        // Never a local page from here: any process of ours can write to this socket. Selftest
        // control "socketfile" lets them through (the socket line must then fail).
        let (accepted, dropped) = if urls.is_empty() { (0, 0) } else { accept(urls, app, control("socketfile")) };
        if accepted > 0 {
            raise(app);
        }
        let _ = s.set_write_timeout(deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()).or(Some(Duration::from_millis(200))));
        // "ok" means queued, not opened: the tab cap or a failed load can still stop a link.
        let _ = (&s).write_all(format!("ok {accepted} {dropped}\n").as_bytes());
    }

    /// Bring the window forward for a link that came from a second process (never in a selftest run).
    fn raise(app: &AppHandle) {
        #[cfg(not(feature = "selftest"))]
        {
            use tauri::Manager;
            if let Some(w) = app.get_window("main") {
                let _ = w.set_focus();
            }
        }
        #[cfg(feature = "selftest")]
        let _ = app;
    }

    /// Send addresses to the running Iron in `dir`, one try. Ok((accepted, dropped)) when it answered
    /// "ok <accepted> <dropped>". A connect failure starts with "connect:".
    pub fn forward(dir: &Path, urls: &[Url]) -> Result<(usize, usize), String> {
        let path = dir.join(SOCKET);
        if path.as_os_str().len() > MAX_PATH {
            return Err("the data folder path is too long for a socket".into());
        }
        let mut s = UnixStream::connect(&path).map_err(|e| format!("connect: {e}"))?;
        let _ = (s.set_read_timeout(Some(REQUEST_TIME)), s.set_write_timeout(Some(REQUEST_TIME)));
        let mut out = String::new();
        for u in urls.iter().take(MAX_QUEUED) {
            out.push_str(u.as_str());
            out.push('\n');
        }
        s.write_all(out.as_bytes()).map_err(|e| format!("write: {e}"))?;
        s.shutdown(std::net::Shutdown::Write).map_err(|e| format!("shutdown: {e}"))?;
        let mut reply = String::new();
        s.take(32).read_to_string(&mut reply).map_err(|e| format!("read: {e}"))?;
        let mut p = reply.strip_prefix("ok ").unwrap_or("").split_whitespace().map(str::parse::<usize>);
        match (p.next(), p.next()) {
            (Some(Ok(a)), Some(Ok(d))) => Ok((a, d)),
            _ => Err("the running Iron did not answer".into()),
        }
    }

    /// `forward`, but while the first Iron has not made its socket yet (it is still starting) a failed
    /// connect is tried again every 50 ms until `total` has passed.
    pub fn forward_wait(dir: &Path, urls: &[Url], total: Duration) -> Result<(usize, usize), String> {
        let end = Instant::now() + if control("retry") { Duration::ZERO } else { total };
        loop {
            match forward(dir, urls) {
                Err(e) if e.starts_with("connect:") && Instant::now() < end => std::thread::sleep(Duration::from_millis(50)),
                r => return r,
            }
        }
    }
}

#[cfg(unix)]
use unix::forward_wait;
#[cfg(not(unix))]
fn forward_wait(_: &Path, _: &[Url], _: Duration) -> Result<(usize, usize), String> {
    Err("not available on Windows yet".into())
}

/// A second Iron (the data folder is taken): remember where the running one listens.
pub fn become_secondary(dir: &Path) {
    let _ = SECONDARY.set(dir.to_path_buf());
}

/// The web addresses among the command line arguments (a second process started with a link).
pub fn args_urls() -> Vec<Url> {
    std::env::args().skip(1).filter_map(|a| Url::parse(&a).ok()).filter(|u| matches!(u.scheme(), "http" | "https")).collect()
}

/// What a second process does after `become_secondary`: collect its command line links and the
/// Opened events that arrive in the first 500 ms, send them once (waiting up to 5 s for the first
/// Iron's socket), and exit. With nothing after 3 s it says so and exits 0.
pub fn secondary_run() {
    std::thread::spawn(|| {
        let Some(dir) = SECONDARY.get() else { return };
        merge(&mut PENDING.lock().unwrap_or_else(|e| e.into_inner()), args_urls());
        let (start, mut first) = (Instant::now(), None::<Instant>);
        let urls = loop {
            let have = !PENDING.lock().unwrap_or_else(|e| e.into_inner()).is_empty();
            if have && first.is_none() {
                first = Some(Instant::now());
            }
            if first.is_some_and(|f| f.elapsed() >= COLLECT_TIME) {
                break std::mem::take(&mut *PENDING.lock().unwrap_or_else(|e| e.into_inner()));
            }
            if first.is_none() && start.elapsed() >= Duration::from_secs(3) {
                log("Iron is already running; nothing to open");
                std::process::exit(0);
            }
            std::thread::sleep(Duration::from_millis(25));
        };
        match forward_wait(dir, &urls, CONNECT_TIME) {
            Ok((_, dropped)) => {
                if dropped > 0 {
                    log(&format!("{dropped} link(s) were dropped: Iron already has {MAX_QUEUED} waiting"));
                }
                std::process::exit(0)
            }
            Err(e) => {
                log(&format!("Iron is already running, and the link could not be passed to it: {e}"));
                std::process::exit(1);
            }
        }
    });
}

#[cfg(feature = "selftest")]
pub fn send_for_test(dir: &Path, urls: &[Url]) -> Result<(usize, usize), String> {
    forward(dir, urls)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn queue_keeps_20_and_counts_the_rest() {
        let mut q = vec![];
        let all: Vec<Url> = (0..25).map(|i| u(&format!("https://a.test/{i}"))).collect();
        assert_eq!(admit(&mut q, all), 5);
        assert_eq!(q.len(), 20);
        assert_eq!(q[0].path(), "/0");
        assert_eq!(q[19].path(), "/19");
        assert_eq!(admit(&mut q, vec![u("https://b.test/")]), 1); // full
        let mut half = vec![u("https://a.test/")];
        assert_eq!(admit(&mut half, vec![u("https://b.test/"), u("https://c.test/")]), 0);
        assert_eq!(half.len(), 3);
    }

    #[test]
    fn second_process_links_have_no_repeats() {
        let mut l = vec![];
        merge(&mut l, [u("https://a.test/"), u("https://b.test/")]);
        merge(&mut l, [u("https://a.test/"), u("https://c.test/")]);
        assert_eq!(l.iter().map(|x| x.host_str().unwrap()).collect::<Vec<_>>(), ["a.test", "b.test", "c.test"]);
        merge(&mut l, (0..40).map(|i| u(&format!("https://d.test/{i}"))));
        assert_eq!(l.len(), MAX_QUEUED);
    }

    #[test]
    fn local_pages_only_from_macos() {
        // No disk access: any file: URL on this Mac may be queued from the Opened event (the worker
        // then checks it with tabs::local_page); the socket (from_macos false) may queue none.
        for page in ["file:///Users/x/Downloads/p.html", "file:///etc/passwd", "file://localhost/tmp/a.html"] {
            assert!(admissible(&u(page), false, true), "{page}");
            assert!(!admissible(&u(page), false, false), "{page}");
        }
        // Not a file on this Mac, or not a file at all: refused even from macOS.
        for bad in ["file://evil.test/x.html", "javascript:alert(1)", "data:text/html,x"] {
            assert!(!admissible(&u(bad), false, true), "{bad}");
        }
        // Web addresses as before, with the length cap (files too).
        assert!(admissible(&u("https://a.test/"), true, false));
        assert!(!admissible(&u(&format!("https://a.test/{}", "x".repeat(MAX_INPUT))), true, true));
        assert!(!admissible(&u(&format!("file:///tmp/{}.html", "x".repeat(MAX_INPUT))), false, true));
    }

    #[test]
    fn socket_lines_are_bounded() {
        let long = format!("https://a.test/{}\n", "x".repeat(MAX_INPUT));
        let input = format!("https://a.test/one\nnot a url\n\n{long}javascript:alert(1)\nhttps://b.test/two\n");
        let got: Vec<String> = parse_lines(input.as_bytes()).iter().map(|u| u.to_string()).collect();
        // The scheme is not judged here (check_target does that later); the long line and junk are gone.
        assert_eq!(got, ["https://a.test/one", "javascript:alert(1)", "https://b.test/two"]);
        // An unfinished last line is dropped; no newline at all gives nothing.
        assert_eq!(parse_lines(b"https://a.test/ok\nhttps://a.test/cu").len(), 1);
        assert!(parse_lines(b"https://a.test/ok").is_empty());
        assert!(parse_lines(b"").is_empty());
        // Invalid UTF-8 is skipped.
        assert_eq!(parse_lines(b"\xff\xfe\nhttps://a.test/ok\n").len(), 1);
        // At most MAX_LINES lines.
        let many = "https://a.test/\n".repeat(MAX_LINES + 10);
        assert_eq!(parse_lines(many.as_bytes()).len(), MAX_LINES);
    }
}
