// User scripts and user CSS (Phase 7 item 3, Mac). Files in `<data dir>/userscripts/` are code that runs
// on Ali's sites, so every file is untrusted input until it passes the checks below. This module reads
// the folder and builds the two script texts; mac/blocker.rs puts them in the tabs.
//   example.com.js       runs in Iron's own world "iron-user" (it sees the page's DOM, not its JavaScript)
//   example.com.page.js  runs in the page's world (for code that must touch the page's own objects)
//   example.com.css      added as a constructed style sheet (a strict page CSP does not block it)
// A file covers its site and every subdomain. The script decides at run time from `location.hostname`,
// so redirects and Back/Forward run the right files. With no files there is no script at all.
use std::collections::BTreeMap;
use std::ffi::CString;
use std::fs::File;
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use tauri::AppHandle;

use crate::filters::normalize_host;

pub const FOLDER: &str = "userscripts";
/// The most bytes one file may have.
const MAX_FILE: u64 = 256 * 1024;
/// The most files read, and the most bytes of all files together (the script holds every body, and
/// every page parses it).
const MAX_FILES: usize = 200;
const MAX_TOTAL: usize = 2 * 1024 * 1024;
/// The most folder entries looked at (a folder with a million names must not stall the reload).
const MAX_ENTRIES: usize = 1000;
/// Parent steps at run time.
const MAX_STEPS: u32 = 10;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Kind {
    Css,
    Js,
    Page,
}

/// What a read of the folder gives: the two script texts (None when that world has no file), how many
/// files were taken, and why each other file was skipped.
#[derive(Default, Debug, PartialEq)]
pub struct Loaded {
    pub own: Option<String>,
    /// One script per `.page.js` file, parent sites first.
    pub page: Vec<String>,
    pub files: usize,
    pub skipped: Vec<String>,
}

/// `example.com.page.js` to ("example.com", Page), and so on. The site must be a plain host name that
/// is not a bare public suffix (`com`, `co.uk`) and, if it looks like an IPv4 address, is one.
fn parse_name(name: &str) -> Result<(String, Kind), &'static str> {
    let (stem, kind) = if let Some(s) = name.strip_suffix(".page.js") {
        (s, Kind::Page)
    } else if let Some(s) = name.strip_suffix(".js") {
        (s, Kind::Js)
    } else if let Some(s) = name.strip_suffix(".css") {
        (s, Kind::Css)
    } else {
        return Err("not a .js, .page.js or .css file");
    };
    if stem.ends_with('.') {
        return Err("not a site name");
    }
    let host = normalize_host(stem).ok_or("not a site name")?;
    let numeric = host.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    if host.starts_with('[') || (numeric && host.parse::<std::net::Ipv4Addr>().is_ok()) {
        return Ok((host, kind)); // an address covers only itself
    }
    if numeric {
        return Err("not a site name");
    }
    if psl::suffix_str(&host).is_none_or(|s| s == host) {
        return Err("a bare public suffix covers too much");
    }
    Ok((host, kind))
}

/// One file's text, or why not. `fd` is the folder we checked; the file is opened relative to it
/// (no path is looked up again), without following a link and without waiting on a pipe, then the
/// open file itself is judged, so nothing can change between the check and the read.
fn read_file(dirfd: &File, name: &str) -> Result<String, &'static str> {
    let c = CString::new(name).map_err(|_| "not a site name")?;
    #[cfg(feature = "selftest")]
    let by_path = control("pathread").then(|| PATH_DIR.lock().unwrap_or_else(|e| e.into_inner()).clone()).flatten();
    #[cfg(not(feature = "selftest"))]
    let by_path: Option<PathBuf> = None;
    let mut f = match by_path {
        Some(dir) => std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(dir.join(name)).map_err(|_| "could not be opened (a link?)")?,
        None => {
            // SAFETY: dirfd is an open descriptor for the call; c is a valid C string.
            let fd = unsafe { libc::openat(dirfd.as_raw_fd(), c.as_ptr(), libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC) };
            if fd < 0 {
                return Err("could not be opened (a link?)");
            }
            // SAFETY: fd was just returned by openat and nothing else owns it.
            unsafe { File::from_raw_fd(fd) }
        }
    };
    let m = f.metadata().map_err(|_| "could not be read")?;
    // SAFETY: geteuid takes no arguments and cannot fail.
    if !m.is_file() || m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o022 != 0 {
        return Err("not a regular file you own, or others can write it");
    }
    if m.len() > MAX_FILE {
        return Err("bigger than 256 KB");
    }
    let mut bytes = Vec::new();
    f.by_ref().take(MAX_FILE + 1).read_to_end(&mut bytes).map_err(|_| "could not be read")?;
    if bytes.len() as u64 > MAX_FILE {
        return Err("bigger than 256 KB");
    }
    let text = String::from_utf8(bytes).map_err(|_| "not UTF-8 text")?;
    Ok(text.strip_prefix('\u{feff}').unwrap_or(&text).to_string())
}

/// Open the folder without following a link and judge the open descriptor: a folder, ours, and not
/// writable by anyone else (whoever can write there can run code on Ali's sites). Ok(None) when it
/// does not exist. Listing and every file open then go through this descriptor.
fn open_checked(dir: &Path) -> Result<Option<File>, &'static str> {
    let c = CString::new(dir.as_os_str().as_bytes()).map_err(|_| "the folder name is not usable")?;
    // SAFETY: c is a valid C string for the call.
    let fd = unsafe { libc::open(c.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
    if fd < 0 {
        return match std::io::Error::last_os_error().kind() {
            std::io::ErrorKind::NotFound => Ok(None),
            _ => Err("the folder is a link, not a folder, or could not be opened"),
        };
    }
    // SAFETY: fd was just returned by open and nothing else owns it.
    let f = unsafe { File::from_raw_fd(fd) };
    let m = f.metadata().map_err(|_| "the folder could not be read")?;
    // SAFETY: geteuid takes no arguments and cannot fail.
    if m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o022 != 0 {
        return Err("the folder is not yours, or others can write it");
    }
    Ok(Some(f))
}

/// The names in the opened folder (at most MAX_ENTRIES looked at; non-UTF-8 and dot names left out).
fn list(f: &File, dir: &Path) -> Result<Vec<String>, &'static str> {
    #[cfg(feature = "selftest")]
    if control("pathread") {
        *PATH_DIR.lock().unwrap_or_else(|e| e.into_inner()) = Some(dir.to_path_buf());
        let rd = std::fs::read_dir(dir).map_err(|_| "the folder could not be listed")?;
        return Ok(rd.take(MAX_ENTRIES).flatten().filter_map(|e| e.file_name().into_string().ok()).filter(|n| !n.starts_with('.')).collect());
    }
    let _ = dir;
    // SAFETY: dup gives the directory stream its own descriptor (closedir closes it); f stays open.
    let d = unsafe { libc::fdopendir(libc::dup(f.as_raw_fd())) };
    if d.is_null() {
        return Err("the folder could not be listed");
    }
    let mut out = vec![];
    let mut seen = 0;
    loop {
        // SAFETY: d is a live directory stream; readdir returns null at the end.
        let e = unsafe { libc::readdir(d) };
        if e.is_null() || seen >= MAX_ENTRIES {
            break;
        }
        seen += 1;
        // SAFETY: d_name is a NUL-terminated name inside the entry readdir returned.
        let name = unsafe { std::ffi::CStr::from_ptr((*e).d_name.as_ptr()) };
        if let Ok(n) = name.to_str() {
            if !n.starts_with('.') {
                out.push(n.to_string());
            }
        }
    }
    // SAFETY: d came from fdopendir and is closed once.
    unsafe { libc::closedir(d) };
    Ok(out)
}

/// Selftest: runs right after the folder is opened and judged (a swap here must change nothing),
/// and the folder path the `pathread` control re-reads.
#[cfg(feature = "selftest")]
pub static AFTER_OPEN: std::sync::Mutex<Option<Box<dyn Fn() + Send>>> = std::sync::Mutex::new(None);
#[cfg(feature = "selftest")]
static PATH_DIR: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

#[cfg(feature = "selftest")]
fn control(name: &str) -> bool {
    std::env::var("IRON_USER_CONTROL").is_ok_and(|v| v == name)
}

/// Read the folder. A bad file is skipped with a reason, never a failure of the rest.
pub fn load(dir: &Path) -> Loaded {
    let mut out = Loaded::default();
    let folder = match open_checked(dir) {
        Ok(Some(f)) => f,
        Ok(None) => return out,
        Err(why) => {
            out.skipped.push(format!("everything: {why}"));
            return out;
        }
    };
    #[cfg(feature = "selftest")]
    if let Some(f) = AFTER_OPEN.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        f();
    }
    let Ok(mut names) = list(&folder, dir) else {
        out.skipped.push("everything: the folder could not be listed".into());
        return out;
    };
    // Sorted, so which of two files for the same site wins does not depend on the disk.
    names.sort();
    let mut files: BTreeMap<(Kind, String), String> = BTreeMap::new();
    let mut total = 0;
    for name in names {
        let shown: String = name.chars().filter(|c| !c.is_control()).take(80).collect();
        let step = (|| {
            let (host, kind) = parse_name(&name)?;
            if files.len() >= MAX_FILES {
                return Err("more than 200 files");
            }
            if files.contains_key(&(kind, host.clone())) {
                return Err("another file already covers this site");
            }
            let text = read_file(&folder, &name)?;
            if total + text.len() > MAX_TOTAL {
                return Err("all files together would pass 2 MB");
            }
            total += text.len();
            files.insert((kind, host), text);
            Ok(())
        })();
        if let Err(why) = step {
            out.skipped.push(format!("{shown}: {why}"));
        }
    }
    out.files = files.len();
    (out.own, out.page) = scripts(&files);
    out
}

// The JavaScript every script starts with: the host and the sites that could cover it, parent first.
// An address covers only itself. A bare suffix never has a file (`load` refused it), so the walk up
// needs no suffix list. `Object.prototype` names cannot match (hasOwnProperty).
// The selftest build can take the host from the path (`/h/<host>/...`): the test pages are served by
// 127.0.0.1 and `localhost` only (a name like a.localhost fails App Transport Security over http).
#[cfg(feature = "selftest")]
const HOST_JS: &str = r#"var h=((/^\/h\/([^\/]+)\//.exec(location.pathname)||[])[1]||location.hostname).toLowerCase();"#;
#[cfg(not(feature = "selftest"))]
const HOST_JS: &str = "var h=location.hostname.toLowerCase();";

fn walk() -> String {
    format!(
        "{HOST_JS}if(h.slice(-1)===\".\")h=h.slice(0,-1);var c=[h];\
         if(!/^[0-9.]+$/.test(h)&&h.indexOf(\":\")<0){{var p=h;for(var i=0;i<{MAX_STEPS};i++){{var d=p.indexOf(\".\");if(d<0)break;p=p.slice(d+1);c.push(p)}}}}\
         c.reverse();var o=Object.prototype.hasOwnProperty;"
    )
}

/// The first statement of a page-world script: stop (throw) unless the page's host is `host` or a
/// site below it. It leaves no global behind.
fn guard(host: &str) -> String {
    #[cfg(feature = "selftest")]
    if control("noguard") {
        return String::new();
    }
    format!("if(!(function(){{{}return c.indexOf({})>=0}})())throw 0;", walk(), json(host))
}

fn json(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

/// The two script texts. Only text that comes from a file goes inside a JSON string (own world) or a
/// function body (page world, where a strict CSP forbids building code from text; a syntax error in
/// one file there stops the page-world script as a whole).
fn scripts(files: &BTreeMap<(Kind, String), String>) -> (Option<String>, Vec<String>) {
    let map = |kind: Kind, f: &dyn Fn(&str) -> String| -> String {
        files.iter().filter(|((k, _), _)| *k == kind).map(|((_, h), t)| format!("{}:{}", json(h), f(t))).collect::<Vec<_>>().join(",")
    };
    let own = (files.keys().any(|(k, _)| *k != Kind::Page)).then(|| {
        format!(
            "(function(){{var C={{{}}},J={{{}}};{walk}\
             for(var k=0;k<c.length;k++)if(o.call(C,c[k]))try{{var s=new CSSStyleSheet();s.replaceSync(C[c[k]]);document.adoptedStyleSheets=Array.from(document.adoptedStyleSheets).concat(s)}}catch(e){{}}\
             for(var k=0;k<c.length;k++)if(o.call(J,c[k]))try{{(new Function(J[c[k]]))()}}catch(e){{}}}})();",
            map(Kind::Css, &|t| json(t)),
            map(Kind::Js, &|t| json(t)),
            walk = walk(),
        )
    });
    // One script per file, each with its own host check as its first statement, at the top level: the
    // body can only run after the check passed, whatever the body contains (a `}` in it cannot reach
    // code before the check), and a syntax error stops only that file. Fewer labels first, so a parent
    // site runs before its child.
    let mut pages: Vec<(&String, &String)> = files.iter().filter(|((k, _), _)| *k == Kind::Page).map(|((_, h), t)| (h, t)).collect();
    pages.sort_by_key(|(h, _)| (h.matches('.').count(), (*h).clone()));
    let page = pages.into_iter().map(|(h, t)| format!("{}\n(function(){{{t}\n}})();", guard(h))).collect();
    (own, page)
}

/// The folder for this profile.
pub fn dir(data: &Path) -> PathBuf {
    data.join(FOLDER)
}

static DIR: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

/// Read the folder and give the tabs the scripts. Call before any tab exists. Nothing is read in a
/// hidden run (the selftest sets its own folder with `set_dir`).
pub fn start(app: &AppHandle, data: &Path) {
    *DIR.lock().unwrap_or_else(|e| e.into_inner()) = Some(dir(data));
    reload(app);
}

/// Read the folder again (Reload User Scripts). Open pages change on their next load. Reads on the
/// calling thread (a few small files); the tabs change on the main thread.
pub fn reload(app: &AppHandle) {
    let Some(folder) = DIR.lock().unwrap_or_else(|e| e.into_inner()).clone() else { return };
    let loaded = load(&folder);
    for s in &loaded.skipped {
        crate::crumbs::note("userscripts", &format!("skipped {s}"));
    }
    if loaded.files > 0 {
        crate::crumbs::note("userscripts", &format!("{} files loaded", loaded.files));
    }
    let (own, page) = (loaded.own, loaded.page);
    let _ = app.run_on_main_thread(move || crate::mac::blocker::set_user(own, page));
}

/// Open the folder in Finder, making it first (owner only) if it is not there.
pub fn open_folder() {
    let Some(folder) = DIR.lock().unwrap_or_else(|e| e.into_inner()).clone() else { return };
    {
        use std::os::unix::fs::DirBuilderExt;
        let _ = std::fs::DirBuilder::new().mode(0o700).create(&folder);
    }
    let _ = std::process::Command::new("/usr/bin/open").arg(&folder).spawn();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("iron-us-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
        d
    }

    #[test]
    fn names() {
        assert_eq!(parse_name("example.com.js"), Ok(("example.com".into(), Kind::Js)));
        assert_eq!(parse_name("Example.COM.page.js"), Ok(("example.com".into(), Kind::Page)));
        assert_eq!(parse_name("a.example.co.uk.css"), Ok(("a.example.co.uk".into(), Kind::Css)));
        assert_eq!(parse_name("127.0.0.1.js"), Ok(("127.0.0.1".into(), Kind::Js)));
        assert_eq!(parse_name("a.localhost.js").map(|x| x.1), Ok(Kind::Js));
        for bad in ["com.js", "co.uk.js", "github.io.js", "localhost.js", "123.js", "0.0.1.js", "example.com.txt", "example.com", ".js", "a b.js", "a/b.js", "x\".js", "example.com..js", "example.com 2.js", "a_b.com.js", "</script>.js", "e\u{202e}.com.js"] {
            assert!(parse_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn empty_or_missing_folder_gives_nothing() {
        let d = tmp("empty");
        assert_eq!(load(&d), Loaded::default());
        assert_eq!(load(&d.join("none")), Loaded::default());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn rules_for_files() {
        let d = tmp("rules");
        let w = |n: &str, t: &[u8]| std::fs::write(d.join(n), t).unwrap();
        w("a.test.js", b"1");
        w("a.test.css", b"p{}");
        w("b.test.page.js", b"3");
        w("com.js", b"x");
        w("big.test.js", &vec![b'a'; 256 * 1024 + 1]);
        w("ok.test.js", &vec![b'a'; 256 * 1024]);
        w("bad.test.js", &[0xff, 0xfe]);
        w("note.txt", b"x");
        w(".hidden.test.js", b"x");
        std::os::unix::fs::symlink("/etc/hosts", d.join("link.test.js")).unwrap();
        std::fs::create_dir(d.join("dir.test.js")).unwrap();
        std::fs::write(d.join("loose.test.js"), b"x").unwrap();
        std::fs::set_permissions(d.join("loose.test.js"), std::fs::Permissions::from_mode(0o666)).unwrap();
        let l = load(&d);
        let why = |n: &str| l.skipped.iter().find(|s| s.starts_with(n)).cloned().unwrap_or_default();
        assert_eq!(l.files, 4, "{:?}", l.skipped); // a.test.js, a.test.css, b.test.page.js, ok.test.js
        assert!(why("com.js").contains("public suffix") && why("big.test.js").contains("256 KB") && why("bad.test.js").contains("UTF-8"));
        assert!(why("note.txt").contains(".css") && why("link.test.js").contains("link") && why("dir.test.js").contains("regular file"));
        assert!(why("loose.test.js").contains("others can write"));
        assert!(!l.skipped.iter().any(|s| s.starts_with(".hidden")));
        assert!(l.own.is_some() && l.page.len() == 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn caps_on_count_and_total() {
        let d = tmp("caps");
        for i in 0..210 {
            std::fs::write(d.join(format!("s{i}.test.js")), b"1").unwrap();
        }
        let l = load(&d);
        assert_eq!((l.files, l.skipped.len()), (200, 10));
        let _ = std::fs::remove_dir_all(&d);
        let d = tmp("total");
        for i in 0..10 {
            std::fs::write(d.join(format!("t{i}.test.js")), vec![b'a'; 256 * 1024]).unwrap();
        }
        let l = load(&d);
        assert_eq!((l.files, l.skipped.len()), (8, 2)); // 8 x 256 KB is exactly 2 MB
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_folder_others_can_write_is_refused_whole() {
        let d = tmp("open");
        std::fs::write(d.join("a.test.js"), b"1").unwrap();
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o777)).unwrap();
        let l = load(&d);
        assert_eq!((l.files, l.own.is_none()), (0, true));
        assert!(l.skipped[0].contains("others can write"));
        let link = d.with_extension("link");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&d, &link).unwrap();
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(load(&link).skipped[0].contains("link"), "a linked folder is refused");
        let _ = std::fs::remove_file(&link);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn script_text_keeps_hostile_bodies_inside_strings() {
        let mut f = BTreeMap::new();
        f.insert((Kind::Js, "a.test".to_string()), "\"});alert(1);//\u{2028}</script>".to_string());
        f.insert((Kind::Css, "a.test".to_string()), "p{content:'\"'}".to_string());
        let (own, page) = scripts(&f);
        let own = own.unwrap();
        assert!(page.is_empty());
        assert!(own.contains(r#"{"a.test":"\"});alert(1);//"#), "{own}");
        assert!(own.starts_with("(function(){var C={\"a.test\":\"p{content:'\\\"'}\"},J={"));
        f.clear();
        assert_eq!(scripts(&f), (None, vec![]));
        f.insert((Kind::Page, "b.test".to_string()), "x();".to_string());
        let (own, page) = scripts(&f);
        assert!(own.is_none() && page.len() == 1 && page[0].contains("(function(){x();\n})();"));
        // A body that closes the wrapper still sits after the guard's throw, in its own script.
        f.insert((Kind::Page, "a.test".to_string()), "}); evil(); (function(){".to_string());
        f.insert((Kind::Page, "x.a.test".to_string()), "y();".to_string());
        let (_, page) = scripts(&f);
        assert_eq!(page.len(), 3);
        assert!(page[0].find("throw 0;").unwrap() < page[0].find("evil()").unwrap(), "guard first");
        assert!(page[0].contains("\"a.test\"") && page[1].contains("\"b.test\"") && page[2].contains("\"x.a.test\""), "fewer labels first, then by name: {page:?}");
    }
}
