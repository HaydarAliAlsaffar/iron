//! Terminal prompts for `live`. Lines come from stdin; end of input or a read error always means
//! stop (fail closed). The pairing code comes from /dev/tty with echo off (spike 13) and is never
//! printed, logged or stored.
use std::io::{BufRead, Write};
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

/// Both ends must be a terminal. A tty does not prove a person is there; it only refuses runs that
/// are certainly not Ali typing (spike 13 slip: piped input once started a pairing).
pub fn is_terminal() -> bool {
    (unsafe { libc::isatty(0) == 1 && libc::isatty(1) == 1 }) && std::fs::File::open("/dev/tty").is_ok()
}

/// One trimmed line, or None at end of input.
pub fn line(prompt: &str) -> Option<String> {
    print!("{prompt}");
    let _ = std::io::stdout().flush();
    let mut l = String::new();
    match std::io::stdin().lock().read_line(&mut l) {
        Ok(n) if n > 0 => Some(l.trim().to_string()),
        _ => None,
    }
}

/// y or n. None at end of input (the caller stops).
pub fn yes_no(q: &str) -> Option<bool> {
    loop {
        match line(&format!("   {q} (y/n): "))?.to_lowercase().as_str() {
            "y" | "yes" => return Some(true),
            "n" | "no" => return Some(false),
            _ => println!("   Type y or n."),
        }
    }
}

/// Overwrite a String in place (best effort).
pub fn wipe(s: &mut String) {
    unsafe { s.as_bytes_mut().fill(0) };
    s.clear();
}

/// Exactly 6 ASCII digits from /dev/tty, echo off, 120 s. Empty line = cancel.
pub fn read_code() -> Result<String, &'static str> {
    let tty = std::fs::OpenOptions::new().read(true).write(true).open("/dev/tty").map_err(|_| "no terminal")?;
    let fd = tty.as_raw_fd();
    let old = echo_off(fd)?;
    crate::guard::set_tty(Some(old)); // Ctrl-C while echo is off restores it
    let mut w = &tty;
    let deadline = Instant::now() + Duration::from_secs(120);
    let out = loop {
        let _ = write!(w, "   Type the 6-digit code macOS shows, then Enter (it will not show; empty = cancel): ");
        let _ = w.flush();
        let left = deadline.saturating_duration_since(Instant::now()).as_millis() as i32;
        let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        if left <= 0 || unsafe { libc::poll(&mut p, 1, left) } <= 0 {
            break Err("timeout");
        }
        let mut l = String::new();
        let n = std::io::BufReader::new(&tty).read_line(&mut l).unwrap_or(0);
        let _ = writeln!(w);
        let mut t = l.trim_end_matches(['\n', '\r']).to_string();
        wipe(&mut l);
        if n == 0 || t.is_empty() {
            break Err("cancel");
        }
        if t.len() == 6 && t.bytes().all(|b| b.is_ascii_digit()) {
            break Ok(t);
        }
        wipe(&mut t);
        let _ = writeln!(w, "   That is not 6 digits. Try again.");
    };
    unsafe { libc::tcsetattr(fd, libc::TCSANOW, &old) };
    crate::guard::set_tty(None);
    out
}

/// Turn echo off and read it back. Any failure stops the prompt: the code must never show.
fn echo_off(fd: i32) -> Result<libc::termios, &'static str> {
    let mut old: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcgetattr(fd, &mut old) } != 0 {
        return Err("no terminal");
    }
    let mut new = old;
    new.c_lflag &= !(libc::ECHO as libc::tcflag_t);
    let mut now: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &new) } != 0 || unsafe { libc::tcgetattr(fd, &mut now) } != 0 || now.c_lflag & (libc::ECHO as libc::tcflag_t) != 0 {
        unsafe { libc::tcsetattr(fd, libc::TCSANOW, &old) };
        return Err("echo could not be turned off");
    }
    Ok(old)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn echo_off_works_on_a_pty_and_fails_closed_on_a_pipe() {
        let (mut m, mut sl) = (0, 0);
        assert_eq!(unsafe { libc::openpty(&mut m, &mut sl, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) }, 0);
        let old = echo_off(sl).expect("pty");
        assert!(old.c_lflag & (libc::ECHO as libc::tcflag_t) != 0);
        let mut now: libc::termios = unsafe { std::mem::zeroed() };
        unsafe { libc::tcgetattr(sl, &mut now) };
        assert_eq!(now.c_lflag & (libc::ECHO as libc::tcflag_t), 0);
        unsafe {
            libc::close(m);
            libc::close(sl);
        }
        let (r, _w) = std::io::pipe().unwrap();
        assert!(echo_off(r.as_raw_fd()).is_err());
    }
}
