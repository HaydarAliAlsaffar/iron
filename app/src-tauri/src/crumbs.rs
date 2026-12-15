// Breadcrumbs: short lines saying which step ran, for finding where something stopped (first used
// by Import from Brave). Written to stderr and to ~/Library/Logs/Iron/iron.log (folder 0700, file
// 0600, never through a symlink, about 1 MB kept: past that it becomes iron.log.1 and a new file
// starts). Callers pass fixed text, counts and error kinds only: never a cookie, a password, page
// text or a full path.
// Callers only queue the line: one background thread does all the writing, so a slow disk or an
// odd log file never blocks the menu (main) thread.
use std::io::Write;
use std::path::PathBuf;
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::OnceLock;

const CAP: u64 = 1024 * 1024;
static QUEUE: OnceLock<SyncSender<String>> = OnceLock::new();

fn file() -> Option<PathBuf> {
    // Unit tests write to stderr only.
    if cfg!(test) {
        return None;
    }
    // The selftest build writes next to its temp data, never into Ali's real log.
    #[cfg(feature = "selftest")]
    if std::env::args().any(|a| a == "--selftest" || a == "--probe" || a == "--crash-probe") {
        return Some(std::env::temp_dir().join(format!("iron-selftest-{}.log", std::process::id())));
    }
    #[cfg(unix)]
    let dir = {
        let home = crate::plat::home_os()?;
        let dir = PathBuf::from(home).join("Library/Logs/Iron");
        use std::os::unix::fs::DirBuilderExt;
        let _ = std::fs::DirBuilder::new().mode(0o700).create(&dir);
        dir
    };
    // Windows: %LOCALAPPDATA%\Iron\Logs. The user profile is private to the user by default.
    #[cfg(windows)]
    let dir = {
        let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Iron").join("Logs");
        let _ = std::fs::create_dir_all(&dir);
        dir
    };
    // A symlinked log folder is not used.
    std::fs::symlink_metadata(&dir).ok().filter(|m| m.is_dir())?;
    Some(dir.join("iron.log"))
}

/// Control characters removed, at most 300 characters.
fn clean(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(300).collect()
}

/// One line: "<unix seconds> <area>: <msg>", queued for the writer thread. Never blocks.
pub fn note(area: &str, msg: &str) {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
    let line = format!("{secs:.3} {}: {}\n", clean(area), clean(msg));
    let q = QUEUE.get_or_init(|| {
        let (tx, rx) = sync_channel::<String>(1024);
        let _ = std::thread::Builder::new().name("iron-crumbs".into()).spawn(move || {
            for line in rx {
                write_line(&line);
            }
        });
        tx
    });
    // shortcut: a full queue (writer stuck) drops the line, and lines still queued at exit are lost.
    let _ = q.try_send(line);
}

/// stderr, then the log file when it is a plain file.
fn write_line(line: &str) {
    eprint!("{line}");
    let Some(path) = file() else { return };
    if std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && m.len() > CAP) {
        let _ = std::fs::rename(&path, path.with_extension("log.1"));
    }
    // O_NOFOLLOW | O_NONBLOCK (0x0100 | 0x0004 on macOS): no writing through a planted symlink, and a
    // FIFO at the log path cannot hang the open. Then fstat: anything but a regular file is skipped.
    #[cfg(unix)]
    let Ok(mut f) = ({
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().create(true).append(true).mode(0o600).custom_flags(0x0104).open(&path)
    }) else { return };
    // Windows: FILE_FLAG_OPEN_REPARSE_POINT (0x0020_0000) opens a planted link itself, never its
    // target; the fstat below then skips it (not a regular file).
    #[cfg(windows)]
    let Ok(mut f) = ({
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().create(true).append(true).custom_flags(0x0020_0000).open(&path)
    }) else { return };
    if f.metadata().is_ok_and(|m| m.file_type().is_file()) {
        let _ = f.write_all(line.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn lines_are_clean() {
        assert_eq!(super::clean("a\nb\u{1b}[2Jc"), "ab[2Jc");
        assert_eq!(super::clean(&"x".repeat(500)).len(), 300);
    }
}
