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
//!
//! Each folder also has Ali's Upload Without Asking setting (off unless he turns it on, in the menu
//! or with the upload bar's "Always allow from <folder>" button). It only skips the question; every check
//! here still runs.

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
#[cfg(not(windows))]
pub const NOT_ABSOLUTE: &str = "The path must be a full path starting with /.";
#[cfg(windows)]
pub const NOT_ABSOLUTE: &str = "The path must be a full path starting with a drive, like C:\\.";
pub const CHANGED: &str = "The file changed after the user was asked, so Iron did not upload it.";
pub const TOO_BROAD: &str = "That folder is too broad (the home folder, a folder above it, a disk or Iron's own data).";
pub const ON_DATA_VOL: &str = "Pick the folder by its usual path, not through /System/Volumes/Data.";

/// Rows in the `permissions` table: origin "iron:upload:<dev>:<ino>:<folder>", never a site's origin.
/// The decision is `on` (Iron asks before each upload) or `auto` (Upload Without Asking, Ali's own
/// choice per folder); anything else is not a folder.
const KIND: &str = "agent_upload";
const PREFIX: &str = "iron:upload:";
const ASK: &str = "on";
const AUTO: &str = "auto";

/// A folder Ali added: its resolved path, the device and inode it had then, and whether uploads from
/// it go without asking (on some pages Iron still asks; agent_tools.rs `upload_asks`).
#[derive(Clone, Debug, PartialEq)]
pub struct Saved {
    pub dir: PathBuf,
    pub dev: u64,
    pub ino: u64,
    pub auto: bool,
}

fn origin_of(s: &Saved) -> String {
    format!("{PREFIX}{}:{}:{}", s.dev, s.ino, s.dir.to_string_lossy())
}

fn parse_origin(o: &str) -> Option<Saved> {
    let (dev, rest) = o.strip_prefix(PREFIX)?.split_once(':')?;
    let (ino, dir) = rest.split_once(':')?;
    Some(Saved { dir: PathBuf::from(dir), dev: dev.parse().ok()?, ino: ino.parse().ok()?, auto: false }).filter(|s| s.dir.is_absolute())
}

/// A file opened for upload, checked.
pub struct Checked {
    /// The closest approved folder among the folders the walk actually opened (by device and inode,
    /// not by the path's text: APFS opens "private" for "Private").
    pub folder: Saved,
    /// Every other approved folder the walk opened is set to Upload Without Asking (true if none).
    pub outer_auto: bool,
    /// The device and inode of the walk's folder and of each folder it opened, outermost first
    /// (`still_auto` checks the settings again right before the hand-off).
    pub chain: Vec<(u64, u64)>,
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
        let mut st = c.prepare("SELECT origin, decision FROM permissions WHERE kind = ?1 AND decision IN (?2, ?3) ORDER BY origin")?;
        let rows = st.query_map([KIND, ASK, AUTO], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        rows.collect::<rusqlite::Result<Vec<(String, String)>>>()
    })
    .unwrap_or_default()
    .iter()
    .filter_map(|(o, d)| parse_origin(o).map(|s| Saved { auto: d == AUTO, ..s }))
    .collect()
}

/// Turn Upload Without Asking on or off for this saved folder and every other row of the same
/// folder (device and inode: a folder renamed and added again has two), since all of them must be
/// on for it to count. False if this exact row is gone (removed, or added again as another folder)
/// or the write failed.
pub fn set_auto(app: &AppHandle, s: &Saved, on: bool) -> bool {
    let db = app.state::<crate::db::Db>();
    // The prefix is digits and colons only, so LIKE needs no escaping.
    let same = format!("{PREFIX}{}:{}:%", s.dev, s.ino);
    db.run(|c| {
        c.execute(
            "UPDATE permissions SET decision = ?1, updated_ms = ?2 WHERE origin LIKE ?3 AND kind = ?4 AND decision IN (?5, ?6)
             AND EXISTS (SELECT 1 FROM permissions WHERE origin = ?7 AND kind = ?4 AND decision IN (?5, ?6))",
            rusqlite::params![if on { AUTO } else { ASK }, crate::db::now_ms(), same, KIND, ASK, AUTO, origin_of(s)],
        )
    })
    .is_ok_and(|n| n >= 1)
}

/// Are the approved folders the walk opened (`chain`, by device and inode) still all set to upload
/// without asking, as saved now? False if none of them is approved any more. A database read, so an
/// upload with no question calls it right before its hand-off.
pub fn still_auto(app: &AppHandle, chain: &[(u64, u64)]) -> bool {
    let found = on_ids(chain, &roots(app));
    !found.is_empty() && found.iter().all(|r| r.auto)
}

/// The approved folders among `chain`, one per device and inode, in chain order. A folder saved
/// under two paths (renamed, then added again) is on only if every row for it is: one row set to ask
/// is never hidden by another. Selftest control `firstrow`: the first row alone counts.
fn on_ids(chain: &[(u64, u64)], roots: &[Saved]) -> Vec<Saved> {
    let first = crate::agent_tools::act_control("firstrow");
    chain
        .iter()
        .filter_map(|id| {
            let rows: Vec<&Saved> = roots.iter().filter(|r| (r.dev, r.ino) == *id).collect();
            let one = (*rows.first()?).clone();
            Some(Saved { auto: if first { one.auto } else { rows.iter().all(|r| r.auto) }, ..one })
        })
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
    dev_ino(p).map(|(dev, ino)| Saved { dir: p.to_path_buf(), dev, ino, auto: false })
}

#[cfg(unix)]
fn dev_ino(p: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(p).ok().filter(|m| m.is_dir()).map(|m| (m.dev(), m.ino()))
}

/// Windows: (volume serial, file index) of the folder itself, never through a link or junction.
#[cfg(windows)]
fn dev_ino(p: &Path) -> Option<(u64, u64)> {
    let f = crate::win::open_no_follow(p).ok()?;
    let m = f.metadata().ok()?;
    (m.is_dir() && !reparse(&m)).then(|| fid(&f)).flatten()
}

#[cfg(not(any(unix, windows)))]
fn dev_ino(_: &Path) -> Option<(u64, u64)> {
    None
}

/// A link, junction or other reparse point (Windows). Never followed and never used.
#[cfg(windows)]
fn reparse(m: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    m.file_attributes() & 0x400 != 0 // FILE_ATTRIBUTE_REPARSE_POINT
}

/// A resolved path. On Windows without the \\?\ prefix canonicalize adds to a disk path, so it
/// reads like the paths Ali and Claude type (C:\Users\...). Other forms (a network share) keep it.
pub fn canon(p: &Path) -> std::io::Result<PathBuf> {
    let c = std::fs::canonicalize(p)?;
    #[cfg(windows)]
    {
        let s = c.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            let b = rest.as_bytes();
            if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\' {
                return Ok(PathBuf::from(rest));
            }
        }
    }
    Ok(c)
}

/// Iron's data root (every profile's data is under it), resolved.
pub fn data_root(app: &AppHandle) -> PathBuf {
    let raw = crate::profiles::running().map(|r| r.root.clone()).unwrap_or_else(|| app.state::<crate::db::DataDir>().0.clone());
    canon(&raw).unwrap_or(raw)
}

/// Add a folder Ali picked. It is resolved first; a folder that is too broad is refused.
pub fn add(app: &AppHandle, picked: &Path) -> Result<PathBuf, &'static str> {
    let dir = canon(picked).map_err(|_| CANT_READ)?;
    if dir.starts_with(DATA_VOL) {
        return Err(ON_DATA_VOL);
    }
    let (dev, ino) = dev_ino(&dir).ok_or(CANT_READ)?;
    if broad(&dir, home().as_deref(), &data_root(app)) {
        return Err(TOO_BROAD);
    }
    // One row per path: adding it again saves the folder that is there now, asking before each upload.
    remove(app, &dir);
    let origin = origin_of(&Saved { dir: dir.clone(), dev, ino, auto: false });
    let db = app.state::<crate::db::Db>();
    db.run(|c| {
        c.execute(
            "INSERT INTO permissions (origin, kind, decision, updated_ms) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (origin, kind) DO UPDATE SET decision = excluded.decision, updated_ms = excluded.updated_ms",
            rusqlite::params![origin, KIND, ASK, crate::db::now_ms()],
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
        Some(rest) => format!("~{}{}", std::path::MAIN_SEPARATOR, rest.to_string_lossy()),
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
const PICK_TEXT: &str = "Choose a folder Claude may upload files from. Iron asks you before each upload unless you turn on Upload Without Asking for it.";

#[cfg(target_os = "macos")]
fn pick(app: &AppHandle, at: &Path) -> Option<PathBuf> {
    crate::mac::cookies::choose_folder(app, at, PICK_TEXT)
}

#[cfg(target_os = "macos")]
fn refuse(app: &AppHandle, why: &str) {
    drop(crate::mac::cookies::alert(app, "Iron cannot use that folder", why, &[]));
}

/// The window in front (or any Iron window), to hold the picker and the alert.
#[cfg(windows)]
fn owner(app: &AppHandle) -> Option<isize> {
    let ws = app.webview_windows();
    let w = ws.values().find(|w| w.is_focused().unwrap_or(false)).or_else(|| ws.values().next())?;
    w.hwnd().ok().map(|h| h.0 as isize)
}

#[cfg(windows)]
fn pick(app: &AppHandle, at: &Path) -> Option<PathBuf> {
    crate::win::choose_folder(owner(app), at, PICK_TEXT)
}

#[cfg(windows)]
fn refuse(app: &AppHandle, why: &str) {
    crate::win::alert(owner(app), "Iron cannot use that folder", why);
}

/// Agent > Upload Folders clicks. On a thread of its own (the picker and the alert wait for Ali).
#[cfg(any(target_os = "macos", windows))]
pub fn on_menu(app: &AppHandle, id: &str) {
    if id == crate::menu::UPLOAD_ADD {
        let at = home().unwrap_or_else(|| PathBuf::from("/"));
        let Some(picked) = pick(app, &at) else { return };
        match add(app, &picked) {
            Ok(_) => crate::agent_tools::note("added an upload folder", "", ""),
            Err(why) => refuse(app, why),
        }
    } else if let Some(dir) = id.strip_prefix(crate::menu::UPLOAD_REMOVE) {
        // Only a folder still on the list: the id came from the menu, which may be older than the list.
        if let Some(dir) = folders(app).into_iter().find(|f| f.as_os_str() == dir) {
            remove(app, &dir);
            crate::agent_tools::note("removed an upload folder", "", "");
        }
    } else if let Some(dir) = id.strip_prefix(crate::menu::UPLOAD_AUTO) {
        // Upload Without Asking, flipped for that folder as it is saved now. Selftest control
        // `menunoop`: the click changes nothing.
        if let Some(s) = saved(app).into_iter().find(|s| s.dir.as_os_str() == dir) {
            if !crate::agent_tools::act_control("menunoop") && set_auto(app, &s, !s.auto) {
                crate::agent_tools::note(if s.auto { "upload folder asks again" } else { "upload folder uploads without asking" }, "", "");
            }
        }
    }
    crate::menu::sync_uploads(app);
}

/// The resolved home folder, None if it cannot be found (then every folder counts as broad).
fn home() -> Option<PathBuf> {
    crate::plat::home_os().and_then(|h| canon(Path::new(&h)).ok())
}

/// Too broad to approve: /, the home folder or a folder above it (also by the data volume's path),
/// /Volumes and each disk in it, and Iron's own data folder, anything above it or inside it. Pure.
pub fn broad(dir: &Path, home: Option<&Path>, data: &Path) -> bool {
    let Some(home) = home else { return true };
    let on_data = Path::new(DATA_VOL).join(home.strip_prefix("/").unwrap_or(home));
    let volumes = Path::new("/Volumes");
    dir == Path::new("/")
        || dir.parent().is_none()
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

#[cfg(test)]
pub const STRICT: Strict = Strict { text: true, nofollow: true };

/// Open `path` for upload if it is a regular file of at most `max` bytes inside one of `roots`, and
/// not in Iron's data root (`data`). The answers before the walk depend on the text only; the walk
/// gives one answer for a symlink, a missing part or the wrong kind. The walk starts from the
/// shallowest approved folder the text names, so every approved folder on the way is opened. Which
/// approved folders hold the file is then read from the folders the walk really opened, by device
/// and inode: APFS ignores case and Unicode form, so "~/Docs/private/x" opens the folder saved as
/// "~/Docs/Private" though the text names only ~/Docs. The closest of them is `folder` (its setting
/// counts, and the bar's button turns it on). `by_id` false (selftest control `textfolder`) takes
/// the folder the text named instead.
pub fn open_by(path: &str, roots: &[Saved], data: &Path, max: u64, strict: Strict, by_id: bool) -> Result<Checked, &'static str> {
    if roots.is_empty() {
        return Err(NO_FOLDERS);
    }
    if path.len() > MAX_PATH || path.contains('\0') {
        return Err(OUTSIDE);
    }
    #[cfg(not(windows))]
    if !path.starts_with('/') {
        return Err(NOT_ABSOLUTE);
    }
    // Windows: a disk path only (C:\...), with the drive letter in capitals like the saved folders.
    // No other colon (that would name a hidden data stream), no \\?\, device or network form.
    #[cfg(windows)]
    let path = &win_path(path)?;
    if strict.text && path.split(['/', '\\']).any(|p| p == "." || p == "..") {
        return Err(DOTS);
    }
    let p = Path::new(path);
    let mut order: Vec<&Saved> = roots.iter().collect();
    order.sort_by_key(|s| s.dir.components().count());
    for s in order {
        let Ok(rel) = p.strip_prefix(&s.dir) else { continue };
        // Not the folder itself, and never Iron's own data (a folder above or in it is never used).
        if rel.as_os_str().is_empty() || data.starts_with(&s.dir) || s.dir.starts_with(data) {
            continue;
        }
        let Some(root) = open_root(s) else { continue };
        let (file, meta, opened) = walk(&root, rel, max, strict)?;
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).filter(|n| !n.is_empty()).ok_or(OUTSIDE)?;
        let modified_ms = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as i64);
        // The root's real ancestors (outermost first: a saved folder renamed since, with folders in it
        // added later, is found by device and inode), the root, then each folder the walk opened.
        let chain: Vec<(u64, u64)> = ancestors(&s.dir).into_iter().chain(std::iter::once((s.dev, s.ino))).chain(opened).collect();
        let (folder, outer_auto) = if by_id { on_chain(&chain, roots, s) } else { (s.clone(), true) };
        return Ok(Checked { folder, outer_auto, chain, file, name, path: p.to_path_buf(), size: meta.len(), modified_ms });
    }
    Err(OUTSIDE)
}

/// A path Claude named, as a Windows disk path: "X:\" then the rest, with no other colon. Pure.
#[cfg(windows)]
fn win_path(path: &str) -> Result<String, &'static str> {
    let b = path.as_bytes();
    if b.len() < 3 || !b[0].is_ascii_alphabetic() || b[1] != b':' || !(b[2] == b'\\' || b[2] == b'/') {
        return Err(NOT_ABSOLUTE);
    }
    if path[2..].contains(':') {
        return Err(OUTSIDE);
    }
    Ok(format!("{}{}", path[..1].to_ascii_uppercase(), &path[1..]))
}

/// The device and inode of each folder above `dir` (a saved, resolved path), outermost first, up to
/// "/". Selftest control `noancestors`: none.
fn ancestors(dir: &Path) -> Vec<(u64, u64)> {
    if crate::agent_tools::act_control("noancestors") {
        return vec![];
    }
    let mut ids: Vec<(u64, u64)> = dir.ancestors().skip(1).filter_map(dev_ino).collect();
    ids.reverse();
    ids
}

/// The approved folders among the opened folders `chain` (by device and inode): the closest one, and
/// whether every other one is set to upload without asking. `start` (the walk's root) is always on it.
fn on_chain(chain: &[(u64, u64)], roots: &[Saved], start: &Saved) -> (Saved, bool) {
    let found = on_ids(chain, roots);
    match found.split_last() {
        Some((closest, outer)) => (closest.clone(), outer.iter().all(|r| r.auto)),
        None => (start.clone(), true),
    }
}

/// The approved folder, opened once, if it is still the folder Ali picked (fstat on the open folder).
fn open_root(s: &Saved) -> Option<File> {
    let f = open_at(None, s.dir.as_os_str(), O_DIR, true)?;
    let m = f.metadata().ok()?;
    (m.is_dir() && fid(&f) == Some((s.dev, s.ino))).then_some(f)
}

/// Walk `rel` from the open folder `root`: each middle part a folder, the last a regular file of at
/// most `max` bytes, none of them a symlink (unless a selftest control lets it follow). Also gives
/// the device and inode of each middle folder opened, in order (fstat on the open folder).
#[allow(clippy::type_complexity)]
fn walk(root: &File, rel: &Path, max: u64, strict: Strict) -> Result<(File, std::fs::Metadata, Vec<(u64, u64)>), &'static str> {
    let parts: Vec<&std::ffi::OsStr> = rel.iter().collect();
    let (last, middle) = parts.split_last().ok_or(OUTSIDE)?;
    let mut held: Option<File> = None;
    let mut opened = Vec::with_capacity(middle.len());
    for part in middle {
        if strict.text && (*part == ".." || *part == ".") {
            return Err(OUTSIDE);
        }
        let next = open_at(Some(held.as_ref().unwrap_or(root)), part, O_DIR, strict.nofollow).ok_or(OUTSIDE)?;
        opened.push(fid(&next).ok_or(OUTSIDE)?);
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
    Ok((file, meta, opened))
}

#[cfg(target_os = "macos")]
const O_DIR: i32 = libc::O_RDONLY | libc::O_DIRECTORY;
// O_NONBLOCK: a FIFO would otherwise hold the open until a writer comes.
#[cfg(target_os = "macos")]
const O_FILE: i32 = libc::O_RDONLY | libc::O_NONBLOCK;
#[cfg(not(target_os = "macos"))]
const O_DIR: i32 = 1;
#[cfg(not(target_os = "macos"))]
const O_FILE: i32 = 2;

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

/// Windows has no openat in its plain API, so each step opens "<the held folder's real path>\<name>":
/// - Every folder is held open without delete sharing, so it cannot be renamed, moved or removed
///   while the walk holds it, and neither can a folder above it (NTFS refuses to rename a folder with
///   an open handle under it).
/// - The real path of the held folder comes from its handle (GetFinalPathNameByHandle), never from
///   the text Claude sent, and the open uses the \\?\ form, so Windows changes nothing in the name
///   (no dropped trailing dots, no CON or NUL devices).
/// - Links and junctions are opened as themselves (FILE_FLAG_OPEN_REPARSE_POINT) and then refused,
///   unless `nofollow` is false (a selftest control).
/// - After the open, the new item's real parent must be the held folder (same volume and index).
#[cfg(windows)]
fn open_at(dir: Option<&File>, name: &std::ffi::OsStr, flags: i32, nofollow: bool) -> Option<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE};
    let path = match dir {
        None => PathBuf::from(name),
        Some(d) => {
            let n = name.to_str()?;
            if n.is_empty() || n.contains(['\\', '/', ':', '\0']) {
                return None;
            }
            crate::win::final_path(d)?.join(n)
        }
    };
    let mut flags_w = FILE_FLAG_BACKUP_SEMANTICS.0;
    if nofollow {
        flags_w |= FILE_FLAG_OPEN_REPARSE_POINT.0;
    }
    let f = std::fs::OpenOptions::new().read(true).share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0).custom_flags(flags_w).open(crate::win::verbatim(&path)).ok()?;
    let m = f.metadata().ok()?;
    if (nofollow && reparse(&m)) || (flags == O_DIR && !m.is_dir()) || (flags == O_FILE && m.is_dir()) {
        return None;
    }
    if let Some(d) = dir {
        let real = crate::win::final_path(&f)?;
        let parent = std::fs::OpenOptions::new().read(true).custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0).open(real.parent()?).ok()?;
        if fid(&parent)? != fid(d)? {
            return None;
        }
    }
    Some(f)
}

#[cfg(not(any(target_os = "macos", windows)))]
fn open_at(_: Option<&File>, _: &std::ffi::OsStr, _: i32, _: bool) -> Option<File> {
    None
}

/// The identity of an open file or folder: (device, inode) on the Mac, (volume serial, file index)
/// on Windows.
#[cfg(unix)]
fn fid(f: &File) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    f.metadata().ok().map(|m| (m.dev(), m.ino()))
}

#[cfg(windows)]
fn fid(f: &File) -> Option<(u64, u64)> {
    crate::win::file_id(f).map(|(index, serial)| (serial, index))
}

#[cfg(not(any(unix, windows)))]
fn fid(_: &File) -> Option<(u64, u64)> {
    None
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
        let s = Saved { dir: PathBuf::from("/Users/ali/My: clips"), dev: 16777232, ino: 99, auto: false };
        assert_eq!(parse_origin(&origin_of(&s)), Some(s.clone()));
        // The setting is not part of the row's key: turning it on keeps the same row.
        assert_eq!(origin_of(&Saved { auto: true, ..s.clone() }), origin_of(&s));
        for bad in ["iron:upload:/Users/ali/x", "iron:upload:1:2:relative", "iron:upload:x:2:/a", "other:1:2:/a"] {
            assert_eq!(parse_origin(bad), None, "{bad}");
        }
    }

    /// Nested approved folders: the closest one that holds the file is the one used, whatever order
    /// they are saved in, so its own setting decides and the bar's button turns that one on.
    #[test]
    fn the_closest_folder_is_used() {
        let outer = tmp("nest");
        let inner = outer.join("Private");
        let data = tmp("nest-data");
        std::fs::create_dir_all(inner.join("deep")).unwrap();
        std::fs::write(inner.join("a.txt"), b"a").unwrap();
        std::fs::write(inner.join("deep/c.txt"), b"c").unwrap();
        std::fs::write(outer.join("b.txt"), b"b").unwrap();
        let o = Saved { auto: true, ..folder_id(&outer).unwrap() };
        let i = folder_id(&inner).unwrap();
        let s = |p: PathBuf| p.to_string_lossy().into_owned();
        let got = |p: PathBuf, roots: &[Saved]| open(&s(p), roots, &data, MAX_BYTES, STRICT).map(|c| (c.folder, c.outer_auto));
        for roots in [vec![o.clone(), i.clone()], vec![i.clone(), o.clone()]] {
            assert_eq!(got(inner.join("a.txt"), &roots), Ok((i.clone(), true)));
            assert_eq!(got(inner.join("deep/c.txt"), &roots), Ok((i.clone(), true)));
            assert_eq!(got(outer.join("b.txt"), &roots), Ok((o.clone(), true)));
        }
        // An outer folder set to ask counts on the way in: the inner one being on is not enough.
        let (o_ask, i_on) = (Saved { auto: false, ..o.clone() }, Saved { auto: true, ..i.clone() });
        assert_eq!(got(inner.join("a.txt"), &[o_ask, i_on.clone()]), Ok((i_on, false)));
        // APFS opens "private" for "Private" (case-insensitive volumes): the folder is found by what
        // was opened, not by the text, which names only the outer folder.
        let lower = outer.join("private/a.txt");
        if lower.exists() {
            let roots = [o.clone(), i.clone()];
            assert_eq!(got(lower.clone(), &roots), Ok((i.clone(), true)), "the inner folder, by device and inode");
            let by_text = open_by(&s(lower), &roots, &data, MAX_BYTES, STRICT, false).map(|c| c.folder);
            assert_eq!(by_text, Ok(o.clone()), "by text alone it would be the outer one (the control)");
        }
        for d in [outer, data] {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    /// A saved folder set to ask, renamed, then a folder inside it added and turned on: the renamed
    /// folder is found above the walk's root by device and inode, so Iron asks.
    #[test]
    fn a_renamed_folder_above_still_counts() {
        let base = tmp("renamed");
        let data = tmp("renamed-data");
        std::fs::create_dir_all(base.join("Docs")).unwrap();
        let docs = folder_id(&base.join("Docs")).unwrap();
        std::fs::rename(base.join("Docs"), base.join("Work")).unwrap();
        std::fs::create_dir_all(base.join("Work/Exports")).unwrap();
        std::fs::write(base.join("Work/Exports/a.txt"), b"a").unwrap();
        let exports = Saved { auto: true, ..folder_id(&base.join("Work/Exports")).unwrap() };
        let roots = [docs.clone(), exports.clone()];
        let got = open(&base.join("Work/Exports/a.txt").to_string_lossy(), &roots, &data, MAX_BYTES, STRICT).map(|c| (c.folder, c.outer_auto));
        assert_eq!(got, Ok((exports.clone(), false)), "the old Ask row of the renamed folder above counts");
        let on = [Saved { auto: true, ..docs }, exports.clone()];
        let got = open(&base.join("Work/Exports/a.txt").to_string_lossy(), &on, &data, MAX_BYTES, STRICT).map(|c| (c.folder, c.outer_auto));
        assert_eq!(got, Ok((exports, true)));
        for d in [base, data] {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    /// A folder saved under two paths (renamed and added again) counts as on only if both rows are.
    #[test]
    fn every_row_of_a_folder_counts() {
        let row = |dir: &str, auto| Saved { dir: PathBuf::from(dir), dev: 1, ino: 7, auto };
        let other = Saved { dir: PathBuf::from("/o"), dev: 1, ino: 9, auto: true };
        let roots = [row("/a-new", true), other.clone(), row("/z-old", false)];
        let got = on_ids(&[(1, 9), (1, 7)], &roots);
        assert_eq!(got.iter().map(|s| (s.ino, s.auto)).collect::<Vec<_>>(), [(9, true), (7, false)]);
        assert!(!on_chain(&[(1, 9), (1, 7)], &roots, &other).0.auto);
        let both = [row("/a-new", true), row("/z-old", true)];
        assert!(on_ids(&[(1, 7)], &both)[0].auto);
    }

    /// `open_by` as upload_file calls it.
    fn open(path: &str, roots: &[Saved], data: &Path, max: u64, strict: Strict) -> Result<Checked, &'static str> {
        open_by(path, roots, data, max, strict, true)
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
        let (mut f, ..) = walk(&root, Path::new("clip.mp4"), MAX_BYTES, STRICT).unwrap();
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
