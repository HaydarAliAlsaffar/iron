// Import from Brave (Mac). Copies every Brave cookie into Iron's own cookie store, once, from
// Ali's menu click only (File > Import from Brave). No IPC command and no agent tool reaches it.
//
// Steps: copy Brave's Cookies database into a private temp folder (Brave's files are only read),
// ask the Keychain for "Brave Safe Storage" (macOS shows its own prompt naming Iron), derive the
// AES key, decrypt each row, hand the cookies to WebKit (mac/cookies.rs), delete the copy.
// The password and key are zeroed after use and never logged. Cookie values never reach a log
// or the UI: only counts do.
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::Mutex;
use std::time::Instant;
use tauri::AppHandle;

pub const MENU_ID: &str = "import_brave";

const BRAVE_DIR: &str = "Library/Application Support/BraveSoftware/Brave-Browser";
/// Chromium's time starts on 01/01/1601. Seconds from then to 01/01/1970.
const EPOCH_1601: f64 = 11_644_473_600.0;

// CommonCrypto lives in libSystem, which every Mac program links already.
extern "C" {
    fn CCKeyDerivationPBKDF(alg: u32, pw: *const u8, pw_len: usize, salt: *const u8, salt_len: usize, prf: u32, rounds: u32, out: *mut u8, out_len: usize) -> i32;
    fn CCCrypt(op: u32, alg: u32, opts: u32, key: *const c_void, key_len: usize, iv: *const c_void, inp: *const c_void, in_len: usize, out: *mut c_void, out_cap: usize, moved: *mut usize) -> i32;
    fn CC_SHA256(data: *const c_void, len: u32, md: *mut u8) -> *mut u8;
}
const PBKDF2: u32 = 2; // kCCPBKDF2
const PRF_SHA1: u32 = 1; // kCCPRFHmacAlgSHA1
const AES: u32 = 0; // kCCAlgorithmAES128
#[cfg(any(test, feature = "selftest"))]
const PKCS7: u32 = 1; // kCCOptionPKCS7Padding
#[cfg(any(test, feature = "selftest"))]
const ENCRYPT: u32 = 0;
const DECRYPT: u32 = 1;

/// Overwrite bytes so a secret does not linger in freed memory.
fn wipe(b: &mut [u8]) {
    for x in b.iter_mut() {
        // SAFETY: a valid, aligned &mut u8. Volatile so the compiler keeps the write.
        unsafe { std::ptr::write_volatile(x, 0) };
    }
}

/// The AES-128 key. Zeroed when dropped.
pub struct Key([u8; 16]);
impl Drop for Key {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}

/// Chromium's Mac key: PBKDF2-HMAC-SHA1(password, "saltysalt", 1003 rounds, 16 bytes).
pub fn derive_key(password: &[u8]) -> Option<Key> {
    let mut k = Key([0; 16]);
    let salt = b"saltysalt";
    // SAFETY: every pointer and length pair describes a live buffer of that length.
    let r = unsafe { CCKeyDerivationPBKDF(PBKDF2, password.as_ptr(), password.len(), salt.as_ptr(), salt.len(), PRF_SHA1, 1003, k.0.as_mut_ptr(), 16) };
    (r == 0).then_some(k)
}

/// AES-128-CBC with an IV of 16 spaces. None on any CommonCrypto error (bad padding included).
fn aes(op: u32, opts: u32, key: &Key, data: &[u8]) -> Option<Vec<u8>> {
    let iv = [b' '; 16];
    let mut out = vec![0u8; data.len() + 16];
    let mut moved = 0usize;
    // SAFETY: as above; `out` has room for the input plus one padding block.
    let r = unsafe { CCCrypt(op, AES, opts, key.0.as_ptr().cast(), 16, iv.as_ptr().cast(), data.as_ptr().cast(), data.len(), out.as_mut_ptr().cast(), out.len(), &mut moved) };
    if r != 0 {
        wipe(&mut out);
        return None;
    }
    out.truncate(moved);
    Some(out)
}

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut md = [0u8; 32];
    // SAFETY: `data` is live for its length, `md` holds 32 bytes. Cookie hosts are far below u32::MAX.
    unsafe { CC_SHA256(data.as_ptr().cast(), data.len() as u32, md.as_mut_ptr()) };
    md
}

/// Selftest and unit tests: make a "v10" value the way Brave does.
#[cfg(any(test, feature = "selftest"))]
pub fn encrypt_v10(key: &Key, plain: &[u8]) -> Vec<u8> {
    let mut v = b"v10".to_vec();
    v.extend(aes(ENCRYPT, PKCS7, key, plain).expect("encrypt"));
    v
}

/// Selftest and unit tests: the plaintext Brave writes (version 24 and later): SHA-256 of the host, then the value.
#[cfg(any(test, feature = "selftest"))]
pub fn plain_for(host: &str, value: &str) -> Vec<u8> {
    let mut p = sha256(host.as_bytes()).to_vec();
    p.extend_from_slice(value.as_bytes());
    p
}

/// The oldest database version Iron reads. From 24 every value starts with SHA-256 of its host,
/// which ties a value to its row. Older files are refused whole.
pub const MIN_VERSION: i64 = 24;
pub const TOO_OLD: &str = "This Brave profile is too old to import.";
/// Limits. Anything over one is skipped and counted (the file size refuses the whole import).
const MAX_FILE: u64 = 64 * 1024 * 1024;
const MAX_ROWS: i64 = 20_000;
pub(crate) const MAX_NAME_VALUE: usize = 4096;
pub(crate) const MAX_PATH: usize = 1024;
const MAX_HOST: usize = 253;

/// Decrypt one "v10" value. The plaintext must start with SHA-256 of `host`, or the row is refused.
/// None for anything that does not decrypt cleanly.
pub fn decrypt(key: &Key, enc: &[u8], host: &str) -> Option<String> {
    let body = enc.strip_prefix(b"v10")?;
    if body.is_empty() || body.len() % 16 != 0 {
        return None;
    }
    // Padding checked here: CommonCrypto's PKCS7 option passes some bad padding (a last byte of 0).
    let mut plain = aes(DECRYPT, 0, key, body)?;
    let pad = usize::from(*plain.last()?);
    if !(1..=16).contains(&pad) || plain.len() < pad || plain[plain.len() - pad..].iter().any(|b| usize::from(*b) != pad) {
        wipe(&mut plain);
        return None;
    }
    plain.truncate(plain.len() - pad);
    if plain.len() < 32 || plain[..32] != sha256(host.as_bytes()) {
        wipe(&mut plain);
        return None;
    }
    plain.drain(..32);
    String::from_utf8(plain).ok()
}

/// Chromium time (microseconds since 01/01/1601 UTC) to Unix seconds. None for 0 or less.
pub fn chromium_to_unix(us: i64) -> Option<f64> {
    (us > 0).then(|| us as f64 / 1_000_000.0 - EPOCH_1601)
}

/// A cookie ready for WebKit. `expires` None means a session cookie.
#[derive(Debug, Clone, PartialEq)]
pub struct Cookie {
    pub domain: String,
    pub name: String,
    pub value: String,
    pub path: String,
    pub expires: Option<f64>,
    pub secure: bool,
    pub http_only: bool,
    /// Chromium's numbers: 1 lax, 2 strict, anything else none.
    pub same_site: i64,
}

/// One row as stored. Columns are read by name, so a missing or wrongly typed one fails the row.
#[derive(Debug, Clone, Default)]
pub struct Raw {
    pub host: String,
    pub name: String,
    pub enc: Vec<u8>,
    pub path: String,
    pub expires_us: i64,
    pub secure: bool,
    pub http_only: bool,
    pub has_expires: bool,
    pub same_site: i64,
    /// CHIPS partition (top_frame_site_key). Partitioned cookies are skipped: WebKit has no
    /// public way to keep them partitioned, and unpartitioned they would follow Ali across sites.
    pub partition: String,
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Ok(Cookie),
    Expired,
    Skip,
}

/// A name, value or path WebKit could turn into a broken header: control characters anywhere,
/// and ';' in the name or value. Chromium never stores these; a bad file could.
pub(crate) fn clean(s: &str, semicolon_ok: bool) -> bool {
    !s.chars().any(|c| c.is_control() || (!semicolon_ok && c == ';'))
}

/// A cookie host: at most 253 characters of letters, digits, '-' and '.', with an optional leading
/// dot (a domain cookie), never on an IP address. Without the dot it must not be a public suffix
/// (".com", ".co.uk") and must have a registrable domain: WebKit's setCookie keeps such cookies
/// (seen in the selftest), and one would go to every site under that suffix.
pub fn host_ok(host: &str) -> bool {
    let bare = host.strip_prefix('.').unwrap_or(host);
    let ip = bare.parse::<std::net::Ipv4Addr>().is_ok();
    let shape = host.len() <= MAX_HOST
        && !bare.is_empty()
        && bare.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
        && !bare.starts_with('.')
        && !bare.ends_with('.')
        && !bare.contains("..");
    if !shape {
        return false;
    }
    if ip {
        return !host.starts_with('.'); // host-only IP cookies only
    }
    let lower = bare.to_ascii_lowercase();
    psl::domain_str(&lower).is_some() && psl::suffix_str(&lower) != Some(lower.as_str())
}

pub fn to_cookie(r: &Raw, key: &Key, now: f64) -> Outcome {
    // Only encrypted rows: a plain value has no host hash tying it to its row.
    if !host_ok(&r.host) || !r.partition.is_empty() || r.enc.is_empty() {
        return Outcome::Skip;
    }
    let Some(value) = decrypt(key, &r.enc, &r.host) else { return Outcome::Skip };
    let expires = if r.has_expires { chromium_to_unix(r.expires_us) } else { None };
    if expires.is_some_and(|t| t <= now) {
        return Outcome::Expired;
    }
    let path = if r.path.is_empty() { "/".to_string() } else { r.path.clone() };
    if !clean(&r.name, false) || !clean(&value, false) || !clean(&path, true) || r.name.len() + value.len() > MAX_NAME_VALUE || path.len() > MAX_PATH {
        return Outcome::Skip;
    }
    Outcome::Ok(Cookie { domain: r.host.clone(), name: r.name.clone(), value, path, expires, secure: r.secure, http_only: r.http_only, same_site: r.same_site })
}

/// None if any column is missing or has the wrong type.
fn read_raw(row: &rusqlite::Row) -> Option<Raw> {
    use rusqlite::types::ValueRef;
    // Only a missing column means unpartitioned (older files). If it exists it must be TEXT (NULL,
    // a number or a blob skip the row).
    let partition = match row.get_ref("top_frame_site_key") {
        Ok(ValueRef::Text(t)) => String::from_utf8(t.to_vec()).ok()?,
        Err(rusqlite::Error::InvalidColumnName(_)) => String::new(),
        _ => return None,
    };
    let int = |c: &str| row.get::<_, i64>(c).ok();
    Some(Raw {
        host: row.get("host_key").ok()?,
        name: row.get("name").ok()?,
        enc: row.get("encrypted_value").ok()?,
        path: row.get("path").ok()?,
        expires_us: int("expires_utc")?,
        secure: int("is_secure")? != 0,
        http_only: int("is_httponly")? != 0,
        has_expires: int("has_expires")? != 0,
        same_site: int("samesite")?,
        partition,
    })
}

/// Most time SQLite may spend on one import. The progress handler stops any statement after it,
/// so a crafted file cannot keep a query running forever.
const BUDGET: std::time::Duration = std::time::Duration::from_secs(2);

/// The time limit on a connection, removed again when this guard drops (on every path, a panic too).
/// It is cooperative: SQLite calls the handler every 10,000 steps, so it stops runaway queries, not
/// one slow disk read.
struct Limited<'a>(&'a mut rusqlite::Connection);
impl std::ops::Deref for Limited<'_> {
    type Target = rusqlite::Connection;
    fn deref(&self) -> &rusqlite::Connection {
        self.0
    }
}
impl Drop for Limited<'_> {
    fn drop(&mut self) {
        let _ = self.0.progress_handler(0, None::<fn() -> bool>);
    }
}

/// Stop every statement on `conn` once `budget` has passed from now, until the guard drops.
fn limit_time(conn: &mut rusqlite::Connection, budget: std::time::Duration) -> Limited<'_> {
    let deadline = std::time::Instant::now() + budget;
    let _ = conn.progress_handler(10_000, Some(move || std::time::Instant::now() > deadline));
    Limited(conn)
}

/// Rows past the cap, counted as skipped. An error (timeout, corruption) is an error, never 0.
fn rows_over_cap(conn: &rusqlite::Connection) -> Result<usize, String> {
    let total: i64 = conn.query_row("SELECT count(*) FROM cookies", [], |r| r.get(0)).map_err(|_| "Brave's cookie file could not be read.".to_string())?;
    Ok(usize::try_from(total - MAX_ROWS).unwrap_or(0))
}

/// (cookies to set, rows skipped). Expired cookies are dropped and not counted as skipped.
pub fn read_conn(conn: &mut rusqlite::Connection, key: &Key, now: f64) -> Result<(Vec<Cookie>, usize), String> {
    const BAD: &str = "Brave's cookie file could not be read.";
    let conn = limit_time(conn, BUDGET);
    // Real tables only: a view could compute rows from anything.
    for t in ["meta", "cookies"] {
        let kind: Option<String> = conn.query_row("SELECT type FROM sqlite_master WHERE name = ?1", [t], |r| r.get(0)).ok();
        if kind.as_deref() != Some("table") {
            return Err(if t == "meta" { TOO_OLD.into() } else { BAD.into() });
        }
    }
    let version: Option<i64> = conn
        .query_row("SELECT value FROM meta WHERE key = 'version'", [], |r| r.get::<_, rusqlite::types::Value>(0))
        .ok()
        .and_then(|v| match v {
            rusqlite::types::Value::Integer(i) => Some(i),
            rusqlite::types::Value::Text(t) => t.trim().parse().ok(),
            _ => None,
        });
    if version.is_none_or(|v| v < MIN_VERSION) {
        return Err(TOO_OLD.into());
    }
    let mut stmt = conn.prepare(&format!("SELECT * FROM cookies LIMIT {MAX_ROWS}")).map_err(|_| BAD.to_string())?;
    let mut rows = stmt.query([]).map_err(|_| BAD.to_string())?;
    let (mut out, mut skipped) = (vec![], 0usize);
    loop {
        let row = match rows.next() {
            Ok(Some(r)) => r,
            Ok(None) => break,
            Err(_) => return Err(BAD.into()), // a corrupt page: stop, nothing half-read is set
        };
        match read_raw(row).map(|r| to_cookie(&r, key, now)) {
            Some(Outcome::Ok(c)) => out.push(c),
            Some(Outcome::Expired) => {}
            Some(Outcome::Skip) | None => skipped += 1,
        }
    }
    drop(rows);
    drop(stmt);
    skipped += rows_over_cap(&conn)?;
    Ok((out, skipped))
}

/// A private 0700 folder holding the copy. Removed when dropped, whatever happened. `_lock` holds an
/// exclusive flock on its "lock" file for the whole import, so the launch cleanup of another Iron
/// never deletes a live copy (even if the Keychain prompt stays open for hours).
pub struct Copy(PathBuf, #[allow(dead_code)] std::fs::File, &'static str);
impl Drop for Copy {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
impl Copy {
    pub fn db(&self) -> PathBuf {
        self.0.join(self.2)
    }
}

extern "C" {
    fn flock(fd: i32, op: i32) -> i32;
}
const LOCK_EX: i32 = 2;
const LOCK_NB: i32 = 4;

/// Take an exclusive flock on `f`. `wait` false: fail at once if someone holds it.
fn lock(f: &std::fs::File, wait: bool) -> bool {
    use std::os::fd::AsRawFd;
    // SAFETY: a valid open fd; flock only changes the lock.
    unsafe { flock(f.as_raw_fd(), if wait { LOCK_EX } else { LOCK_EX | LOCK_NB }) == 0 }
}

extern "C" {
    fn getuid() -> u32;
    fn kill(pid: i32, sig: i32) -> i32;
}
fn my_uid() -> u32 {
    // SAFETY: getuid cannot fail.
    unsafe { getuid() }
}

/// Our own temp folder (/var/folders/.../T): a real folder, ours, writable by no one else.
fn temp_base() -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let base = crate::mac::user_temp_dir()?;
    let m = std::fs::symlink_metadata(&base).ok()?;
    (m.is_dir() && m.uid() == my_uid() && m.mode() & 0o022 == 0).then_some(base)
}

// libSystem calls for the no-follow copy. Flag values from macOS sys/fcntl.h.
extern "C" {
    fn open(path: *const std::ffi::c_char, flags: i32, ...) -> i32;
    fn openat(dir: i32, path: *const std::ffi::c_char, flags: i32, ...) -> i32;
}
const O_RDONLY: i32 = 0;
const O_NONBLOCK: i32 = 0x0004;
const O_NOFOLLOW: i32 = 0x0100;
const O_DIRECTORY: i32 = 0x0010_0000;
const O_CLOEXEC: i32 = 0x0100_0000;

/// `open` or `openat` as an owned File. `dir` None: `path` as is.
fn open_raw(dir: Option<&std::fs::File>, path: &std::ffi::CStr, flags: i32) -> std::io::Result<std::fs::File> {
    use std::os::fd::{AsRawFd, FromRawFd};
    // SAFETY: `path` is a valid C string; a returned fd >= 0 is new and owned by the File.
    let fd = unsafe {
        match dir {
            Some(d) => openat(d.as_raw_fd(), path.as_ptr(), flags | O_CLOEXEC),
            None => open(path.as_ptr(), flags | O_CLOEXEC),
        }
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { std::fs::File::from_raw_fd(fd) })
}

/// Copy `<profile>/Cookies` and its -wal, -shm and -journal files (if any) into a new private
/// folder. The profile folder is opened once without following a symlink, and each file is opened
/// relative to that handle (openat), also without following one, and non-blocking so a FIFO cannot
/// hang the open. fstat on the handle must say regular file. At most 64 MB in all. Brave's files
/// are only read. The copy holds Brave's encrypted database, so it lives in a 0700 folder.
pub fn copy_db(profile: &Path) -> Result<Copy, String> {
    copy_named(profile, "Cookies")
}

/// `copy_db` for any one file of the profile (Cookies, History, Bookmarks) and its side files.
fn copy_named(profile: &Path, file: &'static str) -> Result<Copy, String> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let not_real = || "Brave's profile folder is not a real folder.".to_string();
    let cpath = std::ffi::CString::new(profile.as_os_str().as_bytes()).map_err(|_| not_real())?;
    let dir = open_raw(None, &cpath, O_RDONLY | O_DIRECTORY | O_NOFOLLOW).map_err(|_| not_real())?;
    let base = temp_base().ok_or("Iron has no private temp folder.")?;
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let out = base.join(format!("iron-brave-{}-{nanos}", std::process::id()));
    // create (not create_all): fails if the folder already exists, so no one can plant it first.
    std::fs::DirBuilder::new().mode(0o700).create(&out).map_err(|_| "Iron could not make a private temp folder.".to_string())?;
    let lock_file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(out.join("lock"));
    let lock_file = match lock_file {
        Ok(f) if lock(&f, true) => f,
        _ => {
            let _ = std::fs::remove_dir_all(&out);
            return Err("Iron could not make a private temp folder.".into());
        }
    };
    let copy = Copy(out, lock_file, file);
    let what = if file == "Cookies" { "cookie".to_string() } else { file.to_string() };
    let mut total = 0u64;
    let big = format!("Brave's {what} file is larger than 64 MB, so Iron did not import it.");
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let name = format!("{file}{suffix}");
        let cname = std::ffi::CString::new(name.as_str()).expect("no NUL in a fixed name");
        let src = match open_raw(Some(&dir), &cname, O_RDONLY | O_NOFOLLOW | O_NONBLOCK) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !suffix.is_empty() => continue,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(format!("Brave's {what} file was not found.")),
            Err(_) => return Err(format!("Brave's {what} file could not be opened (it may be a link).")),
        };
        // fstat: S_ISREG only. A FIFO, device or folder is refused before any read. (O_NONBLOCK has
        // no effect on reads of a regular file, so it can stay set.)
        let m = src.metadata().map_err(|_| format!("Brave's {what} file could not be read."))?;
        if !m.is_file() {
            return Err(format!("Brave's {what} file is not a regular file."));
        }
        if total + m.len() > MAX_FILE {
            return Err(big);
        }
        let mut dst = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(copy.0.join(&name)).map_err(|_| format!("Iron could not copy Brave's {what} file."))?;
        // take: the file may grow while it is copied; never copy past the cap.
        let n = std::io::copy(&mut std::io::Read::take(&src, MAX_FILE - total + 1), &mut dst).map_err(|_| format!("Iron could not copy Brave's {what} file."))?;
        total += n;
        if total > MAX_FILE {
            return Err(big);
        }
    }
    Ok(copy)
}

/// The pid in a copy folder's name (`iron-brave-<pid>-<nanos>`), if it is one.
fn folder_pid(name: &str) -> Option<i32> {
    let (pid, nanos) = name.strip_prefix("iron-brave-")?.split_once('-')?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(pid) || !digits(nanos) {
        return None;
    }
    pid.parse::<i32>().ok().filter(|&p| p > 0)
}

/// At launch: copies left by an Iron that died mid-import are removed, and any of our copies older
/// than an hour whatever the pid (an import never takes that long). Only real folders (never a
/// symlink) owned by us, in our own private temp folder. A folder whose "lock" is held (a live
/// import) is always kept.
pub fn remove_stale() {
    use std::os::unix::fs::MetadataExt;
    let Some(base) = temp_base() else { return };
    let Ok(entries) = std::fs::read_dir(&base) else { return };
    for e in entries.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(folder_pid) else { continue };
        // SAFETY: signal 0 only asks whether the process exists. EPERM (1): it exists.
        let alive = unsafe { kill(pid, 0) } == 0 || std::io::Error::last_os_error().raw_os_error() == Some(1);
        let p = e.path();
        let Ok(m) = std::fs::symlink_metadata(&p) else { continue };
        if !m.is_dir() || m.uid() != my_uid() {
            continue;
        }
        let old = m.modified().ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age > std::time::Duration::from_secs(3600));
        if !(old || (pid != std::process::id() as i32 && !alive)) {
            continue;
        }
        // Held while removing, so an import cannot take the folder meanwhile. No lock file (a crash
        // before it was made): the age and pid rules decide.
        let cpath = std::ffi::CString::new(std::os::unix::ffi::OsStrExt::as_bytes(p.join("lock").as_os_str())).ok();
        let held = match cpath.map(|c| open_raw(None, &c, O_RDONLY | O_NOFOLLOW | O_NONBLOCK)) {
            Some(Ok(f)) => {
                if !lock(&f, false) {
                    continue; // a live import holds it
                }
                Some(f)
            }
            Some(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => None,
            _ => continue, // a symlink or anything odd: leave it
        };
        let _ = std::fs::remove_dir_all(&p);
        drop(held);
    }
}

/// Read the copied database. The copy is ours, so SQLite may roll back a hot journal in it.
pub fn read_copy(copy: &Copy, key: &Key) -> Result<(Vec<Cookie>, usize), String> {
    let mut conn = rusqlite::Connection::open_with_flags(copy.db(), rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .map_err(|_| "Brave's cookie file could not be opened.".to_string())?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
    read_conn(&mut conn, key, now)
}

// Security.framework and CoreFoundation, for the Keychain read. Iron itself asks, so the macOS
// prompt names Iron and an "Always Allow" goes to Iron only.
#[repr(C)]
struct CfCallbacks {
    _opaque: [u8; 0],
}
#[link(name = "Security", kind = "framework")]
extern "C" {
    static kSecClass: *const c_void;
    static kSecClassGenericPassword: *const c_void;
    static kSecAttrService: *const c_void;
    static kSecReturnData: *const c_void;
    static kSecMatchLimit: *const c_void;
    static kSecMatchLimitOne: *const c_void;
    fn SecItemCopyMatching(query: *const c_void, result: *mut *const c_void) -> i32;
}
#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFBooleanTrue: *const c_void;
    static kCFTypeDictionaryKeyCallBacks: CfCallbacks;
    static kCFTypeDictionaryValueCallBacks: CfCallbacks;
    fn CFDictionaryCreate(alloc: *const c_void, keys: *const *const c_void, values: *const *const c_void, n: isize, kcb: *const CfCallbacks, vcb: *const CfCallbacks) -> *const c_void;
    fn CFStringCreateWithBytes(alloc: *const c_void, bytes: *const u8, len: isize, encoding: u32, external: u8) -> *const c_void;
    fn CFGetTypeID(cf: *const c_void) -> usize;
    fn CFDataGetTypeID() -> usize;
    fn CFDataGetLength(d: *const c_void) -> isize;
    fn CFDataGetBytePtr(d: *const c_void) -> *const u8;
    fn CFRelease(cf: *const c_void);
}
const UTF8: u32 = 0x0800_0100; // kCFStringEncodingUTF8
const ERR_NOT_FOUND: i32 = -25300; // errSecItemNotFound
const ERR_CANCELLED: i32 = -128; // errSecUserCanceled

/// The "Brave Safe Storage" password, straight from Security.framework. macOS shows its own
/// Keychain prompt and Ali chooses. Nothing is stored; the caller wipes the returned Vec.
fn keychain_password() -> Result<Vec<u8>, String> {
    #[cfg(feature = "selftest")]
    if let Some(h) = test_hooks() {
        return Ok(h.password);
    }
    let service = "Brave Safe Storage";
    // SAFETY: CoreFoundation calls with live pointers; every object we create or get back is released once.
    unsafe {
        let svc = CFStringCreateWithBytes(std::ptr::null(), service.as_ptr(), service.len() as isize, UTF8, 0);
        if svc.is_null() {
            return Err("Iron could not ask the Keychain.".into());
        }
        let keys = [kSecClass, kSecAttrService, kSecReturnData, kSecMatchLimit];
        let vals = [kSecClassGenericPassword, svc, kCFBooleanTrue, kSecMatchLimitOne];
        let query = CFDictionaryCreate(std::ptr::null(), keys.as_ptr(), vals.as_ptr(), 4, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks);
        CFRelease(svc);
        if query.is_null() {
            return Err("Iron could not ask the Keychain.".into());
        }
        let mut out: *const c_void = std::ptr::null();
        let status = SecItemCopyMatching(query, &mut out);
        CFRelease(query);
        if status != 0 || out.is_null() {
            if !out.is_null() {
                CFRelease(out);
            }
            return Err(match status {
                ERR_NOT_FOUND => "Brave's key is not in the Keychain, so there is nothing to import.".into(),
                ERR_CANCELLED => "The Keychain was not unlocked, so Iron imported nothing.".into(),
                _ => "The Keychain did not give Iron Brave's key (Deny was chosen, or it failed).".into(),
            });
        }
        if CFGetTypeID(out) != CFDataGetTypeID() {
            CFRelease(out);
            return Err("The Keychain gave back something unexpected.".into());
        }
        let (ptr, len) = (CFDataGetBytePtr(out), usize::try_from(CFDataGetLength(out)).unwrap_or(0));
        // Copy out and release at once. CFData is immutable, so it is never written to; the caller
        // wipes this Vec after use.
        let pw = if ptr.is_null() { vec![] } else { std::slice::from_raw_parts(ptr, len).to_vec() };
        CFRelease(out);
        Ok(pw)
    }
}

/// Control and bidi characters (which can make a name read as something else) removed, at most 40 left.
fn shown_name(s: &str) -> String {
    let bidi = |c: char| matches!(c, '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}');
    s.chars().filter(|&c| !c.is_control() && !bidi(c)).take(40).collect()
}

/// Brave profiles that have a Cookies file: (folder, name to show). Default first. The real error
/// of reading Brave's folder comes back (macOS blocks other apps' data with PermissionDenied).
fn profiles(root: &Path) -> std::io::Result<Vec<(PathBuf, String)>> {
    let rd = std::fs::read_dir(root)?;
    // Names come from Brave's "Local State" (untrusted text, shown in an alert only).
    let names: serde_json::Value = std::fs::read(root.join("Local State")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let mut out = vec![];
    for e in rd {
        let e = e?;
        let dir = e.file_name().to_string_lossy().to_string();
        if !(dir == "Default" || dir.starts_with("Profile ")) || !e.path().join("Cookies").is_file() {
            continue;
        }
        let shown = shown_name(names["profile"]["info_cache"][&dir]["name"].as_str().unwrap_or(&dir));
        let dir_shown = shown_name(&dir);
        let label = if shown == dir_shown { dir_shown } else { format!("{shown} ({dir_shown})") };
        out.push((e.path(), label));
    }
    out.sort_by_key(|(p, _)| (p.file_name().is_none_or(|n| n != "Default"), p.clone()));
    Ok(out)
}

/// How long the first look into Brave's folder may take. macOS can hold the call while it decides
/// about access to another app's data; Iron then says so instead of waiting in silence.
const PROBE_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

pub const BLOCKED: &str = "macOS blocked Iron from reading Brave's data.";
pub const NONE_FOUND: &str = "No Brave profile with cookies was found.";

#[derive(Debug, PartialEq)]
pub enum Listed {
    Found(Vec<(PathBuf, String)>),
    /// macOS refused (PermissionDenied or "Operation not permitted"), or the call did not return in time.
    Blocked,
    /// No Brave folder, or one with no profile that has cookies.
    None,
    /// Any other error, by kind only.
    Failed(std::io::ErrorKind),
}

fn classify(r: std::io::Result<Vec<(PathBuf, String)>>) -> Listed {
    match r {
        Ok(v) if v.is_empty() => Listed::None,
        Ok(v) => Listed::Found(v),
        // EPERM (1) is what the app-data protection gives; EACCES is plain permissions.
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied || e.raw_os_error() == Some(1) => Listed::Blocked,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Listed::None,
        Err(e) => Listed::Failed(e.kind()),
    }
}

pub const STILL: &str = "macOS is still deciding about access. Try again in a minute.";

pub const STUCK: &str = "macOS has not answered about Brave's folder. Quit and reopen Iron, then try again.";
pub const PROBE_FAILED: &str = "Iron could not look into Brave's folder. Try again.";
/// A look still stuck after this long is not coming back while Iron runs.
const STUCK_AFTER: std::time::Duration = std::time::Duration::from_secs(60);

/// Why a bounded look into Brave's folder gave no answer.
#[derive(Debug, PartialEq)]
pub enum Probe {
    /// It did not answer within the wait (the thread is left to finish on its own).
    Late,
    /// An earlier look is still stuck (started this long ago), so no second thread is started.
    Busy(std::time::Duration),
    /// The helper thread could not start, or the call panicked.
    Failed,
}

/// When the one look into Brave's folder allowed at a time started. A stuck one keeps it until it
/// returns, so stuck threads never pile up.
static PROBING: Mutex<Option<Instant>> = Mutex::new(None);

/// Clears the slot when the look ends: normally, by panic, or because its thread never started.
struct Slot(&'static Mutex<Option<Instant>>);
impl Drop for Slot {
    fn drop(&mut self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// Run `f` on a helper thread and wait at most `wait`. At most one such thread per `slot`: while an
/// earlier one is still stuck in the file system, this returns Busy instead of starting another.
fn bounded<T: Send + 'static>(slot: &'static Mutex<Option<Instant>>, wait: std::time::Duration, f: impl FnOnce() -> T + Send + 'static) -> Result<T, Probe> {
    {
        let mut s = slot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = *s {
            return Err(Probe::Busy(t.elapsed()));
        }
        *s = Some(Instant::now());
    }
    let guard = Slot(slot);
    let (tx, rx) = std::sync::mpsc::channel();
    // A failed spawn drops the closure, and with it the guard and the sender.
    let _ = std::thread::Builder::new().name("iron-brave-probe".into()).spawn(move || {
        let _guard = guard;
        let _ = tx.send(f());
    });
    rx.recv_timeout(wait).map_err(|e| match e {
        RecvTimeoutError::Timeout => Probe::Late,
        RecvTimeoutError::Disconnected => Probe::Failed,
    })
}

/// The message for a look that gave no answer, with a breadcrumb.
fn no_answer(p: Probe) -> String {
    use crate::crumbs::note;
    match p {
        Probe::Busy(d) if d >= STUCK_AFTER => {
            note("brave", "an earlier look into Brave's folder has been stuck over 60 s");
            STUCK.into()
        }
        Probe::Busy(_) => {
            note("brave", "an earlier look into Brave's folder is still stuck");
            STILL.into()
        }
        Probe::Late => {
            note("brave", "a look into Brave's folder did not answer in time");
            STILL.into()
        }
        Probe::Failed => {
            note("brave", "a look into Brave's folder failed to run");
            PROBE_FAILED.into()
        }
    }
}

/// `profiles` under `bounded`. Late counts as Blocked (macOS is holding the read); the rest are errors.
fn list_timed(root: &Path, wait: std::time::Duration) -> Result<Listed, String> {
    let r = root.to_path_buf();
    match bounded(&PROBING, wait, move || profiles(&r)) {
        Ok(r) => Ok(classify(r)),
        Err(Probe::Late) => {
            crate::crumbs::note("brave", "profile list did not answer in time");
            Ok(Listed::Blocked)
        }
        Err(p) => Err(no_answer(p)),
    }
}

/// `same_folder` under `bounded` (canonicalize also reads the protected folder). No answer is an
/// error, never "not Brave's folder".
fn same_folder_timed(picked: &Path, root: &Path, wait: std::time::Duration) -> Result<bool, String> {
    let (p, r) = (picked.to_path_buf(), root.to_path_buf());
    bounded(&PROBING, wait, move || same_folder(&p, &r)).map_err(no_answer)
}

/// Ali picked a folder in the open panel. It must be Brave's folder itself (same canonical path,
/// and not a symlink), so a pick elsewhere is never read as Brave's data.
pub fn same_folder(picked: &Path, root: &Path) -> bool {
    let real = |p: &Path| std::fs::canonicalize(p).ok();
    std::fs::symlink_metadata(picked).is_ok_and(|m| m.is_dir()) && real(picked).is_some() && real(picked) == real(root)
}

fn brave_running() -> bool {
    #[cfg(feature = "selftest")]
    if test_hooks().is_some() {
        return false; // the selftest's fake Brave never runs; Ali's real one must not matter
    }
    let child = {
        let _spawning = crate::spawn_lock(); // see main.rs SPAWN
        std::process::Command::new("/usr/bin/pgrep").args(["-x", "Brave Browser"]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn()
    };
    child.and_then(|mut c| c.wait()).is_ok_and(|s| s.success())
}

fn brave_root() -> Option<PathBuf> {
    #[cfg(feature = "selftest")]
    if let Some(h) = test_hooks() {
        return Some(h.root);
    }
    Some(Path::new(&std::env::var_os("HOME")?).join(BRAVE_DIR))
}

static RUNNING: AtomicBool = AtomicBool::new(false);

/// Clears RUNNING when the import thread ends, also by a panic.
struct Running;
impl Drop for Running {
    fn drop(&mut self) {
        RUNNING.store(false, Ordering::SeqCst);
    }
}

pub const ALREADY: &str = "An import from Brave is already running. Finish or cancel its window first.";

/// The menu click. Runs on its own thread so the menu stays free; one import at a time. A second
/// click while one runs says so.
pub fn start(app: &AppHandle) {
    let app = app.clone();
    if RUNNING.swap(true, Ordering::SeqCst) {
        crate::crumbs::note("brave", "start: an import is already running");
        std::thread::spawn(move || tell(&app, ALREADY));
        return;
    }
    crate::crumbs::note("brave", "start: import thread starting");
    let guard = Running;
    std::thread::spawn(move || {
        let guard = guard;
        let msg = match run(&app) {
            Ok(Some(text)) => Some(text),
            Ok(None) => None, // cancelled
            Err(e) => Some(e),
        };
        crate::crumbs::note("brave", match &msg {
            None => "run: ended, cancelled",
            Some(m) if m.starts_with("Imported ") || m.contains(" failed: ") => "run: ended, imported",
            Some(_) => "run: ended with a message",
        });
        if let Some(m) = &msg {
            // An alert that failed earlier has no text worth showing again; say what happened.
            let shown = if m == ALERT_FAILED { "Iron could not show its import window, so nothing was imported. Try again." } else { m };
            tell(&app, shown);
        }
        drop(guard); // the import is over once its last alert is closed
        #[cfg(feature = "selftest")]
        if let Some(h) = test_hooks() {
            let _ = h.done.send(msg.unwrap_or_default());
        }
    });
}

pub const ALERT_FAILED: &str = "alert failed";

/// An alert whose failure to show is an error (never read as Cancel), so the import stops and the
/// last message gets its own fallback in `start`.
fn ask(app: &AppHandle, title: &str, text: &str, buttons: &[&str]) -> Result<Option<usize>, String> {
    crate::mac::cookies::alert(app, title, text, buttons).map_err(|_| ALERT_FAILED.to_string())
}

/// The last message of an import. If the alert cannot show, try once more, then ask macOS for
/// attention (the Dock icon bounces) and log "alert failed": never nothing at all.
fn tell(app: &AppHandle, text: &str) {
    use crate::mac::cookies::{alert, request_attention};
    if alert(app, "Import from Brave", text, &[]).is_ok() {
        return;
    }
    std::thread::sleep(std::time::Duration::from_millis(500));
    if alert(app, "Import from Brave", text, &[]).is_ok() {
        return;
    }
    crate::crumbs::note("alert", ALERT_FAILED);
    request_attention(app);
}

/// Find the profile folder to import, asking Ali where needed. None: he cancelled (or a message is due).
fn pick_profile(app: &AppHandle) -> Result<Option<PathBuf>, String> {
    use crate::mac::cookies::{choose_folder, open_privacy_pane};
    let alert = ask;
    let root = brave_root().ok_or("no home folder")?;
    let mut listed = list_timed(&root, PROBE_WAIT)?;
    crate::crumbs::note("brave", &format!("run: profile list: {}", label(&listed)));
    if listed == Listed::Blocked {
        let text = "Choose Brave's folder in the next window to let Iron read it. It is already selected: click Open.";
        match alert(app, BLOCKED, text, &["Choose Brave Folder\u{2026}"])? {
            Some(0) => {}
            _ => return Ok(None),
        }
        let Some(picked) = choose_folder(app, root.parent().unwrap_or(&root), "Choose Brave's folder (Brave-Browser) so Iron can read its cookies.") else { return Ok(None) };
        if !same_folder_timed(&picked, &root, PROBE_WAIT)? {
            crate::crumbs::note("brave", "run: the chosen folder is not Brave's folder");
            return Err("That is not Brave's folder (Library > Application Support > BraveSoftware > Brave-Browser), so Iron imported nothing.".into());
        }
        listed = list_timed(&root, PROBE_WAIT)?;
        crate::crumbs::note("brave", &format!("run: profile list after the pick: {}", label(&listed)));
        if listed == Listed::Blocked {
            let text = "Add Iron under System Settings > Privacy & Security > Full Disk Access, then choose File > Import from Brave again.";
            if alert(app, BLOCKED, text, &["Open Full Disk Access"])? == Some(0) {
                open_privacy_pane();
            }
            return Ok(None);
        }
    }
    let list = match listed {
        Listed::Found(v) => v,
        Listed::None => return Err(NONE_FOUND.into()),
        Listed::Blocked => return Err(BLOCKED.into()),
        Listed::Failed(_) => return Err("Iron could not read Brave's folder.".into()),
    };
    if list.len() == 1 {
        return Ok(Some(list[0].0.clone()));
    }
    let shown: Vec<&str> = list.iter().take(10).map(|(_, l)| l.as_str()).collect();
    match alert(app, "Import from Brave", "Which Brave profile?", &shown)? {
        Some(i) if i < shown.len() => Ok(Some(list[i].0.clone())),
        _ => Ok(None),
    }
}

/// For the log: the outcome without names or paths.
fn label(l: &Listed) -> String {
    match l {
        Listed::Found(v) => format!("{} profile(s)", v.len()),
        Listed::Blocked => "blocked".into(),
        Listed::None => "none".into(),
        Listed::Failed(k) => format!("failed ({k:?})"),
    }
}

/// The cookie part: copy, Keychain, decrypt, hand to WebKit. (set, skipped).
fn import_cookies(app: &AppHandle, profile: &Path) -> Result<(usize, usize), String> {
    use crate::crumbs::note;
    let copy = copy_db(profile).inspect_err(|_| note("brave", "run: copy failed"))?;
    note("brave", "run: copied, asking the Keychain");
    let mut pw = keychain_password().inspect_err(|_| note("brave", "run: Keychain gave no key"))?;
    note("brave", "run: Keychain answered");
    let key = derive_key(&pw);
    wipe(&mut pw);
    let key = key.ok_or("Iron could not derive Brave's key.")?;
    let (cookies, skipped) = read_copy(&copy, &key).inspect_err(|_| note("brave", "run: reading the copy failed"))?;
    note("brave", &format!("run: read {} cookies, skipped {skipped}", cookies.len()));
    drop(key);
    drop(copy);
    let (set, failed) = crate::mac::cookies::set_all(app, cookies)?;
    note("brave", &format!("run: set {set}, refused {failed}"));
    Ok((set, skipped + failed))
}

/// One part of the import that may be absent: None if the file is not in the profile at all
/// (older or fresh profiles), so the alert does not mention it.
fn present(profile: &Path, file: &str) -> bool {
    std::fs::symlink_metadata(profile.join(file)).is_ok()
}

/// The history part. Only counts reach the log.
fn import_history(app: &AppHandle, profile: &Path) -> Result<usize, String> {
    use tauri::Manager;
    let copy = copy_named(profile, "History")?;
    let rows = read_history(&copy.db(), crate::db::now_ms())?;
    drop(copy);
    let n = app.state::<crate::db::Db>().run(|c| merge_history(c, &rows))?;
    crate::crumbs::note("brave", &format!("run: history read {}, merged {n}", rows.len()));
    Ok(n)
}

/// The bookmarks part. Goes through `bookmarks::add`, the writer behind the add_bookmark command,
/// and tells sync once at the end, as that command does after each add.
fn import_bookmarks(app: &AppHandle, profile: &Path) -> Result<(usize, usize, bool), String> {
    use tauri::Manager;
    let copy = copy_named(profile, "Bookmarks")?;
    let (items, folders, mut skipped, cut) = read_bookmarks(&copy.db(), crate::db::now_ms())?;
    drop(copy);
    let items: Vec<_> = items.into_iter().map(|b| (b.url, b.title, b.added_ms, b.folder)).collect();
    let deadline = std::time::Instant::now() + BOOKMARK_BUDGET;
    let (added, over) = app.state::<crate::db::Db>().run(|c| crate::bookmarks::add_batch(c, &items, &folders, IMPORT_FOLDER, deadline))?;
    skipped += over;
    if added > 0 {
        crate::sync_app::changed(app);
    }
    crate::crumbs::note("brave", &format!("run: bookmarks added {added}, skipped {skipped}"));
    Ok((added, skipped, cut))
}

/// The alert text. Cookies keep their old wording. History and Bookmarks are added only when the
/// profile has that file; a part that failed says so (the reason has no paths or page text).
fn summary(cookies: &Result<(usize, usize), String>, history: Option<&Result<usize, String>>, bookmarks: Option<&Result<(usize, usize, bool), String>>) -> String {
    let mut s = match cookies {
        Ok((n, m)) => format!("Imported {n} cookies from Brave. Skipped {m}."),
        Err(e) => format!("Cookies failed: {e}"),
    };
    match history {
        Some(Ok(n)) => s.push_str(&format!(" History: {n} entries.")),
        Some(Err(e)) => s.push_str(&format!(" History failed: {e}")),
        None => {}
    }
    match bookmarks {
        Some(Ok((n, m, cut))) => {
            s.push_str(&format!(" Bookmarks: {n} added, {m} skipped."));
            if *cut {
                s.push_str(" Import stopped at the size limit; some bookmarks were not imported.");
            }
        }
        Some(Err(e)) => s.push_str(&format!(" Bookmarks failed: {e}")),
        None => {}
    }
    s
}

/// Ok(Some(text)): the final message. Ok(None): cancelled.
fn run(app: &AppHandle) -> Result<Option<String>, String> {
    use crate::crumbs::note;
    let alert = ask;
    // Brave keeps recent cookie changes in memory and writes them later, so a copy taken while it
    // runs can miss the newest ones. Ask Ali to quit it instead of importing a partial set.
    if brave_running() {
        note("brave", "run: Brave is running");
        return Err("Quit Brave first, so every cookie is saved to disk. Then choose File > Import from Brave again.".into());
    }
    note("brave", "run: Brave is not running");
    let Some(profile) = pick_profile(app)? else { return Ok(None) };
    let notice = "Iron will copy your Brave cookies (so you stay signed in), history and bookmarks.\nWhen macOS asks, choose Allow.";
    if alert(app, "Import from Brave", notice, &["Import"])? != Some(0) {
        return Ok(None);
    }
    // Each part is on its own: one failing never stops the others.
    let cookies = import_cookies(app, &profile);
    let history = present(&profile, "History").then(|| import_history(app, &profile));
    let bookmarks = present(&profile, "Bookmarks").then(|| import_bookmarks(app, &profile));
    if history.is_none() && bookmarks.is_none() {
        return cookies.map(|(n, m)| Some(summary(&Ok((n, m)), None, None)));
    }
    Ok(Some(summary(&cookies, history.as_ref(), bookmarks.as_ref())))
}

// ---- History and bookmarks ----

/// Most history rows read (newest first) and bookmark nodes walked.
const MAX_HISTORY: i64 = 50_000;
const MAX_URL_CHARS: usize = crate::nav::MAX_INPUT;
const MAX_NODES: usize = 200_000;
/// Most bytes of the Bookmarks file read.
const MAX_BOOKMARKS_FILE: u64 = 32 * 1024 * 1024;
/// Most time the bookmark merge may take, counted between items; the whole merge is one transaction.
const BOOKMARK_BUDGET: std::time::Duration = std::time::Duration::from_secs(20);
const HISTORY_BUDGET: std::time::Duration = std::time::Duration::from_secs(10);
const BAD_HISTORY: &str = "Brave's history file could not be read.";
const BAD_BOOKMARKS: &str = "Brave's bookmarks file could not be read.";

/// Chromium microseconds since 1601 to Unix milliseconds. None for 0 or less, or a date before 1970.
fn chromium_to_ms(us: i64) -> Option<i64> {
    (us / 1000).checked_sub(11_644_473_600_000).filter(|&ms| ms > 0)
}

#[derive(Debug, PartialEq)]
struct HistoryRow {
    url: String,
    title: String,
    visits: i64,
    last_ms: i64,
}

/// Read the copied History database (read-only). Bad rows are dropped: not http(s), not
/// `recordable`, no valid time. A visit time in the future is skipped.
fn read_history(db: &Path, now_ms: i64) -> Result<Vec<HistoryRow>, String> {
    let mut conn = rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX).map_err(|_| BAD_HISTORY.to_string())?;
    history_rows(&mut conn, now_ms)
}

fn history_rows(conn: &mut rusqlite::Connection, now_ms: i64) -> Result<Vec<HistoryRow>, String> {
    // The file is untrusted: no value, statement or expression may grow big (a generated column such
    // as hex(zeroblob(N)) would otherwise allocate N bytes per row). Over a limit, the read fails.
    use rusqlite::limits::Limit::*;
    for (l, v) in [(SQLITE_LIMIT_LENGTH, 1 << 20), (SQLITE_LIMIT_SQL_LENGTH, 1 << 17), (SQLITE_LIMIT_COLUMN, 64), (SQLITE_LIMIT_EXPR_DEPTH, 32), (SQLITE_LIMIT_COMPOUND_SELECT, 8), (SQLITE_LIMIT_FUNCTION_ARG, 16), (SQLITE_LIMIT_ATTACHED, 0)] {
        conn.set_limit(l, v).map_err(|_| BAD_HISTORY.to_string())?;
    }
    let conn = limit_time(conn, HISTORY_BUDGET);
    // A real table only (not a view), with no generated or hidden column.
    let kind: Option<String> = conn.query_row("SELECT type FROM sqlite_master WHERE name = 'urls'", [], |r| r.get(0)).ok();
    if kind.as_deref() != Some("table") {
        return Err(BAD_HISTORY.into());
    }
    let hidden: i64 = conn.query_row("SELECT count(*) FROM pragma_table_xinfo('urls') WHERE hidden <> 0", [], |r| r.get(0)).map_err(|_| BAD_HISTORY.to_string())?;
    if hidden != 0 {
        return Err(BAD_HISTORY.into());
    }
    // substr is a second guard: a cut address is longer than `recordable` allows, so it is dropped.
    let mut stmt = conn
        .prepare(&format!("SELECT substr(url, 1, {MAX_URL_CHARS}), substr(title, 1, 300), visit_count, last_visit_time FROM urls ORDER BY last_visit_time DESC LIMIT {MAX_HISTORY}"))
        .map_err(|_| BAD_HISTORY.to_string())?;
    let mut rows = stmt.query([]).map_err(|_| BAD_HISTORY.to_string())?;
    let mut out = vec![];
    loop {
        let row = match rows.next() {
            Ok(Some(r)) => r,
            Ok(None) => break,
            Err(_) => return Err(BAD_HISTORY.into()),
        };
        let (Ok(url), Ok(visits), Ok(time)) = (row.get::<_, String>(0), row.get::<_, i64>(2), row.get::<_, i64>(3)) else { continue };
        let title = row.get::<_, String>(1).unwrap_or_default();
        let Some(ms) = chromium_to_ms(time).filter(|&ms| ms <= now_ms) else { continue }; // a future time is skipped
        if !crate::history::recordable(&url) {
            continue;
        }
        out.push(HistoryRow { url, title: crate::bookmarks::clean_title(&title), visits: visits.clamp(1, 1_000_000), last_ms: ms });
    }
    Ok(out)
}

/// Merge into Iron's history in one transaction. An existing row keeps its larger visit count and
/// its newer time, and its own title unless that is empty: nothing goes down. Importing twice
/// changes nothing. Returns the rows written.
fn merge_history(c: &rusqlite::Connection, rows: &[HistoryRow]) -> rusqlite::Result<usize> {
    let tx = c.unchecked_transaction()?;
    {
        let mut st = tx.prepare(
            "INSERT INTO history (url, title, visit_count, last_visit_ms) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(url) DO UPDATE SET visit_count = max(visit_count, excluded.visit_count),
             last_visit_ms = max(last_visit_ms, excluded.last_visit_ms),
             title = CASE WHEN title = '' THEN excluded.title ELSE title END",
        )?;
        // One visit per row at its last time, unless that visit is already there (so twice adds none).
        let mut vis = tx.prepare(
            "INSERT INTO visits (url_id, at_ms, transition) SELECT id, ?2, 'link' FROM history
             WHERE url = ?1 AND NOT EXISTS (SELECT 1 FROM visits WHERE url_id = history.id AND at_ms = ?2)",
        )?;
        for r in rows {
            st.execute(rusqlite::params![r.url, r.title, r.visits, r.last_ms])?;
            vis.execute(rusqlite::params![r.url, r.last_ms])?;
        }
    }
    tx.commit()?;
    Ok(rows.len())
}

#[derive(Debug, PartialEq)]
struct BookmarkItem {
    url: String,
    title: String,
    added_ms: i64,
    /// Its folder: an index into the file's folder list; None is directly in the import's own folder.
    folder: Option<usize>,
}

/// The folders of the file, as the source has them (same-named ones stay separate entries).
type Folders = Vec<crate::bookmarks::ImportFolder>;

/// The one new top-level folder an import goes into (Chrome does the same).
const IMPORT_FOLDER: &str = "Imported from Brave";

/// Read the copied Bookmarks file: at most 32 MB. (items, folders, skipped).
fn read_bookmarks(file: &Path, now_ms: i64) -> Result<(Vec<BookmarkItem>, Folders, usize, bool), String> {
    let mut bytes = vec![];
    let f = std::fs::File::open(file).map_err(|_| BAD_BOOKMARKS.to_string())?;
    std::io::Read::read_to_end(&mut std::io::Read::take(f, MAX_BOOKMARKS_FILE + 1), &mut bytes).map_err(|_| BAD_BOOKMARKS.to_string())?;
    if bytes.len() as u64 > MAX_BOOKMARKS_FILE {
        return Err("Brave's bookmarks file is larger than 32 MB, so Iron did not import it.".into());
    }
    parse_bookmarks(&bytes, now_ms)
}

/// The bookmarks under `kids` (a folder's children), counted for the skipped total of a folder that is too
/// deep. Each node counts once in `seen`. The bool is true if the node budget ran out before the end.
fn count_urls(kids: &[serde_json::Value], seen: &mut usize, max: usize) -> (usize, bool) {
    let (mut stack, mut n) = (kids.iter().collect::<Vec<_>>(), 0);
    while let Some(x) = stack.pop() {
        *seen += 1;
        if *seen > max {
            return (n, true);
        }
        match x.get("type").and_then(|t| t.as_str()) {
            Some("url") => n += 1,
            Some("folder") => stack.extend(x.get("children").and_then(|c| c.as_array()).into_iter().flatten()),
            _ => {}
        }
    }
    (n, false)
}

/// Read the three roots (bar, other, synced) with their folders, exactly as the source has them: the
/// bar's contents go straight into the import's folder, Other bookmarks and Mobile bookmarks become
/// folders of those names in it. Folder names are cleaned (a bad one is "Untitled folder") but never
/// merged. The depth limit is on folders (the import's folder counts as the first): a bookmark inside a
/// folder at the limit is imported, one inside a folder past it is skipped and counted. A bad bookmark (no
/// url, not an http(s) address, bad title) is skipped and counted. The last value is true if the node
/// budget (`MAX_NODES`) ran out: the rest of the file was not read, so the import is incomplete.
fn parse_bookmarks(bytes: &[u8], now_ms: i64) -> Result<(Vec<BookmarkItem>, Folders, usize, bool), String> {
    parse_with(bytes, now_ms, MAX_NODES)
}

fn parse_with(bytes: &[u8], now_ms: i64, max_nodes: usize) -> Result<(Vec<BookmarkItem>, Folders, usize, bool), String> {
    use crate::bookmarks::ImportFolder;
    let mut cut = false;
    let v: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| BAD_BOOKMARKS.to_string())?;
    let roots = v.get("roots").and_then(|r| r.as_object()).ok_or(BAD_BOOKMARKS)?;
    let (mut out, mut folders, mut skipped, mut seen) = (vec![], Vec::<ImportFolder>::new(), 0usize, 0usize);
    // (node, parent folder, folders between the import's folder and this node)
    let mut stack: Vec<(&serde_json::Value, Option<usize>, usize)> = vec![];
    for (name, label) in [("synced", Some("Mobile bookmarks")), ("other", Some("Other bookmarks")), ("bookmark_bar", None)] {
        let Some(kids) = roots.get(name).and_then(|n| n.get("children")).and_then(|c| c.as_array()).filter(|k| !k.is_empty()) else { continue };
        let (parent, level) = match label {
            Some(l) => {
                folders.push(ImportFolder { parent: None, name: l.to_string(), keep: false });
                (Some(folders.len() - 1), 1)
            }
            None => (None, 0),
        };
        stack.extend(kids.iter().rev().map(|k| (k, parent, level))); // popped last-first, so the bar comes out first
    }
    while let Some((node, parent, level)) = stack.pop() {
        seen += 1;
        if seen > max_nodes {
            skipped += 1;
            cut = true;
            break;
        }
        match node.get("type").and_then(|t| t.as_str()) {
            Some("folder") => {
                if level + 2 > crate::bookmarks::MAX_FOLDER_DEPTH {
                    let (n, ran_out) = count_urls(node.get("children").and_then(|c| c.as_array()).map_or(&[][..], |k| &k[..]), &mut seen, max_nodes);
                    skipped += n;
                    if ran_out {
                        cut = true;
                        break;
                    }
                    continue;
                }
                let kids = node.get("children").and_then(|c| c.as_array());
                let name = crate::bookmarks::import_name(node.get("name").and_then(|n| n.as_str()).unwrap_or(""));
                folders.push(ImportFolder { parent, name, keep: kids.is_none_or(|k| k.is_empty()) });
                let me = Some(folders.len() - 1);
                // Reversed so the file's order is kept.
                stack.extend(kids.into_iter().flatten().rev().map(|k| (k, me, level + 1)));
            }
            Some("url") => match bookmark_item(node, now_ms, parent) {
                Some(b) => out.push(b),
                _ => skipped += 1,
            },
            _ => skipped += 1,
        }
    }
    Ok((out, folders, skipped, cut))
}

fn bookmark_item(node: &serde_json::Value, now_ms: i64, folder: Option<usize>) -> Option<BookmarkItem> {
    let url = node.get("url")?.as_str()?;
    let name = node.get("name").and_then(|n| n.as_str()).unwrap_or("");
    // Over-long names are cut by clean_title; an empty one becomes the address, as add_bookmark does.
    let title = crate::bookmarks::clean_title(if name.trim().is_empty() { url } else { name });
    if !crate::history::recordable(url) || crate::bookmarks::valid(url, &title).is_err() {
        return None;
    }
    let added = node.get("date_added").and_then(|d| d.as_str()).and_then(|d| d.parse::<i64>().ok()).and_then(chromium_to_ms).map_or(now_ms, |ms| ms.min(now_ms));
    Some(BookmarkItem { url: url.to_string(), title, added_ms: added, folder })
}

/// Selftest hooks: a fake Brave folder and a test password (no Keychain), scripted answers for the
/// alerts and the open panel (nothing is shown, so focus is never taken), the texts shown, and a
/// channel for the final message.
#[cfg(feature = "selftest")]
#[derive(Clone)]
pub struct TestHooks {
    pub root: PathBuf,
    pub password: Vec<u8>,
    /// Answers in order: Some(button index) or None (closed or Cancel).
    pub answers: std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<Option<usize>>>>,
    /// Folder the open panel "returns".
    pub pick: Option<PathBuf>,
    pub shown: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    pub done: std::sync::mpsc::Sender<String>,
}
#[cfg(feature = "selftest")]
pub static TEST: std::sync::Mutex<Option<TestHooks>> = std::sync::Mutex::new(None);
#[cfg(feature = "selftest")]
pub fn test_hooks() -> Option<TestHooks> {
    TEST.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Selftest: the same pipeline with a test password and a fake profile folder (no Keychain, no alerts).
#[cfg(feature = "selftest")]
pub fn import_for_test(app: &AppHandle, profile: &Path, password: &[u8]) -> Result<(usize, usize), String> {
    let copy = copy_db(profile)?;
    let key = derive_key(password).ok_or("key")?;
    let (cookies, skipped) = read_copy(&copy, &key)?;
    let (set, failed) = crate::mac::cookies::set_all(app, cookies)?;
    Ok((set, skipped + failed))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> Key {
        derive_key(b"test password").unwrap()
    }

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn known_vector() {
        // Made outside Iron: Python hashlib.pbkdf2_hmac('sha1', b'test password', b'saltysalt', 1003, 16),
        // then `openssl enc -aes-128-cbc -K <key> -iv 2020...20` of sha256("h") + "hello cookie".
        let k = key();
        assert_eq!(k.0, [0x24, 0x53, 0xfa, 0x64, 0x51, 0xa5, 0x91, 0xb0, 0x79, 0xc2, 0xa0, 0x35, 0x4c, 0xaa, 0x2e, 0xfe]);
        let mut enc = b"v10".to_vec();
        enc.extend(hex("84c14c6e2a90ab5aeaab75dd63daf554d4a84d9d5a67dfd628a9dbf69c02aab7c841b07e0438163dd11929fe925c837b"));
        assert_eq!(decrypt(&k, &enc, "h").as_deref(), Some("hello cookie"));
        assert_eq!(decrypt(&k, &enc, "g"), None); // the same value moved to another host
    }

    #[test]
    fn round_trip() {
        let k = key();
        let enc = encrypt_v10(&k, &plain_for(".example.com", "abc=1"));
        assert_eq!(decrypt(&k, &enc, ".example.com").as_deref(), Some("abc=1"));
        // Empty value still round-trips.
        let enc = encrypt_v10(&k, &plain_for("a.com", ""));
        assert_eq!(decrypt(&k, &enc, "a.com").as_deref(), Some(""));
    }

    #[test]
    fn host_hash_always_checked() {
        let k = key();
        // No hash (an old-style value), long or short: refused.
        for v in ["v", "a-value-longer-than-thirty-two-bytes-for-sure"] {
            assert_eq!(decrypt(&k, &encrypt_v10(&k, v.as_bytes()), "a.com"), None, "{v}");
        }
        // Hash of another host: refused.
        assert_eq!(decrypt(&k, &encrypt_v10(&k, &plain_for("b.com", "v")), "a.com"), None);
    }

    #[test]
    fn bad_input_is_skipped() {
        let k = key();
        let good = encrypt_v10(&k, &plain_for("h", "hello"));
        assert_eq!(decrypt(&k, &good, "h").as_deref(), Some("hello"));
        // Not v10.
        let mut v11 = good.clone();
        v11[2] = b'1';
        assert_eq!(decrypt(&k, &v11, "h"), None);
        assert_eq!(decrypt(&k, &good[3..], "h"), None);
        // Short and empty input, and a length that is not whole blocks.
        assert_eq!(decrypt(&k, b"v10", "h"), None);
        assert_eq!(decrypt(&k, b"v1", "h"), None);
        assert_eq!(decrypt(&k, b"", "h"), None);
        assert_eq!(decrypt(&k, &good[..good.len() - 1], "h"), None);
        // Bad padding: last byte 0, 17 (too big), and 2 after a byte that is not 2.
        for b in [0u8, 17, 2] {
            let mut block = [b'x'; 16];
            block[15] = b;
            let mut bad = b"v10".to_vec();
            bad.extend(aes(ENCRYPT, 0, &k, &block).unwrap());
            assert_eq!(decrypt(&k, &bad, "h"), None, "pad {b}");
        }
        // Good manual padding (hash, 14 bytes, then 2 2) still passes.
        let mut plain = plain_for("h", "xxxxxxxxxxxxxx");
        plain.extend([2, 2]);
        let mut ok = b"v10".to_vec();
        ok.extend(aes(ENCRYPT, 0, &k, &plain).unwrap());
        assert_eq!(decrypt(&k, &ok, "h").as_deref(), Some("xxxxxxxxxxxxxx"));
        // Wrong key.
        assert_eq!(decrypt(&derive_key(b"other").unwrap(), &good, "h"), None);
    }

    #[test]
    fn one_probe_at_a_time() {
        use std::time::Duration;
        static SLOT: Mutex<Option<Instant>> = Mutex::new(None);
        let free = || {
            let t = Instant::now();
            while SLOT.lock().unwrap().is_some() && t.elapsed() < Duration::from_secs(5) {
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let (go, wait) = std::sync::mpsc::channel::<()>();
        // A stuck look answers late, and while it is stuck no second thread starts.
        assert_eq!(bounded(&SLOT, Duration::from_millis(50), move || wait.recv().is_ok()), Err(Probe::Late));
        assert!(matches!(bounded(&SLOT, Duration::from_secs(5), || true), Err(Probe::Busy(d)) if d < STUCK_AFTER));
        // Stuck for over a minute: the Busy message changes to "quit and reopen".
        *SLOT.lock().unwrap() = Some(Instant::now() - STUCK_AFTER);
        let Err(p) = bounded(&SLOT, Duration::from_secs(5), || true) else { panic!("not busy") };
        assert_eq!(no_answer(p), STUCK);
        // Once the stuck call returns, the next look runs normally.
        go.send(()).unwrap();
        free();
        assert_eq!(bounded(&SLOT, Duration::from_secs(5), || 7), Ok(7));
        // A panicking look frees the slot too.
        assert_eq!(bounded(&SLOT, Duration::from_secs(5), || -> u8 { panic!("test panic") }), Err(Probe::Failed));
        free();
        assert_eq!(bounded(&SLOT, Duration::from_secs(5), || 8), Ok(8));
        assert_eq!(no_answer(Probe::Late), STILL);
    }

    #[test]
    fn blocked_folder_is_not_no_profile() {
        use std::os::unix::fs::PermissionsExt;
        // PermissionDenied and EPERM ("Operation not permitted", the app-data protection) are Blocked.
        assert_eq!(classify(Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))), Listed::Blocked);
        assert_eq!(classify(Err(std::io::Error::from_raw_os_error(1))), Listed::Blocked);
        assert_eq!(classify(Err(std::io::Error::from(std::io::ErrorKind::NotFound))), Listed::None);
        assert_eq!(classify(Ok(vec![])), Listed::None);
        // A real unreadable folder.
        let d = std::env::temp_dir().join(format!("iron-bravetest-locked-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("Default")).unwrap();
        std::fs::write(d.join("Default/Cookies"), b"x").unwrap();
        assert!(matches!(list_timed(&d, std::time::Duration::from_secs(5)), Ok(Listed::Found(ref v)) if v.len() == 1));
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o000)).unwrap();
        assert_eq!(list_timed(&d, std::time::Duration::from_secs(5)), Ok(Listed::Blocked));
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
        // The picked folder must be that same folder, not a link to it or another one.
        let link = d.with_extension("link");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&d, &link).unwrap();
        assert!(same_folder(&d, &d));
        assert!(!same_folder(&link, &d));
        assert!(!same_folder(&d.join("Default"), &d));
        let _ = std::fs::remove_file(&link);
        let _ = std::fs::remove_dir_all(&d);
        assert_ne!(BLOCKED, NONE_FOUND);
    }

    const US_2030: i64 = (1_893_456_000 + 11_644_473_600) * 1_000_000;
    const NOW: i64 = 2_000_000_000_000;

    #[test]
    fn history_time_to_ms() {
        assert_eq!(chromium_to_ms(US_2030), Some(1_893_456_000_000));
        assert_eq!(chromium_to_ms(0), None);
        assert_eq!(chromium_to_ms(-1), None);
        assert_eq!(chromium_to_ms(11_644_473_600_000_000), None); // exactly 1970: no real visit
        assert_eq!(chromium_to_ms(i64::MIN), None);
    }

    fn history_fixture() -> rusqlite::Connection {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE urls (id INTEGER PRIMARY KEY, url TEXT, title TEXT, visit_count INTEGER, last_visit_time INTEGER)").unwrap();
        let ins = "INSERT INTO urls (url, title, visit_count, last_visit_time) VALUES (?1, ?2, ?3, ?4)";
        for (u, t, n, us) in [
            ("https://a.test/", "A", 5, US_2030),
            ("http://b.test/x", "B", 2, US_2030 - 1_000_000),
            ("javascript:alert(1)", "bad", 1, US_2030),
            ("file:///etc/passwd", "bad", 1, US_2030),
            ("https://c.test/", "no time", 1, 0),
        ] {
            c.execute(ins, rusqlite::params![u, t, n, us]).unwrap();
        }
        c
    }

    #[test]
    fn history_import_merges_and_never_lowers() {
        let mut src = history_fixture();
        let rows = history_rows(&mut src, i64::MAX).unwrap();
        assert_eq!(rows.iter().map(|r| r.url.as_str()).collect::<Vec<_>>(), ["https://a.test/", "http://b.test/x"]);
        assert_eq!(rows[0].last_ms, 1_893_456_000_000);
        // A visit time in the future is skipped, not moved to now.
        assert!(history_rows(&mut src, 1_000).unwrap().is_empty());
        let iron = crate::db::open(":memory:").unwrap();
        // An existing row with more visits, a newer time and its own title.
        iron.execute("INSERT INTO history (url, title, visit_count, last_visit_ms) VALUES ('https://a.test/', 'Mine', 9, 2000000000000)", []).unwrap();
        assert_eq!(merge_history(&iron, &rows).unwrap(), 2);
        let get = |u: &str| iron.query_row("SELECT title, visit_count, last_visit_ms FROM history WHERE url = ?1", [u], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))).unwrap();
        assert_eq!(get("https://a.test/"), ("Mine".into(), 9, 2_000_000_000_000));
        assert_eq!(get("http://b.test/x"), ("B".into(), 2, 1_893_455_999_000));
        // Twice is the same as once.
        let visits = || iron.query_row("SELECT count(*) FROM visits", [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!(visits(), 2, "one visit per imported row");
        merge_history(&iron, &rows).unwrap();
        assert_eq!(get("http://b.test/x").1, 2);
        assert_eq!(visits(), 2, "import twice adds no visit");
        // The real file path: a missing History file is an error, not a panic.
        assert!(read_history(Path::new("/nonexistent/History"), 0).is_err());
    }

    #[test]
    fn hostile_history_schemas_are_refused_fast() {
        let start = Instant::now();
        // A generated column that would make a 1 GB string for every row.
        let mut gen = rusqlite::Connection::open_in_memory().unwrap();
        gen.execute_batch("CREATE TABLE urls (id INTEGER PRIMARY KEY, url TEXT, title TEXT AS (hex(zeroblob(100000000))), visit_count INTEGER, last_visit_time INTEGER);
            INSERT INTO urls (url, visit_count, last_visit_time) VALUES ('https://a.test/', 1, 13400000000000000)").unwrap();
        assert!(history_rows(&mut gen, i64::MAX).is_err());
        // The same value as a plain table that is fine, so the refusal is the schema check, not luck.
        let mut view = rusqlite::Connection::open_in_memory().unwrap();
        view.execute_batch("CREATE TABLE real (url TEXT, title TEXT, visit_count INTEGER, last_visit_time INTEGER);
            CREATE VIEW urls AS SELECT url, hex(zeroblob(100000000)) AS title, visit_count, last_visit_time FROM real;
            INSERT INTO real VALUES ('https://a.test/', 't', 1, 13400000000000000)").unwrap();
        assert!(history_rows(&mut view, i64::MAX).is_err());
        // Even with the schema checks passed, a stored value over the length limit fails the read.
        let mut big = rusqlite::Connection::open_in_memory().unwrap();
        big.execute_batch("CREATE TABLE urls (url TEXT, title TEXT, visit_count INTEGER, last_visit_time INTEGER)").unwrap();
        big.execute("INSERT INTO urls VALUES ('https://a.test/', zeroblob(2000000), 1, 13400000000000000)", []).unwrap();
        assert!(history_rows(&mut big, i64::MAX).is_err());
        assert!(start.elapsed() < std::time::Duration::from_secs(5), "refused fast");
    }

    #[test]
    fn a_db_error_midway_leaves_no_bookmarks() {
        let iron = crate::db::open(":memory:").unwrap();
        iron.execute_batch("CREATE TRIGGER boom BEFORE INSERT ON bookmarks WHEN NEW.url = 'https://boom.test/' BEGIN SELECT RAISE(ABORT, 'x'); END").unwrap();
        let item = |u: &str| (u.to_string(), "t".to_string(), 1i64, None);
        let far = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let items = [item("https://one.test/"), item("https://two.test/"), item("https://boom.test/"), item("https://four.test/")];
        assert!(crate::bookmarks::add_batch(&iron, &items, &[], "Imp", far).is_err());
        assert!(crate::bookmarks::list(&iron).unwrap().is_empty(), "rolled back");
        // Past the deadline: also nothing kept.
        assert!(crate::bookmarks::add_batch(&iron, &items[..2], &[], "Imp", std::time::Instant::now() - std::time::Duration::from_secs(1)).is_err());
        assert!(crate::bookmarks::list(&iron).unwrap().is_empty());
        // Without the bad one, all go in, once.
        assert_eq!(crate::bookmarks::add_batch(&iron, &[items[0].clone(), items[1].clone(), items[0].clone()], &[], "Imp", far).unwrap(), (2, 1));
    }

    #[test]
    fn bookmarks_flatten_and_skip_bad_nodes() {
        let deep = (0..40).fold(serde_json::json!({"type":"url","name":"deep","url":"https://deep.test/"}), |inner, _| serde_json::json!({"type":"folder","children":[inner]}));
        let doc = serde_json::json!({"roots": {
            "bookmark_bar": {"type":"folder","children":[
                {"type":"url","name":"A","url":"https://a.test/","date_added":US_2030.to_string()},
                {"type":"folder","name":"F","children":[
                    {"type":"url","name":"B","url":"http://b.test/"},
                    {"type":"folder","children":[{"type":"url","name":"","url":"https://c.test/"}]}
                ]},
                {"type":"url","name":"js","url":"javascript:alert(1)"},
                {"type":"url","name":"no url"},
                {"type":"url","name":"x".repeat(5000),"url":"https://long.test/"},
                deep
            ]},
            "other": {"type":"folder","children":[{"type":"url","name":"O","url":"https://o.test/"}]},
            "synced": {"type":"folder","children":[]}
        }});
        let (items, _, skipped, _) = parse_bookmarks(doc.to_string().as_bytes(), NOW).unwrap();
        let urls: Vec<&str> = items.iter().map(|b| b.url.as_str()).collect();
        assert_eq!(urls, ["https://a.test/", "http://b.test/", "https://c.test/", "https://long.test/", "https://o.test/"]);
        assert_eq!(items[0].added_ms, 1_893_456_000_000);
        assert_eq!(items[1].added_ms, NOW, "no date: now");
        assert_eq!(items[2].title, "https://c.test/", "empty name: the address");
        assert_eq!(items[3].title.chars().count(), crate::bookmarks::MAX_TITLE, "huge title is cut, not refused");
        assert_eq!(skipped, 3, "javascript, no url, too deep");
        assert!(parse_bookmarks(b"{}", 0).is_err());
        assert!(parse_bookmarks(b"not json", 0).is_err());
    }

    #[test]
    fn parse_bookmarks_keeps_tree() {
        let doc = serde_json::json!({"roots": {
            "bookmark_bar": {"type":"folder","children":[
                {"type":"url","name":"Top","url":"https://top.test/"},
                {"type":"folder","name":"Work","children":[
                    {"type":"url","name":"W1","url":"https://w1.test/"},
                    {"type":"folder","name":"Docs\u{202E}","children":[{"type":"url","name":"D1","url":"https://d1.test/"}]},
                    {"type":"folder","name":"Empty","children":[]}
                ]},
                {"type":"folder","name":"Work","children":[{"type":"url","name":"W2","url":"https://w2.test/"}]},
                {"type":"folder","name":"  \n ","children":[{"type":"url","name":"U","url":"https://u.test/"}]}
            ]},
            "other": {"type":"folder","children":[{"type":"url","name":"O","url":"https://o.test/"}]},
            "synced": {"type":"folder","children":[{"type":"folder","name":"Phone","children":[{"type":"url","name":"M","url":"https://m.test/"}]}]}
        }});
        let (items, folders, skipped, _) = parse_bookmarks(doc.to_string().as_bytes(), NOW).unwrap();
        assert_eq!(skipped, 0);
        // Into a database: everything is in ONE new folder; the two "Work" folders stay two; the empty one is made.
        let iron = crate::db::open(":memory:").unwrap();
        let batch: Vec<_> = items.iter().map(|b| (b.url.clone(), b.title.clone(), b.added_ms, b.folder)).collect();
        let far = std::time::Instant::now() + std::time::Duration::from_secs(60);
        crate::bookmarks::add(&iron, "https://elsewhere.test/", "Mine", 1).unwrap();
        let mine = crate::bookmarks::add_folder(&iron, None, "Imported from Brave", 1).unwrap().unwrap();
        let mine_work = crate::bookmarks::add_folder(&iron, Some(mine), "Work", 1).unwrap().unwrap();
        assert_eq!(crate::bookmarks::add_batch(&iron, &batch, &folders, IMPORT_FOLDER, far).unwrap(), (7, 0));
        let at = |u: &str| crate::bookmarks::path_of(&iron, u).unwrap().join("/");
        assert_eq!(at("https://top.test/"), "Imported from Brave (2)", "a taken name gets a number: never merged into the folder that is there");
        let root = at("https://top.test/");
        assert_eq!(at("https://w1.test/"), format!("{root}/Work"));
        assert_eq!(at("https://w2.test/"), format!("{root}/Work (2)"), "same-named source folders stay separate");
        assert_eq!(at("https://d1.test/"), format!("{root}/Work/Docs"), "bidi dropped from a name");
        assert_eq!(at("https://u.test/"), format!("{root}/Untitled folder"));
        assert_eq!(at("https://o.test/"), format!("{root}/Other bookmarks"));
        assert_eq!(at("https://m.test/"), format!("{root}/Mobile bookmarks/Phone"));
        let names: Vec<String> = crate::bookmarks::list_folders(&iron).unwrap().iter().map(|f| crate::bookmarks::folder_path(&iron, f.id).unwrap().join("/")).collect();
        assert!(names.contains(&format!("{root}/Work/Empty")), "the empty folder is made: {names:?}");
        let folders_now = crate::bookmarks::list_folders(&iron).unwrap();
        assert!(folders_now.iter().find(|f| f.id == mine_work).is_some_and(|f| f.bookmarks == 0 && f.folders == 0), "the folder that was there is untouched");
        assert!(crate::bookmarks::path_of(&iron, "https://elsewhere.test/").unwrap().is_empty());
        // A rerun adds nothing and makes no folder (every address is known); a known address keeps its place.
        let n = folders_now.len();
        assert_eq!(crate::bookmarks::add_batch(&iron, &batch, &folders, IMPORT_FOLDER, far).unwrap(), (0, 7));
        assert_eq!(crate::bookmarks::list_folders(&iron).unwrap().len(), n, "no empty skeleton the second time");
    }

    #[test]
    fn depth_limit_is_on_folders_and_counts_bookmarks() {
        // The import's folder is the first of 32. A bookmark in the 32nd folder is imported; one in the 33rd is skipped and counted.
        let chain = |n: usize, url: &str| (0..n).fold(serde_json::json!({"type":"url","name":"B","url":url}), |inner, i| serde_json::json!({"type":"folder","name":format!("d{i}"),"children":[inner, {"type":"url","name":"S","url":format!("https://sib{i}.test/")}]}));
        let doc = |n: usize| serde_json::json!({"roots": {"bookmark_bar": {"type":"folder","children":[chain(n, "https://deep.test/")]}}});
        let (items, folders, skipped, _) = parse_bookmarks(doc(crate::bookmarks::MAX_FOLDER_DEPTH - 1).to_string().as_bytes(), NOW).unwrap();
        assert_eq!((items.len(), folders.len(), skipped), (crate::bookmarks::MAX_FOLDER_DEPTH, 31, 0), "a bookmark inside a folder at the limit is imported");
        let (items, folders, skipped, _) = parse_bookmarks(doc(crate::bookmarks::MAX_FOLDER_DEPTH).to_string().as_bytes(), NOW).unwrap();
        assert_eq!((folders.len(), skipped), (31, 2), "the folder past the limit is not made; its 2 bookmarks are counted");
        assert_eq!(items.len(), 31, "the siblings above it are imported");
        // And into a database: all of it lands, 32 folders deep.
        let iron = crate::db::open(":memory:").unwrap();
        let batch: Vec<_> = items.iter().map(|b| (b.url.clone(), b.title.clone(), b.added_ms, b.folder)).collect();
        let far = std::time::Instant::now() + std::time::Duration::from_secs(60);
        assert_eq!(crate::bookmarks::add_batch(&iron, &batch, &folders, IMPORT_FOLDER, far).unwrap(), (31, 0));
        assert_eq!(crate::bookmarks::list_folders(&iron).unwrap().len(), 32);
    }

    #[test]
    fn running_out_of_nodes_inside_a_too_deep_folder_is_reported() {
        // A chain of folders to the depth limit, then a folder past it holding 50 bookmarks.
        let marks: Vec<_> = (0..50).map(|i| serde_json::json!({"type":"url","name":"x","url":format!("https://n{i}.test/")})).collect();
        let doc = (0..crate::bookmarks::MAX_FOLDER_DEPTH).fold(serde_json::json!({"type":"folder","name":"deep","children":marks}), |inner, _| serde_json::json!({"type":"folder","name":"f","children":[inner]}));
        let doc = serde_json::json!({"roots": {"bookmark_bar": {"type":"folder","children":[doc]}}}).to_string();
        // The whole budget: nothing is cut, and the 50 bookmarks past the limit are counted once each.
        let (items, _, skipped, cut) = parse_with(doc.as_bytes(), NOW, 10_000).unwrap();
        assert_eq!((items.len(), skipped, cut), (0, 50, false));
        // A budget that ends inside the too-deep folder: reported as cut, never as complete.
        let (_, _, skipped, cut) = parse_with(doc.as_bytes(), NOW, 20 + 10).unwrap();
        assert!(cut, "the budget ran out below the folder");
        assert!(skipped < 50);
        // The folder itself is counted once: with exactly enough budget for every node, nothing is cut.
        let nodes = crate::bookmarks::MAX_FOLDER_DEPTH + 1 + 50; // the chain, the deep folder, its bookmarks
        assert!(!parse_with(doc.as_bytes(), NOW, nodes).unwrap().3, "no double count of the folder");
        assert!(parse_with(doc.as_bytes(), NOW, nodes - 1).unwrap().3);
        assert!(summary(&Ok((1, 0)), None, Some(&Ok((3, 50, true)))).contains("Import stopped at the size limit"));
        assert!(!summary(&Ok((1, 0)), None, Some(&Ok((3, 50, false)))).contains("stopped"));
    }

    #[test]
    fn same_names_after_cleaning_stay_separate() {
        let doc = serde_json::json!({"roots": {"bookmark_bar": {"type":"folder","children":[
            {"type":"folder","name":"A\u{202E}","children":[{"type":"url","name":"1","url":"https://1.test/"}]},
            {"type":"folder","name":"A","children":[{"type":"url","name":"2","url":"https://2.test/"}]},
            {"type":"folder","name":"","children":[{"type":"url","name":"3","url":"https://3.test/"}]},
            {"type":"folder","name":"\n","children":[{"type":"url","name":"4","url":"https://4.test/"}]}
        ]}}});
        let (items, folders, _, _) = parse_bookmarks(doc.to_string().as_bytes(), NOW).unwrap();
        let iron = crate::db::open(":memory:").unwrap();
        let batch: Vec<_> = items.iter().map(|b| (b.url.clone(), b.title.clone(), b.added_ms, b.folder)).collect();
        let far = std::time::Instant::now() + std::time::Duration::from_secs(60);
        crate::bookmarks::add_batch(&iron, &batch, &folders, IMPORT_FOLDER, far).unwrap();
        let places: std::collections::BTreeSet<Vec<String>> = (1..=4).map(|i| crate::bookmarks::path_of(&iron, &format!("https://{i}.test/")).unwrap()).collect();
        assert_eq!(places.len(), 4, "four source folders, four Iron folders: {places:?}");
    }

    #[test]
    fn bookmarks_skip_known_and_missing_history_does_not_stop_them() {
        let dir = std::env::temp_dir().join(format!("iron-bravetest-bm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Bookmarks"), r#"{"roots":{"bookmark_bar":{"type":"folder","children":[
            {"type":"url","name":"A","url":"https://a.test/"},{"type":"url","name":"A again","url":"https://a.test/"},{"type":"url","name":"N","url":"https://new.test/"}]}}}"#).unwrap();
        assert!(!present(&dir, "History") && present(&dir, "Bookmarks"));
        // History is missing: that part fails alone.
        assert!(copy_named(&dir, "History").is_err());
        // Bookmarks still copies, reads and imports.
        let copy = copy_named(&dir, "Bookmarks").unwrap();
        let (items, _, skipped, _) = read_bookmarks(&copy.db(), 1).unwrap();
        drop(copy);
        assert_eq!((items.len(), skipped), (3, 0));
        let iron = crate::db::open(":memory:").unwrap();
        crate::bookmarks::add(&iron, "https://a.test/", "Mine", 7).unwrap();
        let batch: Vec<_> = items.into_iter().map(|b| (b.url, b.title, b.added_ms, b.folder)).collect();
        let later = std::time::Instant::now() + std::time::Duration::from_secs(60);
        assert_eq!(crate::bookmarks::add_batch(&iron, &batch, &[], "Imp", later).unwrap(), (1, 2));
        let titles: Vec<String> = crate::bookmarks::list(&iron).unwrap().into_iter().map(|b| b.title).collect();
        assert!(titles.contains(&"Mine".to_string()) && titles.contains(&"N".to_string()) && titles.len() == 2);
        // The alert names the failed part and keeps the others.
        let text = summary(&Ok((3, 1)), Some(&Err("x".into())), Some(&Ok((1, 2, false))));
        assert_eq!(text, "Imported 3 cookies from Brave. Skipped 1. History failed: x Bookmarks: 1 added, 2 skipped.");
        assert_eq!(summary(&Ok((1, 0)), None, None), "Imported 1 cookies from Brave. Skipped 0.");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn time_from_1601() {
        assert_eq!(chromium_to_unix(0), None);
        assert_eq!(chromium_to_unix(-5), None);
        assert_eq!(chromium_to_unix(11_644_473_600_000_000), Some(0.0));
        // 01/01/2030 00:00 UTC = 1893456000.
        assert_eq!(chromium_to_unix((1_893_456_000 + 11_644_473_600) * 1_000_000), Some(1_893_456_000.0));
    }

    #[test]
    fn hosts() {
        // Three 63-letter labels, one of `n`, then ".com": 253 characters for n = 57.
        let long = |n: usize| format!("{0}.{0}.{0}.{1}.com", "a".repeat(63), "a".repeat(n));
        assert_eq!(long(57).len(), 253);
        for ok in ["a.com", ".a.com", "A.COM", "a.co.uk", ".a.co.uk", "iron-selftest.localhost", "127.0.0.1", "xn--bcher-kva.example", "a-b.c0m", &long(57)] {
            assert!(host_ok(ok), "{ok}");
        }
        for bad in ["", ".", ".127.0.0.1", "a .com", "a;b.com", "a_b.com", "[::1]", "a..com", "..a.com", "a.com.", "ü.com", "a.com\n", "com", ".com", ".co.uk", "co.uk", ".COM", ".github.io", "localhost", &long(58), &format!(".{}", long(57))] {
            assert!(!host_ok(bad), "{bad}");
        }
    }

    #[test]
    fn names_shown_safely() {
        assert_eq!(shown_name("Work\u{202E}moc.evil\u{200F}\n"), "Workmoc.evil");
        assert_eq!(shown_name(&"x".repeat(50)).len(), 40);
        assert_eq!(folder_pid("iron-brave-123-456789"), Some(123));
        for bad in ["iron-brave-123", "iron-brave-0-1", "iron-brave-1-2-3", "iron-brave-src-1", "iron-brave-1a-2", "x-iron-brave-1-2", "iron-claude-1-2-3"] {
            assert_eq!(folder_pid(bad), None, "{bad}");
        }
    }

    fn raw(host: &str, enc: Vec<u8>) -> Raw {
        Raw { host: host.into(), name: "n".into(), enc, path: "/".into(), has_expires: true, expires_us: (2_000_000_000 + 11_644_473_600) * 1_000_000, ..Default::default() }
    }

    #[test]
    fn rows_to_cookies() {
        let k = key();
        let now = 1_800_000_000.0;
        let enc = |h: &str, v: &str| encrypt_v10(&k, &plain_for(h, v));
        let Outcome::Ok(c) = to_cookie(&raw(".a.com", enc(".a.com", "x")), &k, now) else { panic!() };
        assert_eq!((c.domain.as_str(), c.value.as_str(), c.expires), (".a.com", "x", Some(2_000_000_000.0)));
        // Session: has_expires off, or a zero time.
        let mut r = raw("a.com", enc("a.com", "x"));
        r.has_expires = false;
        assert!(matches!(to_cookie(&r, &k, now), Outcome::Ok(Cookie { expires: None, .. })));
        r.has_expires = true;
        r.expires_us = 0;
        assert!(matches!(to_cookie(&r, &k, now), Outcome::Ok(Cookie { expires: None, .. })));
        // Expired.
        r.expires_us = (1_700_000_000 + 11_644_473_600) * 1_000_000;
        assert_eq!(to_cookie(&r, &k, now), Outcome::Expired);
        // Empty path becomes "/"; limits right at the edge pass.
        let mut p = raw("a.com", enc("a.com", &"v".repeat(4095)));
        p.path = String::new();
        assert!(matches!(to_cookie(&p, &k, now), Outcome::Ok(Cookie { ref path, .. }) if path == "/"));
        let mut p = raw("a.com", enc("a.com", "x"));
        p.path = format!("/{}", "p".repeat(1023));
        assert!(matches!(to_cookie(&p, &k, now), Outcome::Ok(_)));
        // Skipped: plain value, bad hosts, partitioned, moved value, header-breaking text, over a limit.
        let mut bad = vec![raw("a.com", vec![]), raw("", enc("", "x")), raw("a.com", b"v10junk".to_vec()), raw("b.com", enc("a.com", "x"))];
        bad.push(raw(".127.0.0.1", enc(".127.0.0.1", "x")));
        bad.push(raw("a .com", enc("a .com", "x")));
        let mut part = raw("a.com", enc("a.com", "x"));
        part.partition = "https://b.com".into();
        bad.push(part);
        bad.push(raw("a.com", enc("a.com", "x\r\nSet-Cookie: y")));
        bad.push(raw("a.com", enc("a.com", "x;y")));
        let mut name = raw("a.com", enc("a.com", "x"));
        name.name = "a\nb".into();
        bad.push(name);
        bad.push(raw("a.com", enc("a.com", &"v".repeat(4096)))); // name "n" + 4096
        let mut long_path = raw("a.com", enc("a.com", "x"));
        long_path.path = format!("/{}", "p".repeat(1024));
        bad.push(long_path);
        for r in &bad {
            assert_eq!(to_cookie(r, &k, now), Outcome::Skip, "{r:?}");
        }
    }

    const SCHEMA: &str = "CREATE TABLE meta(key TEXT, value TEXT); CREATE TABLE cookies(host_key TEXT, top_frame_site_key TEXT, name TEXT, value TEXT, encrypted_value BLOB, path TEXT, expires_utc INTEGER, is_secure INTEGER, is_httponly INTEGER, has_expires INTEGER, samesite INTEGER);";
    const INS: &str = "INSERT INTO cookies VALUES(?1, ?2, 'n', '', ?3, '/', 0, 1, 1, 0, 1)";

    fn db(version: &str) -> rusqlite::Connection {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        c.execute_batch(SCHEMA).unwrap();
        c.execute("INSERT INTO meta VALUES('version', ?1)", [version]).unwrap();
        c
    }

    #[test]
    fn malformed_rows_are_counted_not_fatal() {
        let k = key();
        let mut c = db("24");
        let enc = |h: &str| encrypt_v10(&k, &plain_for(h, "ok"));
        c.execute(INS, rusqlite::params!["good.com", "", enc("good.com")]).unwrap();
        c.execute(INS, rusqlite::params![42, "", enc("42")]).unwrap(); // a number: the TEXT column stores "42", a bare suffix, refused
        c.execute(INS, rusqlite::params!["text.com", "", "v10 not a blob"]).unwrap(); // encrypted value is text
        c.execute(INS, rusqlite::params!["part.com", vec![0u8, 1], enc("part.com")]).unwrap(); // partition is a blob
        c.execute(INS, rusqlite::params!["nullpart.com", rusqlite::types::Null, enc("nullpart.com")]).unwrap(); // partition NULL
        c.execute("INSERT INTO cookies VALUES('nulls.com', NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL)", []).unwrap();
        let (cookies, skipped) = read_conn(&mut c, &k, 0.0).unwrap();
        let mut hosts: Vec<&str> = cookies.iter().map(|c| c.domain.as_str()).collect();
        hosts.sort();
        assert_eq!(hosts, ["good.com"]);
        let g = cookies.iter().find(|c| c.domain == "good.com").unwrap();
        assert_eq!((g.value.as_str(), g.secure, g.http_only, g.same_site), ("ok", true, true, 1));
        assert_eq!(skipped, 5);
    }

    #[test]
    fn whole_file_refusals() {
        let k = key();
        // No cookies table, or only a view: an error, not a panic.
        let mut c = rusqlite::Connection::open_in_memory().unwrap();
        assert!(read_conn(&mut c, &k, 0.0).is_err());
        let mut c = rusqlite::Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE meta(key, value); INSERT INTO meta VALUES('version', 24); CREATE TABLE t(x); CREATE VIEW cookies AS SELECT * FROM t;").unwrap();
        assert!(read_conn(&mut c, &k, 0.0).is_err());
        // meta as a view.
        let mut c = rusqlite::Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE m(key, value); INSERT INTO m VALUES('version', 24); CREATE VIEW meta AS SELECT * FROM m;").unwrap();
        c.execute_batch(&SCHEMA.replace("CREATE TABLE meta(key TEXT, value TEXT); ", "")).unwrap();
        assert!(read_conn(&mut c, &k, 0.0).is_err());
        // Old, missing or odd versions.
        assert_eq!(read_conn(&mut db("23"), &k, 0.0).err().as_deref(), Some(TOO_OLD));
        assert_eq!(read_conn(&mut db("x"), &k, 0.0).err().as_deref(), Some(TOO_OLD));
        let mut c = rusqlite::Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE cookies(host_key);").unwrap();
        assert_eq!(read_conn(&mut c, &k, 0.0).err().as_deref(), Some(TOO_OLD));
        // A missing partition column is fine (unpartitioned).
        let mut c = rusqlite::Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE meta(key, value); INSERT INTO meta VALUES('version', 24); CREATE TABLE cookies(host_key, name, value, encrypted_value, path, expires_utc, is_secure, is_httponly, has_expires, samesite);").unwrap();
        c.execute("INSERT INTO cookies VALUES('a.com', 'n', '', ?1, '/', 0, 0, 0, 0, -1)", [encrypt_v10(&k, &plain_for("a.com", "v"))]).unwrap();
        let (cookies, skipped) = read_conn(&mut c, &k, 0.0).unwrap();
        assert_eq!((cookies.len(), skipped), (1, 0));
    }

    #[test]
    fn row_cap() {
        let k = key();
        let mut c = db("24");
        let t = c.transaction().unwrap();
        for _ in 0..MAX_ROWS + 5 {
            t.execute(INS, rusqlite::params!["a.com", "", b"v10junk".to_vec()]).unwrap();
        }
        t.commit().unwrap();
        let (cookies, skipped) = read_conn(&mut c, &k, 0.0).unwrap();
        assert_eq!((cookies.len(), skipped), (0, MAX_ROWS as usize + 5));
    }

    #[test]
    fn time_budget_stops_a_runaway_query() {
        let mut c = rusqlite::Connection::open_in_memory().unwrap();
        let g = limit_time(&mut c, std::time::Duration::from_millis(200));
        let start = std::time::Instant::now();
        let r: rusqlite::Result<i64> = g.query_row("WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n) SELECT count(*) FROM n", [], |r| r.get(0));
        assert!(matches!(r, Err(rusqlite::Error::SqliteFailure(ref e, _)) if e.code == rusqlite::ErrorCode::OperationInterrupted), "{r:?}");
        assert!(start.elapsed() < std::time::Duration::from_secs(3), "{:?}", start.elapsed());
    }

    #[test]
    fn time_limit_is_removed_with_its_guard() {
        let mut c = rusqlite::Connection::open_in_memory().unwrap();
        drop(limit_time(&mut c, std::time::Duration::from_millis(20)));
        std::thread::sleep(std::time::Duration::from_millis(60));
        // Far more than 10,000 steps after the old deadline: it must run to the end.
        let n: i64 = c.query_row("WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n LIMIT 200000) SELECT count(*) FROM n", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 200_000);
        // read_conn removes its own limit too, on the error path as well.
        let k = key();
        assert!(read_conn(&mut c, &k, 0.0).is_err());
        std::thread::sleep(BUDGET + std::time::Duration::from_millis(100));
        let n: i64 = c.query_row("WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n LIMIT 200000) SELECT count(*) FROM n", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 200_000);
    }

    #[test]
    fn count_errors_surface() {
        // count(*) failing is an error, never "0 extra rows".
        let c = rusqlite::Connection::open_in_memory().unwrap();
        assert!(rows_over_cap(&c).is_err());
        c.execute_batch("CREATE TABLE cookies(x);").unwrap();
        assert_eq!(rows_over_cap(&c), Ok(0));
    }

    #[test]
    fn locked_copies_are_kept() {
        let base = temp_base().unwrap();
        // A live pid's folder with its lock held: kept while young and while old.
        let dir = base.join(format!("iron-brave-{}-2", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let held = std::fs::File::create(dir.join("lock")).unwrap();
        assert!(lock(&held, false));
        remove_stale();
        assert!(dir.exists());
        std::fs::File::open(&dir).unwrap().set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(7200)).unwrap();
        remove_stale();
        assert!(dir.exists(), "a locked old copy was removed");
        // Unlocked and old: removed.
        drop(held);
        remove_stale();
        assert!(!dir.exists());
        // A real copy holds its lock for its whole life.
        let src = std::env::temp_dir().join(format!("iron-bravetest-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&src);
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("Cookies"), b"x").unwrap();
        let copy = copy_db(&src).unwrap();
        let other = std::fs::File::open(copy.0.join("lock")).unwrap();
        assert!(!lock(&other, false));
        drop(copy);
        let _ = std::fs::remove_dir_all(&src);
    }

    #[test]
    fn fifo_is_refused_without_hanging() {
        extern "C" {
            fn mkfifo(path: *const std::ffi::c_char, mode: u16) -> i32;
        }
        let src = std::env::temp_dir().join(format!("iron-bravetest-fifo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&src);
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("Cookies"), b"x").unwrap();
        let fifo = std::ffi::CString::new(src.join("Cookies-wal").to_str().unwrap()).unwrap();
        // SAFETY: a valid C path.
        assert_eq!(unsafe { mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let (tx, rx) = std::sync::mpsc::channel();
        let s2 = src.clone();
        std::thread::spawn(move || {
            let _ = tx.send(copy_db(&s2).map(|_| ()));
        });
        let r = rx.recv_timeout(std::time::Duration::from_secs(5)).expect("copy_db hung on a FIFO");
        assert!(r.is_err());
        let _ = std::fs::remove_dir_all(&src);
    }

    #[test]
    fn stale_copies_by_age() {
        // A folder named like a copy of this live process is kept while young.
        let base = temp_base().unwrap();
        let young = base.join(format!("iron-brave-{}-1", std::process::id()));
        let _ = std::fs::remove_dir_all(&young);
        std::fs::create_dir(&young).unwrap();
        remove_stale();
        assert!(young.exists());
        // Made older than an hour (mtime set back), it goes even though the pid is alive.
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(7200);
        std::fs::File::open(&young).unwrap().set_modified(old).unwrap();
        remove_stale();
        assert!(!young.exists());
        // A symlink with a copy's name is never followed or removed.
        let target = base.join(format!("iron-bravetest-target-{}", std::process::id()));
        std::fs::create_dir_all(&target).unwrap();
        let link = base.join("iron-brave-999999-1");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&target, &link).unwrap();
        remove_stale();
        assert!(link.exists() && target.exists());
        let _ = std::fs::remove_file(&link);
        let _ = std::fs::remove_dir_all(&target);
    }

    #[test]
    fn copy_is_private_and_removed() {
        use std::os::unix::fs::PermissionsExt;
        let src = std::env::temp_dir().join(format!("iron-bravetest-src-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&src);
        std::fs::create_dir_all(&src).unwrap();
        assert!(copy_db(&src).is_err()); // no Cookies file
        std::fs::write(src.join("Cookies"), b"x").unwrap();
        std::fs::write(src.join("Cookies-journal"), b"j").unwrap();
        let copy = copy_db(&src).unwrap();
        let dir = copy.0.clone();
        assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(std::fs::metadata(dir.join("Cookies")).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(dir.join("Cookies-journal").is_file() && !dir.join("Cookies-wal").exists());
        drop(copy);
        assert!(!dir.exists());
        // A symlinked side file, a symlinked Cookies, and a symlinked profile folder are refused.
        std::os::unix::fs::symlink(src.join("Cookies-journal"), src.join("Cookies-wal")).unwrap();
        assert!(copy_db(&src).is_err());
        std::fs::remove_file(src.join("Cookies-wal")).unwrap();
        std::fs::rename(src.join("Cookies"), src.join("real")).unwrap();
        std::os::unix::fs::symlink(src.join("real"), src.join("Cookies")).unwrap();
        assert!(copy_db(&src).is_err());
        std::fs::remove_file(src.join("Cookies")).unwrap();
        std::fs::rename(src.join("real"), src.join("Cookies")).unwrap();
        let link = src.with_extension("link");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&src, &link).unwrap();
        assert!(copy_db(&link).is_err());
        assert!(copy_db(&src).is_ok());
        let _ = std::fs::remove_file(&link);
        let _ = std::fs::remove_dir_all(&src);
    }
}
