// Sync folder file access through NSFileCoordinator (sync.rs `DirFolder`). iCloud Drive (or another
// sync tool) may be writing the same files, so every read and every move asks the coordinator first.
// Called off the main thread only (the sync worker, and the check view's commands on tokio threads):
// a coordinated read can wait for a download. Each read runs on a thread of its own and gets
// READ_TIMEOUT_MS; after that the wait is cancelled and the file is skipped for this run.
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;

use objc2::rc::Retained;
use objc2::AnyThread;
use objc2_foundation::{NSError, NSFileCoordinator, NSFileCoordinatorReadingOptions, NSFileCoordinatorWritingOptions, NSString, NSURL};

fn url(p: &Path) -> Retained<NSURL> {
    NSURL::fileURLWithPath(&NSString::from_str(&p.to_string_lossy()))
}

fn path_of(u: NonNull<NSURL>) -> Option<PathBuf> {
    // SAFETY: the coordinator passes a valid NSURL for the life of the accessor block.
    let u = unsafe { u.as_ref() };
    u.path().map(|s| PathBuf::from(s.to_string()))
}

fn failed(e: &Option<Retained<NSError>>) -> std::io::Error {
    let code = e.as_ref().map_or(0, |e| e.code());
    std::io::Error::other(format!("the file coordinator refused (code {code})"))
}

/// How long one coordinated read may wait (for a download) before the file is skipped this run.
pub static READ_TIMEOUT_MS: AtomicU64 = AtomicU64::new(30_000);
/// Files whose read thread is still waiting (a file is never waited on twice at once).
static WAITING: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

/// A coordinator shared with the thread that waits on it.
struct Shared(Retained<NSFileCoordinator>);
// SAFETY: NSFileCoordinator is thread safe; `cancel` is meant to be called from another thread
// while a coordinate call waits.
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

/// Reads still waiting (tests).
#[cfg(test)]
pub fn waiting() -> usize {
    WAITING.lock().unwrap_or_else(|e| e.into_inner()).len()
}

fn timed_out() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::TimedOut, "still downloading")
}

/// Run `read` on the file at `p` inside a coordinated read, on a thread of its own, for at most
/// READ_TIMEOUT_MS. On a timeout the wait is cancelled and this returns TimedOut at once; a
/// missing file is never a delete (the union does not need every file).
pub fn read<T: Send + 'static>(p: &Path, read: fn(&Path) -> std::io::Result<T>) -> std::io::Result<T> {
    #[cfg(feature = "selftest")]
    if crate::sync::control("timeout") {
        let c = NSFileCoordinator::initWithFilePresenter(NSFileCoordinator::alloc(), None);
        return coordinated(&c, p, read);
    }
    if !WAITING.lock().unwrap_or_else(|e| e.into_inner()).insert(p.to_path_buf()) {
        return Err(timed_out());
    }
    let c = Arc::new(Shared(NSFileCoordinator::initWithFilePresenter(NSFileCoordinator::alloc(), None)));
    let (tx, rx) = std::sync::mpsc::channel();
    let (c2, p2) = (c.clone(), p.to_path_buf());
    let started = std::thread::Builder::new().name("iron-sync-read".into()).spawn(move || {
        let r = coordinated(&c2.0, &p2, read);
        WAITING.lock().unwrap_or_else(|e| e.into_inner()).remove(&p2);
        let _ = tx.send(r);
    });
    if let Err(e) = started {
        WAITING.lock().unwrap_or_else(|e| e.into_inner()).remove(p);
        return Err(e);
    }
    match rx.recv_timeout(Duration::from_millis(READ_TIMEOUT_MS.load(Ordering::Relaxed))) {
        Ok(r) => r,
        Err(_) => {
            c.0.cancel();
            Err(timed_out())
        }
    }
}

fn coordinated<T>(c: &NSFileCoordinator, p: &Path, read: fn(&Path) -> std::io::Result<T>) -> std::io::Result<T> {
    let mut err: Option<Retained<NSError>> = None;
    let out: RefCell<Option<std::io::Result<T>>> = RefCell::new(None);
    let block = block2::RcBlock::new(|u: NonNull<NSURL>| {
        let r = path_of(u).ok_or_else(|| std::io::Error::other("no path")).and_then(|p| read(&p));
        *out.borrow_mut() = Some(r);
    });
    c.coordinateReadingItemAtURL_options_error_byAccessor(&url(p), NSFileCoordinatorReadingOptions::empty(), Some(&mut err), &block);
    drop(block);
    match out.into_inner() {
        Some(r) => r,
        None => Err(failed(&err)),
    }
}

/// Move `from` to `to` inside a coordinated move. Never replaces a file: an existing `to` is
/// AlreadyExists (renamex_np with RENAME_EXCL).
pub fn move_file(from: &Path, to: &Path) -> std::io::Result<()> {
    let c = NSFileCoordinator::initWithFilePresenter(NSFileCoordinator::alloc(), None);
    let mut err: Option<Retained<NSError>> = None;
    let out: RefCell<Option<std::io::Result<()>>> = RefCell::new(None);
    let block = block2::RcBlock::new(|a: NonNull<NSURL>, b: NonNull<NSURL>| {
        let r = match (path_of(a), path_of(b)) {
            (Some(a), Some(b)) => {
                let r = rename_excl(&a, &b);
                if r.is_ok() {
                    c.itemAtURL_didMoveToURL(&url(&a), &url(&b));
                }
                r
            }
            _ => Err(std::io::Error::other("no path")),
        };
        *out.borrow_mut() = Some(r);
    });
    c.coordinateWritingItemAtURL_options_writingItemAtURL_options_error_byAccessor(
        &url(from),
        NSFileCoordinatorWritingOptions::ForMoving,
        &url(to),
        NSFileCoordinatorWritingOptions::ForReplacing,
        Some(&mut err),
        &block,
    );
    drop(block);
    match out.into_inner() {
        Some(r) => r,
        None => Err(failed(&err)),
    }
}

/// Selftest: hold `p` under a coordinated write (as iCloud does while a file downloads) until
/// `release` gets a message or 30 s pass. `held` gets a message once the hold is in place.
#[cfg(any(test, feature = "selftest"))]
pub fn hold(p: &Path, held: std::sync::mpsc::Sender<()>, release: std::sync::mpsc::Receiver<()>) {
    let c = NSFileCoordinator::initWithFilePresenter(NSFileCoordinator::alloc(), None);
    let mut err: Option<Retained<NSError>> = None;
    let block = block2::RcBlock::new(|_: NonNull<NSURL>| {
        let _ = held.send(());
        let _ = release.recv_timeout(Duration::from_secs(30));
    });
    c.coordinateWritingItemAtURL_options_error_byAccessor(&url(p), NSFileCoordinatorWritingOptions::ForReplacing, Some(&mut err), &block);
}

/// rename(2) that refuses to replace an existing name.
pub fn rename_excl(from: &Path, to: &Path) -> std::io::Result<()> {
    let a = CString::new(from.as_os_str().as_bytes()).map_err(std::io::Error::other)?;
    let b = CString::new(to.as_os_str().as_bytes()).map_err(std::io::Error::other)?;
    // SAFETY: two valid C strings.
    if unsafe { libc::renamex_np(a.as_ptr(), b.as_ptr(), libc::RENAME_EXCL) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// gethostuuid: this Mac's hardware UUID. None if it cannot be read.
pub fn host_uuid() -> Option<[u8; 16]> {
    let mut id = [0u8; 16];
    let ts = libc::timespec { tv_sec: 2, tv_nsec: 0 };
    // SAFETY: a 16-byte buffer and a valid timespec.
    (unsafe { libc::gethostuuid(id.as_mut_ptr(), &ts) } == 0).then_some(id)
}
