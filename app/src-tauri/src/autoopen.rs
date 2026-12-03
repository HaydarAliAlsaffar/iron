// "Always open files like this" (F6). When a download of a listed kind finishes, Iron opens it by the same
// Open path as the Open button (downloads::open: file id, size, quarantine and swap checks). Ali's list is
// a text file in the data folder, one extension per line, like the pinch-off marker (no database change).
// File names and the list file are untrusted: only names with one plain safe extension are matched, and
// every line read back is checked against the fixed safe list again.
// shortcut: extension only, there is no content sniffing in Iron yet; upgrade with a type check if it grows one.
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const FILE: &str = "auto-open";
/// The only kinds that can ever be on the list. Nothing that runs code, no archives, no macro documents.
pub const SAFE: [&str; 10] = ["pdf", "png", "jpg", "jpeg", "gif", "webp", "heic", "txt", "mp4", "mov"];
/// Words that make a name with a second extension suspicious (x.app.pdf is refused as well as x.pdf.app).
const INNER_DENY: [&str; 23] = ["app", "exe", "bat", "cmd", "com", "scr", "js", "py", "pl", "rb", "php", "zip", "apk", "vbs", "ps1", "docm", "xlsm", "pptm", "html", "htm", "svg", "xpi", "crx"];
const MAX_LINES: usize = 32;
/// One list change at a time, so two quick presses cannot lose each other's line.
static LIST_LOCK: Mutex<()> = Mutex::new(());
static TMP_N: AtomicU64 = AtomicU64::new(0);

/// A file opened by itself always goes to one fixed Apple app, never to whatever is the default for the
/// kind (Ali's default for .txt or .mp4 could be anything). None if that app is not on this Mac.
pub fn fixed_app(ext: &str) -> Option<&'static str> {
    let path = match ext {
        "pdf" | "png" | "jpg" | "jpeg" | "gif" | "webp" | "heic" => "/System/Applications/Preview.app",
        "mp4" | "mov" => "/System/Applications/QuickTime Player.app",
        // shortcut: NSWorkspace has no "open as plain text" switch; TextEdit opens .txt as plain text by itself.
        "txt" => "/System/Applications/TextEdit.app",
        _ => return None,
    };
    #[cfg(feature = "selftest")]
    if HIDE_APPS.load(Ordering::SeqCst) {
        return None;
    }
    Path::new(path).is_dir().then_some(path)
}

/// Selftest: pretend the fixed apps are missing.
#[cfg(feature = "selftest")]
pub static HIDE_APPS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Selftest: the app the last auto-open picked, and the answers the opt-in question gets (empty means Cancel).
#[cfg(feature = "selftest")]
pub static LAST_APP: Mutex<Option<String>> = Mutex::new(None);
#[cfg(feature = "selftest")]
pub static ANSWERS: Mutex<std::collections::VecDeque<bool>> = Mutex::new(std::collections::VecDeque::new());
#[cfg(feature = "selftest")]
pub static ASKED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// At most one auto-open per tab every 10 s and three a minute in all. A page gets a download credit
/// from every key press, so without this it could open one listed file per key press.
const PER_TAB: Duration = Duration::from_secs(10);
const WINDOW: Duration = Duration::from_secs(60);
const PER_WINDOW: usize = 3;
static OPENED_LOG: Mutex<Vec<(u32, Instant)>> = Mutex::new(Vec::new());

fn allow_in(log: &mut Vec<(u32, Instant)>, tab: u32, now: Instant) -> bool {
    log.retain(|(_, at)| now.saturating_duration_since(*at) < WINDOW);
    if log.len() >= PER_WINDOW || log.iter().any(|&(t, at)| t == tab && now.saturating_duration_since(at) < PER_TAB) {
        return false;
    }
    log.push((tab, now));
    true
}

/// Should the finished file `name` from `tab` open by itself now, and with which fixed app? Uses up one
/// slot of the rate limit when it says yes. Everything else just stays in the list.
pub fn plan(dir: &Path, name: &str, tab: u32) -> Option<&'static str> {
    let ext = safe_ext(name).filter(|e| read(dir).contains(e))?;
    let app = fixed_app(&ext)?;
    allow_in(&mut OPENED_LOG.lock().unwrap_or_else(|e| e.into_inner()), tab, Instant::now()).then_some(app)
}

/// Selftest: forget the rate limit.
#[cfg(feature = "selftest")]
pub fn reset_limit() {
    OPENED_LOG.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

/// "Always open .pdf files from any site?" with Cancel as the default button. Off the main thread.
pub fn confirm(app: &tauri::AppHandle, ext: &str) -> Result<bool, String> {
    let title = format!("Always open .{ext} files from any site when they finish downloading?");
    #[cfg(feature = "selftest")]
    {
        let _ = app;
        ASKED.lock().unwrap_or_else(|e| e.into_inner()).push(title);
        return Ok(ANSWERS.lock().unwrap_or_else(|e| e.into_inner()).pop_front().unwrap_or(false));
    }
    #[cfg(all(not(feature = "selftest"), target_os = "macos"))]
    {
        let text = "Iron will open them for you as soon as they land, with no question, even if a web page started the download. Only a few safe kinds can be on this list. You can remove it in Settings.";
        crate::mac::cookies::confirm_cancel_first(app, &title, text, "Always open").map_err(|_| "The question did not show.".to_string())
    }
    #[cfg(all(not(feature = "selftest"), not(target_os = "macos")))]
    {
        let _ = (app, title);
        Err("not supported on this system yet".into())
    }
}

fn is_safe(ext: &str) -> bool {
    SAFE.contains(&ext)
}

/// The lower case extension of `name` if it is one plain safe type: a real name before it, no path, no
/// risky or code-like extension anywhere else in the name, and nothing the risky-file warning flags.
pub fn safe_ext(name: &str) -> Option<String> {
    if name.is_empty() || name.contains(['/', '\\', '\0']) || crate::downloads::risky_name(name) {
        return None;
    }
    let (stem, ext) = name.rsplit_once('.')?;
    let ext = ext.to_ascii_lowercase();
    if stem.is_empty() || !is_safe(&ext) {
        return None;
    }
    // Every dot part after the first is an extension too (x.pdf.app, x.dmg.pdf).
    let bad = stem.split('.').skip(1).any(|p| {
        let p = p.to_ascii_lowercase();
        INNER_DENY.contains(&p.as_str()) || crate::downloads::risky_name(&format!("x.{p}"))
    });
    (!bad).then_some(ext)
}

/// The saved list, only entries that are on the safe list (anything else in the file is dropped).
pub fn read(dir: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(dir.join(FILE)) else { return vec![] };
    let mut out: Vec<String> = vec![];
    for l in text.lines().take(MAX_LINES) {
        let l = l.trim().to_ascii_lowercase();
        if is_safe(&l) && !out.contains(&l) {
            out.push(l);
        }
    }
    out
}

/// Caller holds LIST_LOCK. A temp file with its own name, then a rename, so a crash never leaves half a list.
fn write(dir: &Path, list: &[String]) -> Result<(), String> {
    let tmp = dir.join(format!("{FILE}.{}.{}.tmp", std::process::id(), TMP_N.fetch_add(1, Ordering::SeqCst)));
    let r = std::fs::write(&tmp, list.join("\n")).and_then(|_| std::fs::rename(&tmp, dir.join(FILE)));
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r.map_err(|e| e.to_string())
}

/// Put the kind of file `name` on the list. Refused unless it is a safe kind.
pub fn add(dir: &Path, name: &str) -> Result<String, String> {
    let ext = safe_ext(name).ok_or("Iron only opens a few safe kinds of file by itself (pdf, images, text and video).")?;
    let _held = LIST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut list = read(dir);
    if !list.contains(&ext) {
        list.push(ext.clone());
        write(dir, &list)?;
    }
    Ok(ext)
}

pub fn remove(dir: &Path, ext: &str) -> Result<(), String> {
    let ext = ext.trim().to_ascii_lowercase();
    let _held = LIST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut list = read(dir);
    list.retain(|e| *e != ext);
    write(dir, &list)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matcher() {
        for (n, e) in [("a.pdf", "pdf"), ("X.PDF", "pdf"), ("my.report.pdf", "pdf"), ("p.JPG", "jpg"), ("m.mov", "mov"), ("a b.mp4", "mp4")] {
            assert_eq!(safe_ext(n).as_deref(), Some(e), "{n}");
        }
        for n in ["x.pdf.app", "x.app.pdf", "x.dmg.pdf", "x.pdf.dmg", "pdf", ".pdf", "", "a.csv", "a.mp3", "a.m4a", "a.webloc", "a.exe", "a.zip", "a.docm", "a.sh", "a.pkg", "a.html", "a.svg", "a.pdf ", "a/b.pdf", "a\\b.pdf", "a.pdf\0.app", "a.txt.command", "noext", "a."] {
            assert_eq!(safe_ext(n), None, "{n:?}");
        }
    }

    #[test]
    fn rate_limit_and_fixed_apps() {
        let t = Instant::now();
        let mut log = vec![];
        assert!(allow_in(&mut log, 1, t));
        assert!(!allow_in(&mut log, 1, t + Duration::from_secs(9)), "same tab inside 10 s");
        assert!(allow_in(&mut log, 2, t + Duration::from_secs(9)));
        assert!(allow_in(&mut log, 1, t + Duration::from_secs(11)));
        assert!(!allow_in(&mut log, 3, t + Duration::from_secs(12)), "a fourth in a minute");
        assert!(allow_in(&mut log, 3, t + Duration::from_secs(61)), "the first slot is free again");
        for e in SAFE {
            assert!(matches!(fixed_app(e), Some(a) if a.starts_with("/System/Applications/")) || !Path::new("/System/Applications").is_dir(), "{e}");
        }
        assert_eq!(fixed_app("csv"), None);
        assert_eq!(fixed_app("app"), None);
    }

    #[test]
    fn list_round_trip_and_bad_file() {
        let d = std::env::temp_dir().join(format!("iron-autoopen-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        assert!(read(&d).is_empty());
        assert_eq!(add(&d, "a.PDF").as_deref(), Ok("pdf"));
        add(&d, "b.pdf").unwrap();
        assert_eq!(read(&d), ["pdf"]);
        assert!(read(&d).contains(&"pdf".to_string()));
        assert!(add(&d, "a.dmg").is_err() && add(&d, "a.pdf.app").is_err() && add(&d, "a").is_err());
        // A hand-edited file cannot add an unsafe kind, and an oversized one is cut.
        std::fs::write(d.join(FILE), format!("pdf\napp\nexe\n PNG \n{}", "sh\n".repeat(5000))).unwrap();
        assert_eq!(read(&d), ["pdf", "png"]);
        remove(&d, "PDF").unwrap();
        assert_eq!(read(&d), ["png"]);
        assert!(std::fs::read_dir(&d).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".tmp")));
        let _ = std::fs::remove_dir_all(&d);
    }
}
