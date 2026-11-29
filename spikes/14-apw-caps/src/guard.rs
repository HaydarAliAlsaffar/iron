//! Ctrl-C, kill and hang-up: restore the terminal, kill Chrome's process group, delete the temp
//! folder, and print the canary delete steps if a save went out. SIGINT, SIGTERM and SIGHUP are
//! blocked in every thread (install() runs before any other thread starts, and threads inherit the
//! mask) and one thread takes them with sigwait, so the cleanup is normal code, not a signal handler.
//! posix_spawn gives Chrome an empty mask (cdp.rs SETSIGMASK), so Chrome is not affected.
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

struct State {
    chrome: Option<i32>,
    root: Option<PathBuf>,
    tty: Option<libc::termios>,
    note: Option<String>,
}

static S: Mutex<State> = Mutex::new(State { chrome: None, root: None, tty: None, note: None });

fn st() -> MutexGuard<'static, State> {
    S.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn install() {
    let mut set: libc::sigset_t = unsafe { std::mem::zeroed() };
    unsafe {
        libc::sigemptyset(&mut set);
        for s in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            libc::sigaddset(&mut set, s);
        }
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
    }
    std::thread::spawn(move || {
        let mut sig = 0;
        if unsafe { libc::sigwait(&set, &mut sig) } != 0 {
            return;
        }
        let note = cleanup();
        println!("\r\nStopped (signal {sig}). Chrome stopped, temp folder removed, terminal restored.");
        if let Some(n) = note {
            println!("{n}");
        }
        std::process::exit(128 + sig);
    });
}

pub fn set_chrome(p: Option<i32>) {
    st().chrome = p;
}
pub fn set_root(r: Option<PathBuf>) {
    st().root = r;
}
pub fn set_tty(t: Option<libc::termios>) {
    st().tty = t;
}
/// Text printed if the run is stopped by a signal (the canary delete steps once a save went out).
pub fn set_note(n: Option<String>) {
    st().note = n;
}

/// Undo everything armed. Safe to run twice (each item is taken once).
pub fn cleanup() -> Option<String> {
    let mut s = st();
    if let Some(t) = s.tty.take() {
        if let Ok(f) = std::fs::OpenOptions::new().read(true).write(true).open("/dev/tty") {
            unsafe { libc::tcsetattr(std::os::fd::AsRawFd::as_raw_fd(&f), libc::TCSANOW, &t) };
        }
    }
    if let Some(p) = s.chrome.take() {
        unsafe {
            libc::killpg(p, libc::SIGKILL);
            libc::waitpid(p, &mut 0, 0);
        }
    }
    if let Some(r) = s.root.take() {
        let _ = std::fs::remove_dir_all(r);
    }
    s.note.take()
}
