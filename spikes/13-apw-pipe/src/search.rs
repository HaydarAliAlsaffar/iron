//! Disk search (check s). A file can only hold a token if it was written after the token existed,
//! so only files changed since `since` are read (that keeps a search of all of ~/Library/Application
//! Support quick). Each needle is searched on its own, in UTF-8 and UTF-16LE. It prints where a hit
//! is, never the bytes. Unreadable paths, files over the size cap, links and other non-regular
//! entries (never followed) and roots that could not be found are counted and listed: they make a
//! result UNRESOLVED, never PASS. Ali's own browser profiles are skipped (never touch them).
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const SKIP: &[&str] = &[
    "Library/Application Support/Google/Chrome",
    "Library/Application Support/BraveSoftware",
    "Library/Application Support/app.iron.browser",
    "Library/Caches/app.iron.browser",
    "Library/WebKit/app.iron.browser",
];
pub const MAX_FILE: u64 = 512 << 20;

#[derive(Default, Debug)]
pub struct Found {
    pub files_read: usize,
    pub bytes_read: u64,
    /// Paths that could not be listed, stat'ed or read (macOS privacy folders, for example).
    pub unreadable: Vec<String>,
    /// Files changed since `since` but over MAX_FILE, so not read.
    pub too_big: Vec<String>,
    /// (needle index, path) for every file that holds that needle.
    pub hits: Vec<(usize, String)>,
    pub log_lines: usize,
    /// One flag per needle: found in `log show` output.
    pub log_hits: Vec<bool>,
    pub log_ran: bool,
    /// Links and other non-regular entries (sockets, fifos, devices) inside the roots. Not followed or
    /// read, so they make a result UNRESOLVED. Each ends in " (link)" or " (other)".
    pub not_regular: Vec<String>,
    /// Roots that could not be found (a failed `getconf`). Make a result UNRESOLVED.
    pub root_errors: Vec<String>,
}

/// The folders searched, plus an error line for every root that could not be found.
pub fn roots(rundir: &Path) -> (Vec<PathBuf>, Vec<String>) {
    let h = PathBuf::from(std::env::var("HOME").unwrap());
    let mut v: Vec<PathBuf> = ["Library/Caches", "Library/Application Support", "Library/WebKit", "Library/HTTPStorages", "Library/Logs"].iter().map(|p| h.join(p)).collect();
    v.push("/Library/Logs/DiagnosticReports".into());
    let mut errs = vec![];
    for k in ["DARWIN_USER_TEMP_DIR", "DARWIN_USER_CACHE_DIR"] {
        match Command::new("/usr/bin/getconf").arg(k).output() {
            Ok(o) if o.status.success() && !String::from_utf8_lossy(&o.stdout).trim().is_empty() => v.push(PathBuf::from(String::from_utf8_lossy(&o.stdout).trim())),
            Ok(o) => errs.push(format!("getconf {k}: exit {:?}, empty or failed", o.status.code())),
            Err(e) => errs.push(format!("getconf {k}: {e}")),
        }
    }
    v.push(rundir.to_path_buf());
    (v, errs)
}

fn forms(needle: &str) -> Vec<Vec<u8>> {
    vec![needle.as_bytes().to_vec(), needle.encode_utf16().flat_map(|u| u.to_le_bytes()).collect()]
}

fn has(hay: &[u8], n: &[u8]) -> bool {
    !n.is_empty() && hay.len() >= n.len() && hay.windows(n.len()).any(|w| w == n)
}

/// Streams `r` and returns, per needle, whether any of its forms appeared (chunks overlap).
fn stream(mut r: impl Read, needles: &[Vec<Vec<u8>>], lines: &mut usize, bytes: &mut u64) -> std::io::Result<Vec<bool>> {
    let keep = needles.iter().flatten().map(Vec::len).max().unwrap_or(0);
    let (mut buf, mut tail) = (vec![0u8; 1 << 20], Vec::<u8>::new());
    let mut seen = vec![false; needles.len()];
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            break;
        }
        *bytes += n as u64;
        *lines += buf[..n].iter().filter(|&&b| b == b'\n').count();
        tail.extend_from_slice(&buf[..n]);
        for (i, f) in needles.iter().enumerate() {
            seen[i] |= f.iter().any(|x| has(&tail, x));
        }
        let cut = tail.len().saturating_sub(keep);
        tail.drain(..cut);
    }
    buf.fill(0);
    tail.fill(0);
    Ok(seen)
}

fn scan(path: &Path, needles: &[Vec<Vec<u8>>], out: &mut Found) {
    let r = std::fs::File::open(path).and_then(|f| stream(f, needles, &mut 0, &mut out.bytes_read));
    match r {
        Ok(seen) => {
            out.files_read += 1;
            for (i, s) in seen.into_iter().enumerate() {
                if s {
                    out.hits.push((i, path.display().to_string()));
                }
            }
        }
        Err(_) => out.unreadable.push(path.display().to_string()),
    }
}

fn walk(dir: &Path, since: SystemTime, skip: &[PathBuf], needles: &[Vec<Vec<u8>>], out: &mut Found) {
    if skip.iter().any(|s| dir.starts_with(s)) {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        out.unreadable.push(dir.display().to_string());
        return;
    };
    for e in rd {
        let Ok(e) = e else {
            out.unreadable.push(format!("{} (an entry)", dir.display()));
            continue;
        };
        let p = e.path();
        let Ok(m) = e.metadata() else {
            // DirEntry::metadata does not follow links.
            out.unreadable.push(p.display().to_string());
            continue;
        };
        if m.is_dir() {
            walk(&p, since, skip, needles, out);
        } else if m.is_file() && m.modified().map_or(true, |t| t >= since) {
            if m.len() > MAX_FILE {
                out.too_big.push(p.display().to_string());
            } else {
                scan(&p, needles, out);
            }
        } else if !m.is_file() {
            let kind = if m.file_type().is_symlink() { "link" } else { "other" };
            out.not_regular.push(format!("{} ({kind})", p.display()));
        }
    }
}

/// Search files changed since `since`, then `log show` from `since`, for each needle on its own.
pub fn search(needles: &[&str], since: SystemTime, rundir: &Path) -> Found {
    let h = PathBuf::from(std::env::var("HOME").unwrap());
    let skip: Vec<PathBuf> = SKIP.iter().map(|s| h.join(s)).collect();
    let nf: Vec<Vec<Vec<u8>>> = needles.iter().map(|n| forms(n)).collect();
    let mut out = Found { log_hits: vec![false; needles.len()], ..Found::default() };
    let (rs, errs) = roots(rundir);
    out.root_errors = errs;
    for r in rs {
        walk(&r, since, &skip, &nf, &mut out);
    }
    let start = since.duration_since(UNIX_EPOCH).unwrap().as_secs() as i64 - 2;
    let fmt = Command::new("/bin/date").args(["-r", &start.to_string(), "+%Y-%m-%d %H:%M:%S"]).output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    // zsh has a builtin `log`; always the full path.
    if let Ok(mut c) = Command::new("/usr/bin/log").args(["show", "--style", "compact", "--info", "--debug", "--start", &fmt]).stdout(Stdio::piped()).stderr(Stdio::null()).spawn() {
        let so = c.stdout.take().unwrap();
        let (mut lines, mut bytes) = (0, 0);
        if let Ok(seen) = stream(so, &nf, &mut lines, &mut bytes) {
            out.log_hits = seen;
            out.log_ran = c.wait().is_ok_and(|s| s.success());
        }
        out.log_lines = lines;
    }
    out
}

/// Write a token to the unified log (logger -> syslog -> unified log) for the log positive control.
pub fn log_token(token: &str) {
    let _ = Command::new("/usr/bin/logger").args(["-t", "iron-spike13", token]).status();
    std::thread::sleep(Duration::from_secs(2));
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn needles_are_found_apart_in_utf8_and_utf16_and_old_files_are_skipped() {
        let d = crate::sys::tempdir("searchtest").unwrap();
        let since = SystemTime::now() - Duration::from_secs(1);
        let (a, b) = (crate::sys::random_text(24), crate::sys::random_text(24));
        std::fs::write(d.join("a.bin"), [b"xx".as_slice(), a.as_bytes(), b"yy"].concat()).unwrap();
        let u16: Vec<u8> = b.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        std::fs::create_dir(d.join("sub")).unwrap();
        std::fs::write(d.join("sub/b.bin"), &u16).unwrap();
        let nf = vec![forms(&a), forms(&b)];
        let mut out = Found::default();
        walk(&d, since, &[], &nf, &mut out);
        let a_hit: Vec<_> = out.hits.iter().filter(|h| h.0 == 0).collect();
        let b_hit: Vec<_> = out.hits.iter().filter(|h| h.0 == 1).collect();
        assert_eq!((a_hit.len(), b_hit.len()), (1, 1), "{out:?}");
        assert!(a_hit[0].1.ends_with("a.bin") && b_hit[0].1.ends_with("b.bin"));
        let mut out2 = Found::default();
        walk(&d, SystemTime::now() + Duration::from_secs(60), &[], &nf, &mut out2);
        assert!(out2.hits.is_empty(), "files older than `since` are not read");
        // A needle split across the 1 MB read boundary is still found.
        let mut big = vec![b'z'; (1 << 20) - 5];
        big.extend_from_slice(a.as_bytes());
        std::fs::write(d.join("c.bin"), &big).unwrap();
        let mut out3 = Found::default();
        scan(&d.join("c.bin"), &nf, &mut out3);
        assert_eq!(out3.hits.len(), 1);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn unreadable_paths_are_counted() {
        use std::os::unix::fs::PermissionsExt;
        let d = crate::sys::tempdir("searchtest").unwrap();
        std::fs::create_dir(d.join("locked")).unwrap();
        std::fs::write(d.join("locked/x"), b"x").unwrap();
        std::fs::set_permissions(d.join("locked"), std::fs::Permissions::from_mode(0o000)).unwrap();
        let mut out = Found::default();
        walk(&d, SystemTime::now() - Duration::from_secs(5), &[], &[forms("zzz")], &mut out);
        std::fs::set_permissions(d.join("locked"), std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(out.unreadable.len(), 1, "{out:?}");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn links_and_fifos_are_listed_not_followed() {
        let d = crate::sys::tempdir("searchtest").unwrap();
        let tok = crate::sys::random_text(24);
        // The token sits outside the walked folder, reachable only through the link.
        let outside = crate::sys::tempdir("searchtest").unwrap();
        std::fs::write(outside.join("t.bin"), tok.as_bytes()).unwrap();
        std::os::unix::fs::symlink(outside.join("t.bin"), d.join("link")).unwrap();
        let fifo = std::ffi::CString::new(d.join("fifo").display().to_string()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let mut out = Found::default();
        walk(&d, SystemTime::now() - Duration::from_secs(5), &[], &[forms(&tok)], &mut out);
        assert!(out.hits.is_empty(), "links are never followed");
        let mut v = out.not_regular.clone();
        v.sort();
        assert_eq!(v, [format!("{} (other)", d.join("fifo").display()), format!("{} (link)", d.join("link").display())], "{out:?}");
        std::fs::remove_dir_all(&d).unwrap();
        std::fs::remove_dir_all(&outside).unwrap();
    }
}
