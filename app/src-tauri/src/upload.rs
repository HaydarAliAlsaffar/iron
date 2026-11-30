//! upload_file's local side: the folders Ali approved for uploads (Agent > Upload Folders; only his
//! own menu clicks add or remove one), and opening a file Claude names inside one of them.
//!
//! The path comes from Claude, which reads hostile pages, so it is untrusted. It is checked as text
//! first (absolute, no `.` or `..` parts, under an approved folder by whole parts). It is never
//! resolved. The approved folder is opened once (O_DIRECTORY, O_NOFOLLOW) and must be the folder Ali
//! picked: fstat on that open folder gives the device and inode saved when he added it. Then the
//! path is walked from that open folder one part at a time with openat and O_NOFOLLOW: folders in
//! the middle, a regular file at the end. A symlink anywhere, a missing part or the wrong kind gives
//! the same answer. The bytes are hashed and read from that one open file, so nothing swapped in
//! after the checks (a folder or a symlink) can change what is read.

use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use tauri::{AppHandle, Manager};

/// The largest file upload_file sends.
pub const MAX_BYTES: u64 = 200 * 1024 * 1024;
/// The longest path Claude may name.
pub const MAX_PATH: usize = 4096;
/// The data volume's own path to everything (macOS firmlinks). Folders are saved by their usual path.
const DATA_VOL: &str = "/System/Volumes/Data";

pub const NO_FOLDERS: &str = "The user has not approved any upload folders (Agent > Upload Folders).";
pub const OUTSIDE: &str = "No such file inside a folder the user approved for uploads.";
pub const DOTS: &str = "The path must not have . or .. parts.";
pub const TOO_BIG: &str = "That file is larger than 200 MB.";
pub const CANT_READ: &str = "Iron could not open that file.";
pub const NOT_ABSOLUTE: &str = "The path must be a full path starting with /.";
pub const CHANGED: &str = "The file changed after the user was asked, so Iron did not upload it.";
pub const TOO_BROAD: &str = "That folder is too broad (the home folder, a folder above it, a disk or Iron's own data).";
pub const ON_DATA_VOL: &str = "Pick the folder by its usual path, not through /System/Volumes/Data.";

/// Rows in the `permissions` table: origin "iron:upload:<dev>:<ino>:<folder>", never a site's origin.
const KIND: &str = "agent_upload";
const PREFIX: &str = "iron:upload:";

/// A folder Ali added: its resolved path, and the device and inode it had then.
#[derive(Clone, Debug, PartialEq)]
pub struct Saved {
    pub dir: PathBuf,
    pub dev: u64,
    pub ino: u64,
}

fn origin_of(s: &Saved) -> String {
    format!("{PREFIX}{}:{}:{}", s.dev, s.ino, s.dir.to_string_lossy())
}

fn parse_origin(o: &str) -> Option<Saved> {
    let (dev, rest) = o.strip_prefix(PREFIX)?.split_once(':')?;
    let (ino, dir) = rest.split_once(':')?;
    Some(Saved { dir: PathBuf::from(dir), dev: dev.parse().ok()?, ino: ino.parse().ok()? }).filter(|s| s.dir.is_absolute())
}

/// A file opened for upload, checked.
pub struct Checked {
    pub file: File,
    /// The file's own name (no folders), for the question and the log.
    pub name: String,
    /// Where it is, resolved (for the bar only; never logged).
    pub path: PathBuf,
    pub size: u64,
    /// Last change, in ms since 1970 (the page's File.lastModified).
    pub modified_ms: i64,
}

/// The folders as saved (an older row without a device and inode is ignored).
pub fn saved(app: &AppHandle) -> Vec<Saved> {
    let db = app.state::<crate::db::Db>();
    db.run(|c| {
        let mut st = c.prepare("SELECT origin FROM permissions WHERE kind = ?1 AND decision = 'on' ORDER BY origin")?;
        let rows = st.query_map([KIND], |r| r.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<Vec<String>>>()
    })
    .unwrap_or_default()
    .iter()
    .filter_map(|o| parse_origin(o))
    .collect()
}

/// The approved folders' paths (the menu shows them).
pub fn folders(app: &AppHandle) -> Vec<PathBuf> {
    saved(app).into_iter().map(|s| s.dir).collect()
}

/// The folders an upload may use: not too broad by their saved path. Whether each is still the folder
/// Ali picked is checked on the open folder itself (`open`).
pub fn roots(app: &AppHandle) -> Vec<Saved> {
    let (home, data) = (home(), data_root(app));
    saved(app).into_iter().filter(|s| !broad(&s.dir, home.as_deref(), &data) && !s.dir.starts_with(DATA_VOL)).collect()
}

/// The device and inode of `p` (a folder, not followed if it is a symlink), as `add` saves them.
pub fn folder_id(p: &Path) -> Option<Saved> {
    dev_ino(p).map(|(dev, ino)| Saved { dir: p.to_path_buf(), dev, ino })
}

#[cfg(unix)]
fn dev_ino(p: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(p).ok().filter(|m| m.is_dir()).map(|m| (m.dev(), m.ino()))
}

#[cfg(not(unix))]
fn dev_ino(_: &Path) -> Option<(u64, u64)> {
    None // shortcut: upload_file is Mac only; Windows needs its own folder identity
}

/// Iron's data root (every profile's data is under it), resolved.
pub fn data_root(app: &AppHandle) -> PathBuf {
    let raw = crate::profiles::running().map(|r| r.root.clone()).unwrap_or_else(|| app.state::<crate::db::DataDir>().0.clone());
    std::fs::canonicalize(&raw).unwrap_or(raw)
}

/// Add a folder Ali picked. It is resolved first; a folder that is too broad is refused.
pub fn add(app: &AppHandle, picked: &Path) -> Result<PathBuf, &'static str> {
    let dir = std::fs::canonicalize(picked).map_err(|_| CANT_READ)?;
    if dir.starts_with(DATA_VOL) {
        return Err(ON_DATA_VOL);
    }
    let (dev, ino) = dev_ino(&dir).ok_or(CANT_READ)?;
    if broad(&dir, home().as_deref(), &data_root(app)) {
        return Err(TOO_BROAD);
    }
    // One row per path: adding it again saves the folder that is there now.
    remove(app, &dir);
    let origin = origin_of(&Saved { dir: dir.clone(), dev, ino });
    let db = app.state::<crate::db::Db>();
    db.run(|c| {
        c.execute(
            "INSERT INTO permissions (origin, kind, decision, updated_ms) VALUES (?1, ?2, 'on', ?3)
             ON CONFLICT (origin, kind) DO UPDATE SET decision = 'on', updated_ms = excluded.updated_ms",
            rusqlite::params![origin, KIND, crate::db::now_ms()],
        )
    })
    .map_err(|_| CANT_READ)?;
    Ok(dir)
}

/// Remove an approved folder (Ali's click on it in the menu).
pub fn remove(app: &AppHandle, dir: &Path) {
    let db = app.state::<crate::db::Db>();
    for s in saved(app).into_iter().filter(|s| s.dir == dir) {
        let _ = db.run(|c| c.execute("DELETE FROM permissions WHERE origin = ?1 AND kind = ?2", rusqlite::params![origin_of(&s), KIND]));
    }
}

/// A folder or file as Ali reads it: the home folder as ~.
pub fn shown(dir: &Path) -> String {
    match home().and_then(|h| dir.strip_prefix(&h).ok().map(Path::to_path_buf)) {
        Some(rest) => format!("~/{}", rest.to_string_lossy()),
        None => dir.to_string_lossy().into_owned(),
    }
}

/// `text` cut in the middle to at most `max` characters, keeping the file name (and its extension).
pub fn short_path(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let name = text.rsplit('/').next().unwrap_or(text);
    let name = short_name(name, max.saturating_sub(8).max(8));
    let head: String = text.chars().take(max.saturating_sub(name.chars().count() + 2)).collect();
    format!("{head}\u{2026}/{name}")
}

/// A file name cut to `max` characters, keeping a short extension.
fn short_name(name: &str, max: usize) -> String {
    if name.chars().count() <= max {
        return name.to_string();
    }
    let ext = name.rsplit_once('.').map(|(_, e)| e).filter(|e| !e.is_empty() && e.chars().count() <= 8).unwrap_or("");
    let keep = max.saturating_sub(ext.chars().count() + 2).max(1);
    let stem: String = name.chars().take(keep).collect();
    if ext.is_empty() { format!("{stem}\u{2026}") } else { format!("{stem}\u{2026}.{ext}") }
}

/// A size as people read it: bytes, KB or MB.
pub fn size_text(n: u64) -> String {
    match n {
        0..1024 => format!("{n} bytes"),
        1024..1_048_576 => format!("{:.1} KB", n as f64 / 1024.0),
        _ => format!("{:.1} MB", n as f64 / 1_048_576.0),
    }
}

/// Agent > Upload Folders clicks. Only Ali's clicks reach here (no tool or command can).
#[cfg(target_os = "macos")]
pub fn on_menu(app: &AppHandle, id: &str) {
    if id == crate::menu::UPLOAD_ADD {
        let at = home().unwrap_or_else(|| PathBuf::from("/"));
        let Some(picked) = crate::mac::cookies::choose_folder(app, &at, "Choose a folder Claude may upload files from. Iron still asks you before each upload.") else { return };
        match add(app, &picked) {
            Ok(_) => crate::agent_tools::note("added an upload folder", "", ""),
            Err(why) => drop(crate::mac::cookies::alert(app, "Iron cannot use that folder", why, &[])),
        }
    } else if let Some(dir) = id.strip_prefix(crate::menu::UPLOAD_REMOVE) {
        // Only a folder still on the list: the id came from the menu, which may be older than the list.
        if let Some(dir) = folders(app).into_iter().find(|f| f.as_os_str() == dir) {
            remove(app, &dir);
            crate::agent_tools::note("removed an upload folder", "", "");
        }
    }
    crate::menu::sync_uploads(app);
}

/// The resolved home folder, None if it cannot be found (then every folder counts as broad).
fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").and_then(|h| std::fs::canonicalize(h).ok())
}

/// Too broad to approve: /, the home folder or a folder above it (also by the data volume's path),
/// /Volumes and each disk in it, and Iron's own data folder, anything above it or inside it. Pure.
pub fn broad(dir: &Path, home: Option<&Path>, data: &Path) -> bool {
    let Some(home) = home else { return true };
    let on_data = Path::new(DATA_VOL).join(home.strip_prefix("/").unwrap_or(home));
    let volumes = Path::new("/Volumes");
    dir == Path::new("/")
        || home.starts_with(dir)
        || on_data.starts_with(dir)
        || data.starts_with(dir)
        || dir.starts_with(data)
        || (dir.starts_with(volumes) && dir.components().count() <= 3)
}

/// The checks a selftest control may switch off: the text check (`.`, `..`) and O_NOFOLLOW.
#[derive(Clone, Copy)]
pub struct Strict {
    pub text: bool,
    pub nofollow: bool,
}

pub const STRICT: Strict = Strict { text: true, nofollow: true };

/// Open `path` for upload if it is a regular file of at most `max` bytes inside one of `roots`, and
/// not in Iron's data root (`data`). The answers before the walk depend on the text only; the walk
/// gives one answer for a symlink, a missing part or the wrong kind.
pub fn open(path: &str, roots: &[Saved], data: &Path, max: u64, strict: Strict) -> Result<Checked, &'static str> {
    if roots.is_empty() {
        return Err(NO_FOLDERS);
    }
    if path.len() > MAX_PATH || path.contains('\0') {
        return Err(OUTSIDE);
    }
    if !path.starts_with('/') {
        return Err(NOT_ABSOLUTE);
    }
    if strict.text && path.split('/').any(|p| p == "." || p == "..") {
        return Err(DOTS);
    }
    let p = Path::new(path);
    for s in roots {
        let Ok(rel) = p.strip_prefix(&s.dir) else { continue };
        // Not the folder itself, and never Iron's own data (a folder above or in it is never used).
        if rel.as_os_str().is_empty() || data.starts_with(&s.dir) || s.dir.starts_with(data) {
            continue;
        }
        let Some(root) = open_root(s) else { continue };
        let (file, meta) = walk(&root, rel, max, strict)?;
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).filter(|n| !n.is_empty()).ok_or(OUTSIDE)?;
        let modified_ms = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as i64);
        return Ok(Checked { file, name, path: p.to_path_buf(), size: meta.len(), modified_ms });
    }
    Err(OUTSIDE)
}

/// The approved folder, opened once, if it is still the folder Ali picked (fstat on the open folder).
fn open_root(s: &Saved) -> Option<File> {
    let f = open_at(None, s.dir.as_os_str(), O_DIR, true)?;
    let m = f.metadata().ok()?;
    (m.is_dir() && id_of(&m) == (s.dev, s.ino)).then_some(f)
}

/// Walk `rel` from the open folder `root`: each middle part a folder, the last a regular file of at
/// most `max` bytes, none of them a symlink (unless a selftest control lets it follow).
fn walk(root: &File, rel: &Path, max: u64, strict: Strict) -> Result<(File, std::fs::Metadata), &'static str> {
    let parts: Vec<&std::ffi::OsStr> = rel.iter().collect();
    let (last, middle) = parts.split_last().ok_or(OUTSIDE)?;
    let mut held: Option<File> = None;
    for part in middle {
        if strict.text && (*part == ".." || *part == ".") {
            return Err(OUTSIDE);
        }
        let next = open_at(Some(held.as_ref().unwrap_or(root)), part, O_DIR, strict.nofollow).ok_or(OUTSIDE)?;
        held = Some(next);
    }
    let file = open_at(Some(held.as_ref().unwrap_or(root)), last, O_FILE, strict.nofollow).ok_or(OUTSIDE)?;
    let meta = file.metadata().map_err(|_| OUTSIDE)?;
    if !meta.is_file() {
        return Err(OUTSIDE);
    }
    if meta.len() > max {
        return Err(TOO_BIG);
    }
    Ok((file, meta))
}

#[cfg(target_os = "macos")]
const O_DIR: i32 = libc::O_RDONLY | libc::O_DIRECTORY;
// O_NONBLOCK: a FIFO would otherwise hold the open until a writer comes.
#[cfg(target_os = "macos")]
const O_FILE: i32 = libc::O_RDONLY | libc::O_NONBLOCK;
#[cfg(not(target_os = "macos"))]
const O_DIR: i32 = 0;
#[cfg(not(target_os = "macos"))]
const O_FILE: i32 = 0;

/// open (no `dir`) or openat, with O_NOFOLLOW (unless `nofollow` is false) and O_CLOEXEC.
#[cfg(target_os = "macos")]
fn open_at(dir: Option<&File>, name: &std::ffi::OsStr, flags: i32, nofollow: bool) -> Option<File> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::{AsRawFd, FromRawFd};
    let c = std::ffi::CString::new(name.as_bytes()).ok()?;
    let flags = flags | libc::O_CLOEXEC | if nofollow { libc::O_NOFOLLOW } else { 0 };
    // SAFETY: `c` is a NUL-terminated path; the fd, if any, is new and owned by the File.
    let fd = unsafe {
        match dir {
            Some(d) => libc::openat(d.as_raw_fd(), c.as_ptr(), flags),
            None => libc::open(c.as_ptr(), flags),
        }
    };
    (fd >= 0).then(|| unsafe { File::from_raw_fd(fd) })
}

#[cfg(not(target_os = "macos"))]
fn open_at(_: Option<&File>, _: &std::ffi::OsStr, _: i32, _: bool) -> Option<File> {
    None // shortcut: upload_file is Mac only; Windows needs its own handle walk
}

#[cfg(unix)]
fn id_of(m: &std::fs::Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    (m.dev(), m.ino())
}

#[cfg(not(unix))]
fn id_of(_: &std::fs::Metadata) -> (u64, u64) {
    (u64::MAX, u64::MAX)
}

/// SHA-256 of the checked file and how many bytes it has, read from the start of the open file, at
/// most `max` bytes.
pub fn hash(c: &mut Checked, max: u64) -> Result<([u8; 32], u64), &'static str> {
    c.file.seek(SeekFrom::Start(0)).map_err(|_| CANT_READ)?;
    let (mut h, mut buf, mut n) = (Sha256::new(), vec![0u8; 1 << 20], 0u64);
    loop {
        let k = c.file.read(&mut buf).map_err(|_| CANT_READ)?;
        if k == 0 {
            break;
        }
        n += k as u64;
        if n > max {
            return Err(TOO_BIG);
        }
        h.update(&buf[..k]);
    }
    Ok((h.finalize().into(), n))
}

/// SHA-256 of bytes in memory.
pub fn sha256(b: &[u8]) -> [u8; 32] {
    Sha256::digest(b).into()
}

/// Read the whole checked file from its start, at most `max` bytes (a file that grew past it is refused).
pub fn read(c: &mut Checked, max: u64) -> Result<Vec<u8>, &'static str> {
    c.file.seek(SeekFrom::Start(0)).map_err(|_| CANT_READ)?;
    let mut out = Vec::with_capacity(c.size.min(max) as usize);
    (&mut c.file).take(max + 1).read_to_end(&mut out).map_err(|_| CANT_READ)?;
    if out.len() as u64 > max {
        return Err(TOO_BIG);
    }
    Ok(out)
}

/// The file's type for the page, from its extension (empty when unknown, as a browser does).
pub fn mime(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "m4a" => "audio/mp4",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "pdf" => "application/pdf",
        "txt" => "text/plain",
        "csv" => "text/csv",
        "json" => "application/json",
        "zip" => "application/zip",
        _ => "",
    }
}

/// Standard base64 with padding (the page decodes it with atob). No crate for a dozen lines.
pub fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16) | (u32::from(*c.get(1).unwrap_or(&0)) << 8) | u32::from(*c.get(2).unwrap_or(&0));
        for (i, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            out.push(if i <= c.len() { T[(n >> shift) as usize & 63] as char } else { '=' });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("iron-upload-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::canonicalize(&d).unwrap()
    }

    #[test]
    fn base64_matches_the_standard() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64(&[0xff, 0xfe, 0x00]), "//4A");
    }

    #[test]
    fn broad_folders() {
        let home = Path::new("/Users/ali");
        let data = Path::new("/Users/ali/Library/Application Support/com.iron");
        for d in ["/", "/Users", "/Users/ali", "/System/Volumes/Data", "/System/Volumes/Data/Users", "/System/Volumes/Data/Users/ali", "/Volumes", "/Volumes/Backup", "/Users/ali/Library", "/Users/ali/Library/Application Support", "/Users/ali/Library/Application Support/com.iron", "/Users/ali/Library/Application Support/com.iron/x"] {
            assert!(broad(Path::new(d), Some(home), data), "{d}");
        }
        for d in ["/Users/ali/Movies", "/Users/ali/Desktop/clips", "/Volumes/Backup/clips", "/Users/alice", "/Users/ali/Library/Caches"] {
            assert!(!broad(Path::new(d), Some(home), data), "{d}");
        }
        assert!(broad(Path::new("/Users/ali/Movies"), None, data), "no home: every folder is broad");
    }

    #[test]
    fn saved_rows_round_trip() {
        let s = Saved { dir: PathBuf::from("/Users/ali/My: clips"), dev: 16777232, ino: 99 };
        assert_eq!(parse_origin(&origin_of(&s)), Some(s));
        for bad in ["iron:upload:/Users/ali/x", "iron:upload:1:2:relative", "iron:upload:x:2:/a", "other:1:2:/a"] {
            assert_eq!(parse_origin(bad), None, "{bad}");
        }
    }

    /// A folder as `add` saves it.
    fn saved_of(d: &Path) -> Vec<Saved> {
        vec![folder_id(d).unwrap()]
    }

    #[test]
    fn paths_inside_approved_folders_only() {
        let ok = tmp("ok");
        let out = tmp("out");
        let data = tmp("data");
        std::fs::write(ok.join("clip.mp4"), b"12345").unwrap();
        std::fs::write(out.join("secret.txt"), b"no").unwrap();
        std::fs::create_dir_all(ok.join("sub")).unwrap();
        std::fs::write(ok.join("sub/a.txt"), b"a").unwrap();
        let folders = saved_of(&ok);
        let s = |p: &Path| p.to_string_lossy().into_owned();
        let o = |p: &str| open(p, &folders, &data, MAX_BYTES, STRICT).err();
        let c = open(&s(&ok.join("clip.mp4")), &folders, &data, MAX_BYTES, STRICT).unwrap();
        assert_eq!((c.name.as_str(), c.size), ("clip.mp4", 5));
        assert!(open(&s(&ok.join("sub/a.txt")), &folders, &data, MAX_BYTES, STRICT).is_ok(), "a subfolder");
        assert_eq!(o(&s(&out.join("secret.txt"))), Some(OUTSIDE));
        // `.` and `..` parts are refused as text, even when they lead back inside.
        let back = format!("{}/../{}/clip.mp4", s(&ok), ok.file_name().unwrap().to_string_lossy());
        assert_eq!(o(&back), Some(DOTS));
        assert_eq!(o(&format!("{}/./clip.mp4", s(&ok))), Some(DOTS));
        assert_eq!(o(&format!("{}/../../usr/nosuch/../../{}/clip.mp4", s(&ok), s(&ok))), Some(DOTS));
        assert!(open(&back, &folders, &data, MAX_BYTES, Strict { text: false, nofollow: true }).is_ok(), "the control lets it walk");
        // The folder itself, a folder, a twin by text prefix, relative, missing, no folders, a NUL.
        assert_eq!(o(&s(&ok)), Some(OUTSIDE));
        assert_eq!(o(&s(&ok.join("sub"))), Some(OUTSIDE));
        let twin = PathBuf::from(format!("{}-twin", s(&ok)));
        std::fs::create_dir_all(&twin).unwrap();
        std::fs::write(twin.join("x.txt"), b"x").unwrap();
        assert_eq!(o(&s(&twin.join("x.txt"))), Some(OUTSIDE));
        assert_eq!(o("clip.mp4"), Some(NOT_ABSOLUTE));
        assert_eq!(o(&s(&ok.join("none.mp4"))), Some(OUTSIDE));
        assert_eq!(o("/no/such/file.mp4"), Some(OUTSIDE));
        assert_eq!(o("/usr/bin/true"), Some(OUTSIDE));
        assert_eq!(open(&s(&ok.join("clip.mp4")), &[], &data, MAX_BYTES, STRICT).err(), Some(NO_FOLDERS));
        assert_eq!(o("/tmp/a\0b"), Some(OUTSIDE));
        // Iron's data root: a folder in it or above it is never used.
        assert_eq!(open(&s(&ok.join("clip.mp4")), &folders, &ok, MAX_BYTES, STRICT).err(), Some(OUTSIDE));
        for d in [ok, out, data, twin] {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    /// Symlinks inside the folder are never followed: out, out and back in, to a file inside, or to
    /// something missing all give the same answer. Without O_NOFOLLOW (a selftest control) they pass.
    #[test]
    fn symlinks_are_never_followed() {
        let ok = tmp("links");
        let out = tmp("links-out");
        let data = tmp("links-data");
        let folders = saved_of(&ok);
        std::fs::write(ok.join("real.mp4"), b"inside").unwrap();
        std::fs::write(out.join("secret.txt"), b"outside").unwrap();
        std::os::unix::fs::symlink(&out, ok.join("away")).unwrap();
        std::os::unix::fs::symlink(&ok, out.join("back")).unwrap();
        std::os::unix::fs::symlink(ok.join("real.mp4"), ok.join("alias.mp4")).unwrap();
        std::os::unix::fs::symlink(out.join("gone.mp4"), ok.join("dangling.mp4")).unwrap();
        std::os::unix::fs::symlink(out.join("nowhere"), ok.join("nowhere")).unwrap();
        let s = |p: PathBuf| p.to_string_lossy().into_owned();
        let all = [ok.join("away/secret.txt"), ok.join("away/missing.mp4"), ok.join("away/back/real.mp4"), ok.join("nowhere/back/real.mp4"), ok.join("alias.mp4"), ok.join("dangling.mp4")];
        for p in all {
            assert_eq!(open(&s(p.clone()), &folders, &data, MAX_BYTES, STRICT).err(), Some(OUTSIDE), "{}", p.display());
        }
        let follow = Strict { text: true, nofollow: false };
        assert!(open(&s(ok.join("away/back/real.mp4")), &folders, &data, MAX_BYTES, follow).is_ok(), "the control follows");
        for d in [ok, out, data] {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    /// The folder's identity is checked on the open folder, and the walk runs from that open folder:
    /// a folder swapped in at the same path afterwards cannot change what is opened.
    #[test]
    fn a_folder_that_was_replaced_is_not_used() {
        let base = tmp("swap");
        let out = tmp("swap-out");
        let data = tmp("swap-data");
        let dir = base.join("clips");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("clip.mp4"), b"approved").unwrap();
        let saved = folder_id(&dir).unwrap();
        let path = dir.join("clip.mp4").to_string_lossy().into_owned();
        assert!(open(&path, std::slice::from_ref(&saved), &data, MAX_BYTES, STRICT).is_ok());
        // Opened and checked, then swapped: the walk is on the open folder, so it reads the approved file.
        let root = open_root(&saved).unwrap();
        std::fs::rename(&dir, base.join("old")).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("clip.mp4"), b"swapped!").unwrap();
        let (mut f, _) = walk(&root, Path::new("clip.mp4"), MAX_BYTES, STRICT).unwrap();
        let mut got = String::new();
        f.read_to_string(&mut got).unwrap();
        assert_eq!(got, "approved");
        // A new folder at the same path is not the approved one; nor is a symlink there.
        assert_eq!(open(&path, std::slice::from_ref(&saved), &data, MAX_BYTES, STRICT).err(), Some(OUTSIDE));
        std::fs::remove_dir_all(&dir).unwrap();
        std::os::unix::fs::symlink(base.join("old"), &dir).unwrap();
        assert_eq!(open(&path, std::slice::from_ref(&saved), &data, MAX_BYTES, STRICT).err(), Some(OUTSIDE), "a symlink to the very folder");
        // The same folder back in place is used again.
        std::fs::remove_file(&dir).unwrap();
        std::fs::rename(base.join("old"), &dir).unwrap();
        assert!(open(&path, std::slice::from_ref(&saved), &data, MAX_BYTES, STRICT).is_ok());
        for d in [base, out, data] {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    #[test]
    fn size_cap_and_hash() {
        let ok = tmp("size");
        let data = tmp("size-data");
        let f = File::create(ok.join("big.bin")).unwrap();
        f.set_len(MAX_BYTES + 1).unwrap(); // sparse: no disk used
        std::fs::write(ok.join("edge.bin"), vec![7u8; 10]).unwrap();
        let folders = saved_of(&ok);
        let s = |n: &str| ok.join(n).to_string_lossy().into_owned();
        assert_eq!(open(&s("big.bin"), &folders, &data, MAX_BYTES, STRICT).err(), Some(TOO_BIG));
        let mut c = open(&s("edge.bin"), &folders, &data, 10, STRICT).unwrap();
        let (h, n) = hash(&mut c, 10).unwrap();
        assert_eq!(n, 10);
        assert_eq!(read(&mut c, 10).unwrap(), vec![7u8; 10], "the read starts at 0 after the hash");
        assert_eq!(sha256(&[7u8; 10]), h);
        assert_eq!(open(&s("edge.bin"), &folders, &data, 9, STRICT).err(), Some(TOO_BIG));
        // Rewritten in place after the hash: the bytes read now hash differently.
        std::fs::write(ok.join("edge.bin"), vec![8u8; 10]).unwrap();
        assert_ne!(sha256(&read(&mut c, 10).unwrap()), h);
        // A file that grows past the cap after the check is refused at the read.
        let mut c = open(&s("edge.bin"), &folders, &data, 10, STRICT).unwrap();
        std::fs::write(ok.join("edge.bin"), vec![7u8; 20]).unwrap();
        assert_eq!(read(&mut c, 10).err(), Some(TOO_BIG));
        assert_eq!(hash(&mut c, 10).err(), Some(TOO_BIG));
        let _ = std::fs::remove_dir_all(ok);
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn paths_and_sizes_for_the_bar() {
        assert_eq!(short_path("~/Movies/clip.mp4", 40), "~/Movies/clip.mp4");
        let p = short_path("~/Movies/projects/2026/november/arz/renders/final/arz-src-drizzle.mp4", 40);
        assert!(p.chars().count() <= 40 && p.ends_with("/arz-src-drizzle.mp4") && p.starts_with("~/Movies"), "{p}");
        let n = short_path(&format!("~/a/{}.mp4", "x".repeat(80)), 40);
        assert!(n.chars().count() <= 40 && n.ends_with(".mp4"), "{n}");
        assert_eq!(size_text(5), "5 bytes");
        assert_eq!(size_text(2048), "2.0 KB");
        assert_eq!(size_text(2_621_440), "2.5 MB");
    }
}
