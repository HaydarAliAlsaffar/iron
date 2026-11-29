//! Apple's iCloud Passwords extension: get it, check it, unpack it (Phase 5 step 1, Sec).
//! Only the CRX file is kept (<data>/apw-ext/apple.crx, 0600 in a 0700 folder). Every use reads
//! it and checks the signature, the id and the version floor again; the bytes that were checked
//! are the bytes that get unpacked (from memory), so the file cannot change between the two.
//! Unpacking goes to a fresh 0700 folder that is deleted when the `Unpacked` is dropped. Every
//! folder and file is made relative to an open folder (openat, mkdirat) and never through a link.
//! Logs carry sizes, hashes, versions and reasons only, never extension bytes.
use crate::crxzip::{self, Kind, MAX_CRX};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{c_void, CString};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

pub const CHECK_FAILED: &str = "Iron could not check Apple's extension.";
pub const GET_FAILED: &str = "Iron could not get Apple's extension. Check your connection.";
const URL: &str = "https://clients2.google.com/service/update2/crx?response=redirect&prodversion=9999.0.0.0&acceptformat=crx3&x=id%3Dpejdijmoenmkgeppbflobdenhhabjlaj%26uc";
const MAX_AGE: Duration = Duration::from_secs(7 * 24 * 3600);
const FOLDER: &str = "apw-ext";
const CACHE: &str = "apple.crx";
const HIGH: &str = "highest";

/// A CRX whose signature, id and version passed, with the exact bytes that passed. Only this
/// module can make one, so step 2 cannot unpack anything that was not checked.
pub struct Verified {
    bytes: Vec<u8>,
    zip_start: usize,
    version: [u32; 4],
    folder: PathBuf,
}

impl Verified {
    /// Version, size and SHA-256 of the file, for logs.
    pub fn describe(&self) -> String {
        format!("version {}, {} bytes, sha256 {}", crxzip::version_text(&self.version), self.bytes.len(), hex(&Sha256::digest(&self.bytes)))
    }
}

/// A freshly unpacked copy. `files` maps each relative path to the SHA-256 written from the
/// checked zip; `folders` lists every folder that should exist. Dropping it deletes the folder.
pub struct Unpacked {
    dir: PathBuf,
    files: BTreeMap<String, [u8; 32]>,
    folders: BTreeSet<String>,
}

impl Unpacked {
    pub fn path(&self) -> &Path {
        &self.dir
    }
    pub fn files(&self) -> &BTreeMap<String, [u8; 32]> {
        &self.files
    }
}

impl Drop for Unpacked {
    fn drop(&mut self) {
        // remove_dir_all does not follow links (Rust 1.58.1 and later).
        if let Err(e) = std::fs::remove_dir_all(&self.dir) {
            if e.kind() != std::io::ErrorKind::NotFound {
                eprintln!("extension: could not delete the unpacked folder: {e}");
            }
        }
    }
}

/// The checked extension: the cached copy if it is under 7 days old, else a new download. A
/// stale cached copy that still checks is used when the download fails. A download older than
/// the cached copy is refused. Blocking (network).
pub fn fetch_or_cached(data: &Path) -> Result<Verified, &'static str> {
    get(data, &download)
}

/// The selftest's way in: like `fetch_or_cached`, but a download is refused.
#[cfg(feature = "selftest")]
pub fn cached_only(data: &Path) -> Result<Verified, &'static str> {
    get(data, &|| Err("no network in the selftest".into()))
}

/// Chrome refused the unpacked copy: drop the cache so the next start downloads a new one.
pub fn load_failed(data: &Path) {
    if let Ok(fd) = open_folder(&data.join(FOLDER)) {
        let _ = unlink_at(&fd, CACHE);
    }
}

/// Unpack the checked bytes into a new 0700 folder next to the cache. First it removes what an
/// earlier run left there (see `sweep`), so keep only one `Unpacked` alive at a time.
pub fn unpack(v: &Verified) -> Result<Unpacked, &'static str> {
    open_folder(&v.folder).map(|fd| sweep(&fd)).and_then(|()| unpack_zip(&v.bytes[v.zip_start..], &v.folder)).map_err(|e| {
        eprintln!("extension: unpack refused: {e}");
        CHECK_FAILED
    })
}

/// Right before the load: the folder must hold exactly what was unpacked. Same files with the
/// same SHA-256, the same folders, nothing extra, no links, and the folder still ours and 0700.
/// This narrows the window between check and load; it cannot close it (Chrome reads some files
/// later, and a program running as Ali can write there at any time, PHASE5-PLAN threat 3).
pub fn rehash(u: &Unpacked) -> bool {
    match recheck(u) {
        Ok(()) => true,
        Err(e) => {
            eprintln!("extension: rehash refused: {e}");
            false
        }
    }
}

fn get(data: &Path, download: &dyn Fn() -> Result<Vec<u8>, String>) -> Result<Verified, &'static str> {
    let folder = data.join(FOLDER);
    let fd = open_folder(&folder).map_err(|e| {
        eprintln!("extension: folder: {e}");
        CHECK_FAILED
    })?;
    // The highest version ever accepted. Unreadable means we cannot tell a rollback: fail closed.
    let high = read_high(&fd).map_err(|e| {
        eprintln!("extension: highest version file refused: {e}");
        CHECK_FAILED
    })?;
    let (mut stale, mut refused) = (None, false);
    match read_cache(&fd) {
        Ok(None) => {}
        Ok(Some((bytes, age))) => {
            let (n, h) = (bytes.len(), hex(&Sha256::digest(&bytes)));
            match check(bytes, &folder, high) {
                // A refused copy is deleted and this same call tries one download.
                Err(e) => {
                    eprintln!("extension: cached copy refused ({n} bytes, sha256 {h}): {e}");
                    let _ = unlink_at(&fd, CACHE);
                    refused = true;
                }
                Ok(v) if age < MAX_AGE => {
                    raise_high(&fd, high, &v);
                    return Ok(v);
                }
                Ok(v) => stale = Some(v),
            }
        }
        Err(e) => {
            eprintln!("extension: cached copy refused: {e}");
            let _ = unlink_at(&fd, CACHE);
            refused = true;
        }
    }
    let bytes = match download() {
        Ok(b) => b,
        Err(e) => {
            eprintln!("extension: download failed: {e}");
            if let Some(v) = &stale {
                raise_high(&fd, high, v);
            }
            // After a refused cache the cause the user should see is the failed check.
            return stale.ok_or(if refused { CHECK_FAILED } else { GET_FAILED });
        }
    };
    let (n, h) = (bytes.len(), hex(&Sha256::digest(&bytes)));
    // No rollback: never below the highest version seen, nor below the cached copy.
    let floor = stale.as_ref().map_or(high, |s: &Verified| s.version.max(high));
    let v = check(bytes, &folder, floor).map_err(|e| {
        eprintln!("extension: downloaded copy refused ({n} bytes, sha256 {h}): {e}");
        CHECK_FAILED
    })?;
    raise_high(&fd, high, &v);
    // The bytes in hand are checked, so a failed write only costs a download next time.
    if let Err(e) = store(&fd, CACHE, &v.bytes) {
        eprintln!("extension: could not cache the checked copy: {e}");
    }
    Ok(v)
}

fn check(bytes: Vec<u8>, folder: &Path, floor: [u32; 4]) -> Result<Verified, String> {
    let zip_start = crxzip::verify(&bytes, &sec_verify)?;
    let version = crxzip::checked_version(&bytes[zip_start..])?;
    if version < floor {
        return Err(format!("version {} is older than {} (seen before)", crxzip::version_text(&version), crxzip::version_text(&floor)));
    }
    Ok(Verified { bytes, zip_start, version, folder: folder.to_path_buf() })
}

/// The highest version accepted so far (`<data>/apw-ext/highest`, 0600), never below
/// MIN_VERSION. No file yet means MIN_VERSION. load_failed and refused caches never delete it.
fn read_high(folder: &OwnedFd) -> Result<[u32; 4], String> {
    let f = match open_at(folder, HIGH, libc::O_RDONLY | libc::O_NONBLOCK) {
        Ok(fd) => File::from(fd),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(crxzip::MIN_VERSION),
        Err(e) => return Err(e.to_string()),
    };
    let m = f.metadata().map_err(|e| e.to_string())?;
    if !m.file_type().is_file() || m.uid() != unsafe { libc::getuid() } || m.permissions().mode() & 0o077 != 0 || m.len() > 64 {
        return Err("not a small private file of ours".into());
    }
    let mut t = String::new();
    f.take(64).read_to_string(&mut t).map_err(|e| e.to_string())?;
    let v = crxzip::parse_version(t.trim()).ok_or("not a version")?;
    Ok(v.max(crxzip::MIN_VERSION))
}

/// Remember `v`'s version if it is higher than `high`. A failed write is logged; this call's
/// checks already used the value in memory.
fn raise_high(folder: &OwnedFd, high: [u32; 4], v: &Verified) {
    if v.version > high {
        if let Err(e) = store(folder, HIGH, crxzip::version_text(&v.version).as_bytes()) {
            eprintln!("extension: could not save the highest version: {e}");
        }
    }
}

fn download() -> Result<Vec<u8>, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder().https_only(true).max_redirects(5).timeout_global(Some(Duration::from_secs(30))).build().into();
    let mut r = agent.get(URL).call().map_err(|e| e.to_string())?;
    r.body_mut().with_config().limit(MAX_CRX as u64).read_to_vec().map_err(|e| e.to_string())
}

// ---------- folders and files, relative to open folders ----------

fn fd_of(r: libc::c_int) -> std::io::Result<OwnedFd> {
    if r < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `r` is a new descriptor that nothing else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(r) })
}

fn c_name(name: &[u8]) -> std::io::Result<CString> {
    CString::new(name).map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))
}

/// openat relative to `dir`. O_NOFOLLOW: a link at `name` is refused, never followed. O_CLOEXEC:
/// the descriptor never leaks into Chrome. A new file gets 0600.
fn open_at(dir: &OwnedFd, name: impl AsRef<[u8]>, flags: libc::c_int) -> std::io::Result<OwnedFd> {
    let c = c_name(name.as_ref())?;
    // SAFETY: a valid folder descriptor and a NUL-terminated name.
    fd_of(unsafe { libc::openat(dir.as_raw_fd(), c.as_ptr(), flags | libc::O_NOFOLLOW | libc::O_CLOEXEC, 0o600 as libc::c_uint) })
}

/// A 0700 folder `name` inside `dir`, or AlreadyExists.
fn mkdir_at(dir: &OwnedFd, name: impl AsRef<[u8]>) -> std::io::Result<()> {
    let c = c_name(name.as_ref())?;
    // SAFETY: as open_at.
    if unsafe { libc::mkdirat(dir.as_raw_fd(), c.as_ptr(), 0o700) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// A sub-folder of `dir`, opened as a folder and never through a link (O_NONBLOCK: a fifo
/// put there cannot hang the open).
fn sub_folder(dir: &OwnedFd, name: impl AsRef<[u8]>) -> std::io::Result<OwnedFd> {
    open_at(dir, name, libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NONBLOCK)
}

/// unlinkat: flags 0 removes a file or a link (the link itself), AT_REMOVEDIR an empty folder.
fn unlink_flags(dir: &OwnedFd, name: &[u8], flags: libc::c_int) -> std::io::Result<()> {
    let c = c_name(name)?;
    // SAFETY: as open_at.
    if unsafe { libc::unlinkat(dir.as_raw_fd(), c.as_ptr(), flags) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

fn unlink_at(dir: &OwnedFd, name: impl AsRef<[u8]>) -> std::io::Result<()> {
    unlink_flags(dir, name.as_ref(), 0)
}

/// The names in an open folder (not `.` or `..`).
fn names_at(dir: &OwnedFd) -> std::io::Result<Vec<Vec<u8>>> {
    // SAFETY: F_DUPFD_CLOEXEC makes a new descriptor that fdopendir takes over and closedir
    // closes; readdir's entries are read before the next call.
    unsafe {
        let d = libc::fcntl(dir.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0);
        if d < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let dp = libc::fdopendir(d);
        if dp.is_null() {
            let e = std::io::Error::last_os_error();
            libc::close(d);
            return Err(e);
        }
        libc::rewinddir(dp); // the copy shares the read position
        let mut out = vec![];
        loop {
            let e = libc::readdir(dp);
            if e.is_null() {
                break;
            }
            let n = std::ffi::CStr::from_ptr((*e).d_name.as_ptr()).to_bytes();
            if n != b"." && n != b".." {
                out.push(n.to_vec());
            }
        }
        libc::closedir(dp);
        Ok(out)
    }
}

/// Delete `name` inside `dir` and everything under it, never following a link: a link (or a
/// file) is removed itself, a folder is opened with O_NOFOLLOW and emptied the same way.
fn remove_tree_at(dir: &OwnedFd, name: &[u8], depth: u32) -> std::io::Result<()> {
    if depth > 32 {
        return Err(std::io::Error::other("folders nested too deep"));
    }
    match sub_folder(dir, name) {
        Ok(sub) => {
            for n in names_at(&sub)? {
                remove_tree_at(&sub, &n, depth + 1)?;
            }
            unlink_flags(dir, name, libc::AT_REMOVEDIR)
        }
        Err(e) if matches!(e.raw_os_error(), Some(libc::ELOOP) | Some(libc::ENOTDIR)) => unlink_at(dir, name),
        Err(e) => Err(e),
    }
}

/// Before an unpack: remove what a killed run left in apw-ext (unpacked folders, temp files).
/// Only names Iron makes; the cache and the highest version file stay. One caller at a time:
/// it would also remove an `Unpacked` that is still alive.
fn sweep(folder: &OwnedFd) {
    let names = match names_at(folder) {
        Ok(n) => n,
        Err(e) => return eprintln!("extension: sweep: {e}"),
    };
    for n in names {
        let r = if n.starts_with(b"unpacked-") {
            remove_tree_at(folder, &n, 0)
        } else if n.starts_with(format!("{CACHE}.tmp-").as_bytes()) || n.starts_with(format!("{HIGH}.tmp-").as_bytes()) {
            unlink_at(folder, &n)
        } else {
            continue;
        };
        if let Err(e) = r {
            eprintln!("extension: sweep {:?}: {e}", String::from_utf8_lossy(&n));
        }
    }
}

/// Open the folder `dir` (made 0700 if missing). Its last part must be a real folder, not a link,
/// owned by us; it is set back to 0700 if someone opened it up (as db::make_private_dir does).
fn open_folder(dir: &Path) -> Result<OwnedFd, String> {
    let c = CString::new(dir.as_os_str().as_bytes()).map_err(|_| "bad folder name")?;
    // SAFETY: a NUL-terminated path.
    if unsafe { libc::mkdir(c.as_ptr(), 0o700) } != 0 {
        let e = std::io::Error::last_os_error();
        if e.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(e.to_string());
        }
    }
    // SAFETY: as above.
    let fd = fd_of(unsafe { libc::open(c.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC) }).map_err(|e| e.to_string())?;
    let f = File::from(fd);
    let m = f.metadata().map_err(|e| e.to_string())?;
    if !m.file_type().is_dir() || m.uid() != unsafe { libc::getuid() } {
        return Err("not a folder of ours".into());
    }
    if m.permissions().mode() & 0o777 != 0o700 {
        f.set_permissions(std::fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    }
    Ok(OwnedFd::from(f))
}

/// The cached file and its age, or None if there is none. Refused: a link, anything but a
/// regular file, not ours, readable by others, over the size cap. A modified time in the
/// future counts as old.
fn read_cache(folder: &OwnedFd) -> Result<Option<(Vec<u8>, Duration)>, String> {
    let f = match open_at(folder, CACHE, libc::O_RDONLY | libc::O_NONBLOCK) {
        Ok(fd) => File::from(fd),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    let m = f.metadata().map_err(|e| e.to_string())?;
    if !m.file_type().is_file() || m.uid() != unsafe { libc::getuid() } || m.permissions().mode() & 0o077 != 0 {
        return Err("not a private file of ours".into());
    }
    if m.len() > MAX_CRX as u64 {
        return Err("too big".into());
    }
    let mut b = Vec::with_capacity(m.len() as usize);
    f.take(MAX_CRX as u64 + 1).read_to_end(&mut b).map_err(|e| e.to_string())?;
    let age = m.modified().ok().and_then(|t| SystemTime::now().duration_since(t).ok()).unwrap_or(Duration::MAX);
    Ok(Some((b, age)))
}

/// Write a 0600 temp file in the folder, then rename it over `name` (never half-written).
fn store(folder: &OwnedFd, name: &str, b: &[u8]) -> Result<(), String> {
    let tmp = format!("{name}.tmp-{}", random_hex(8));
    let r = (|| {
        let mut f = File::from(open_at(folder, &tmp, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL)?);
        f.write_all(b)?;
        f.sync_all()?;
        let (from, to) = (c_name(tmp.as_bytes())?, c_name(name.as_bytes())?);
        // SAFETY: one valid folder descriptor and two NUL-terminated names.
        if unsafe { libc::renameat(folder.as_raw_fd(), from.as_ptr(), folder.as_raw_fd(), to.as_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    })();
    if r.is_err() {
        let _ = unlink_at(folder, &tmp);
    }
    r.map_err(|e| e.to_string())
}

fn random_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    // SAFETY: fills exactly `n` bytes of a buffer of that size.
    unsafe { libc::arc4random_buf(b.as_mut_ptr().cast(), n) };
    hex(&b)
}

/// A new, empty 0700 folder `unpacked-<random>` inside `parent`, opened. If it cannot be
/// opened, the empty folder is removed again.
fn new_folder(parent: &OwnedFd) -> Result<(String, OwnedFd), String> {
    for _ in 0..8 {
        let name = format!("unpacked-{}", random_hex(8));
        match mkdir_at(parent, &name) {
            Ok(()) => {
                return match sub_folder(parent, &name) {
                    Ok(fd) => Ok((name, fd)),
                    Err(e) => {
                        let _ = unlink_flags(parent, name.as_bytes(), libc::AT_REMOVEDIR);
                        Err(e.to_string())
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("no free folder name".into())
}

/// Every entry is checked before the folder exists. A failure while writing drops `u`, which
/// deletes the folder, so a refusal leaves nothing behind.
fn unpack_zip(z: &[u8], parent: &Path) -> Result<Unpacked, String> {
    let list = crxzip::entries(z)?;
    let pfd = open_folder(parent)?;
    let (name, root) = new_folder(&pfd)?;
    let mut u = Unpacked { dir: parent.join(name), files: BTreeMap::new(), folders: BTreeSet::new() };
    write_entries(z, &list, &root, &mut u)?;
    Ok(u)
}

/// Walk each entry's folders from the root descriptor one part at a time (mkdirat, then open
/// with O_DIRECTORY and O_NOFOLLOW), and create its file with O_CREAT, O_EXCL and O_NOFOLLOW. A
/// link anywhere on the way, or a name that is already there, fails the whole unpack.
fn write_entries(z: &[u8], list: &[crxzip::Entry], root: &OwnedFd, u: &mut Unpacked) -> Result<(), String> {
    for e in list {
        let rel = e.name.trim_end_matches('/');
        let parts: Vec<&str> = rel.split('/').collect();
        let (dirs, file) = if e.dir { (&parts[..], None) } else { (&parts[..parts.len() - 1], parts.last().copied()) };
        let mut here: Option<OwnedFd> = None;
        let mut path = String::new();
        for d in dirs {
            if !path.is_empty() {
                path.push('/');
            }
            path.push_str(d);
            let at = here.as_ref().unwrap_or(root);
            match mkdir_at(at, d) {
                Ok(()) => {}
                Err(x) if x.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(x) => return Err(format!("{path:?}: {x}")),
            }
            let next = sub_folder(at, d).map_err(|x| format!("{path:?}: {x}"))?;
            here = Some(next);
            u.folders.insert(path.clone());
        }
        if let Some(f) = file {
            let buf = crxzip::inflate(z, e)?;
            let fd = open_at(here.as_ref().unwrap_or(root), f, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL).map_err(|x| format!("{:?}: {x}", e.name))?;
            File::from(fd).write_all(&buf).map_err(|x| format!("{:?}: {x}", e.name))?;
            u.files.insert(rel.to_string(), Sha256::digest(&buf).into());
        }
    }
    Ok(())
}

fn recheck(u: &Unpacked) -> Result<(), String> {
    let m = std::fs::symlink_metadata(&u.dir).map_err(|e| format!("folder: {e}"))?;
    if !m.file_type().is_dir() || m.permissions().mode() & 0o777 != 0o700 || m.uid() != unsafe { libc::getuid() } {
        return Err("folder replaced or opened up".into());
    }
    let (mut files, mut folders) = (0usize, 0usize);
    let mut todo = vec![u.dir.clone()];
    while let Some(dir) = todo.pop() {
        for e in std::fs::read_dir(&dir).map_err(|e| e.to_string())? {
            let p = e.map_err(|e| e.to_string())?.path();
            let rel = p.strip_prefix(&u.dir).map_err(|_| "outside the folder")?;
            let rel = std::str::from_utf8(rel.as_os_str().as_bytes()).map_err(|_| "name not UTF-8")?.to_string();
            let t = std::fs::symlink_metadata(&p).map_err(|e| format!("{rel:?}: {e}"))?.file_type();
            if t.is_dir() {
                if !u.folders.contains(&rel) {
                    return Err(format!("{rel:?}: folder not in the zip"));
                }
                folders += 1;
                todo.push(p);
            } else if t.is_file() {
                let want = u.files.get(&rel).ok_or(format!("{rel:?}: file not in the zip"))?;
                use std::os::unix::fs::OpenOptionsExt;
                let mut f = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC).open(&p).map_err(|e| format!("{rel:?}: {e}"))?;
                let mut h = Sha256::new();
                std::io::copy(&mut f, &mut h).map_err(|e| format!("{rel:?}: {e}"))?;
                if <[u8; 32]>::from(h.finalize()) != *want {
                    return Err(format!("{rel:?}: changed since the check"));
                }
                files += 1;
            } else {
                return Err(format!("{rel:?}: link or other non-file"));
            }
        }
    }
    if files != u.files.len() || folders != u.folders.len() {
        return Err("files or folders missing".into());
    }
    Ok(())
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

// ---------- Security.framework (plain FFI; no crate in the tree wraps SecKey) ----------

type CFTypeRef = *const c_void;
// Only the address of the callback tables is used. Same opaque shape as brave.rs, so the two
// declarations of CFDictionaryCreate agree.
#[repr(C)]
struct CfCallbacks {
    _opaque: [u8; 0],
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFTypeDictionaryKeyCallBacks: CfCallbacks;
    static kCFTypeDictionaryValueCallBacks: CfCallbacks;
    fn CFDataCreate(alloc: CFTypeRef, bytes: *const u8, len: isize) -> CFTypeRef;
    fn CFDictionaryCreate(alloc: CFTypeRef, keys: *const CFTypeRef, values: *const CFTypeRef, n: isize, kcb: *const CfCallbacks, vcb: *const CfCallbacks) -> CFTypeRef;
    fn CFRelease(cf: CFTypeRef);
}

#[link(name = "Security", kind = "framework")]
extern "C" {
    static kSecAttrKeyType: CFTypeRef;
    static kSecAttrKeyTypeRSA: CFTypeRef;
    static kSecAttrKeyTypeECSECPrimeRandom: CFTypeRef;
    static kSecAttrKeyClass: CFTypeRef;
    static kSecAttrKeyClassPublic: CFTypeRef;
    static kSecKeyAlgorithmRSASignatureMessagePKCS1v15SHA256: CFTypeRef;
    static kSecKeyAlgorithmECDSASignatureMessageX962SHA256: CFTypeRef;
    fn SecKeyCreateWithData(data: CFTypeRef, attrs: CFTypeRef, err: *mut CFTypeRef) -> CFTypeRef;
    fn SecKeyVerifySignature(k: CFTypeRef, alg: CFTypeRef, data: CFTypeRef, sig: CFTypeRef, err: *mut CFTypeRef) -> u8;
}

/// Owns one CF object and releases it once.
struct Cf(CFTypeRef);
impl Drop for Cf {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) }
        }
    }
}

fn cf_data(b: &[u8]) -> Cf {
    // SAFETY: CFDataCreate copies `len` bytes from a valid slice.
    Cf(unsafe { CFDataCreate(std::ptr::null(), b.as_ptr(), b.len() as isize) })
}

fn cf_dict(keys: &[CFTypeRef], values: &[CFTypeRef]) -> Cf {
    // SAFETY: both arrays hold `keys.len()` valid CF objects; the CFType callbacks retain them.
    Cf(unsafe { CFDictionaryCreate(std::ptr::null(), keys.as_ptr(), values.as_ptr(), keys.len() as isize, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks) })
}

/// One CRX proof. `key` is PKCS#1 RSAPublicKey DER, or the X9.63 point for P-256.
fn sec_verify(kind: Kind, key: &[u8], msg: &[u8], sig: &[u8]) -> bool {
    // SAFETY: every CF object is made here, checked for null, and released by `Cf`. The
    // Security constants are framework statics, valid for the life of the process.
    unsafe {
        let typ = if kind == Kind::Rsa { kSecAttrKeyTypeRSA } else { kSecAttrKeyTypeECSECPrimeRandom };
        let attrs = cf_dict(&[kSecAttrKeyType, kSecAttrKeyClass], &[typ, kSecAttrKeyClassPublic]);
        let data = cf_data(key);
        if attrs.0.is_null() || data.0.is_null() {
            return false;
        }
        let mut err: CFTypeRef = std::ptr::null();
        let k = Cf(SecKeyCreateWithData(data.0, attrs.0, &mut err));
        drop(Cf(err));
        if k.0.is_null() {
            return false;
        }
        let alg = if kind == Kind::Rsa { kSecKeyAlgorithmRSASignatureMessagePKCS1v15SHA256 } else { kSecKeyAlgorithmECDSASignatureMessageX962SHA256 };
        let (m, s) = (cf_data(msg), cf_data(sig));
        if m.0.is_null() || s.0.is_null() {
            return false;
        }
        let mut err2: CFTypeRef = std::ptr::null();
        let ok = SecKeyVerifySignature(k.0, alg, m.0, s.0, &mut err2) == 1;
        drop(Cf(err2));
        ok
    }
}

/// The real Apple CRX (3.4.0, 874,850 bytes, saved by spike 13 on 26/11/26) for tests.
#[cfg(any(test, feature = "selftest"))]
pub const FIXTURE: &[u8] = include_bytes!("../../tests-fixtures/apw/apple-pw-3.4.0.crx");

/// Put `bytes` in place as the cached copy (0600, modified now), for the selftest.
#[cfg(any(test, feature = "selftest"))]
pub fn seed_cache(data: &Path, bytes: &[u8]) -> Result<(), String> {
    store(&open_folder(&data.join(FOLDER))?, CACHE, bytes)
}

/// Unpacked folders under `data` (the selftest checks a refusal left none).
#[cfg(any(test, feature = "selftest"))]
pub fn unpacked_count(data: &Path) -> usize {
    std::fs::read_dir(data.join(FOLDER)).map(|d| d.flatten().filter(|e| e.file_name().as_bytes().starts_with(b"unpacked-")).count()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crxzip::testzip::{build as zip, Spec};
    use crate::crxzip::{fields, one, signed_message, EXT_ID, PUBLISHER_KEY_SHA256};
    use std::cell::Cell;

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFNumberCreate(alloc: CFTypeRef, kind: isize, v: *const c_void) -> CFTypeRef;
        fn CFDataGetBytePtr(d: CFTypeRef) -> *const u8;
        fn CFDataGetLength(d: CFTypeRef) -> isize;
    }
    #[link(name = "Security", kind = "framework")]
    extern "C" {
        static kSecAttrKeySizeInBits: CFTypeRef;
        fn SecKeyCreateRandomKey(params: CFTypeRef, err: *mut CFTypeRef) -> CFTypeRef;
        fn SecKeyCopyPublicKey(k: CFTypeRef) -> CFTypeRef;
        fn SecKeyCopyExternalRepresentation(k: CFTypeRef, err: *mut CFTypeRef) -> CFTypeRef;
        fn SecKeyCreateSignature(k: CFTypeRef, alg: CFTypeRef, data: CFTypeRef, err: *mut CFTypeRef) -> CFTypeRef;
    }

    /// An RSA 2048 key in memory only (not permanent, so never in the keychain and no prompt).
    struct TestKey(Cf);
    impl TestKey {
        fn new() -> TestKey {
            unsafe {
                let bits = 2048i32;
                let n = Cf(CFNumberCreate(std::ptr::null(), 3, (&bits as *const i32).cast())); // kCFNumberSInt32Type
                let p = cf_dict(&[kSecAttrKeyType, kSecAttrKeySizeInBits], &[kSecAttrKeyTypeRSA, n.0]);
                let mut err: CFTypeRef = std::ptr::null();
                let k = Cf(SecKeyCreateRandomKey(p.0, &mut err));
                drop(Cf(err));
                assert!(!k.0.is_null(), "test key");
                TestKey(k)
            }
        }
        fn bytes(d: &Cf) -> Vec<u8> {
            unsafe { std::slice::from_raw_parts(CFDataGetBytePtr(d.0), CFDataGetLength(d.0) as usize).to_vec() }
        }
        /// SubjectPublicKeyInfo DER, the form a CRX carries.
        fn spki(&self) -> Vec<u8> {
            let pkcs1 = unsafe {
                let pubk = Cf(SecKeyCopyPublicKey(self.0 .0));
                let mut err: CFTypeRef = std::ptr::null();
                let d = Cf(SecKeyCopyExternalRepresentation(pubk.0, &mut err));
                drop(Cf(err));
                Self::bytes(&d)
            };
            let alg = [0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01, 0x05, 0x00];
            let mut bit = vec![0u8];
            bit.extend_from_slice(&pkcs1);
            let mut body = alg.to_vec();
            body.extend(der_wrap(0x03, &bit));
            der_wrap(0x30, &body)
        }
        fn sign(&self, msg: &[u8]) -> Vec<u8> {
            unsafe {
                let m = cf_data(msg);
                let mut err: CFTypeRef = std::ptr::null();
                let d = Cf(SecKeyCreateSignature(self.0 .0, kSecKeyAlgorithmRSASignatureMessagePKCS1v15SHA256, m.0, &mut err));
                drop(Cf(err));
                Self::bytes(&d)
            }
        }
    }

    fn der_wrap(tag: u8, body: &[u8]) -> Vec<u8> {
        let mut v = vec![tag];
        let n = body.len();
        if n < 0x80 {
            v.push(n as u8);
        } else if n < 0x100 {
            v.extend([0x81, n as u8]);
        } else {
            v.extend([0x82, (n >> 8) as u8, n as u8]);
        }
        v.extend_from_slice(body);
        v
    }

    fn put_varint(v: &mut Vec<u8>, mut n: u64) {
        while n >= 0x80 {
            v.push((n as u8) | 0x80);
            n >>= 7;
        }
        v.push(n as u8);
    }
    fn put_bytes(v: &mut Vec<u8>, field: u64, b: &[u8]) {
        put_varint(v, field << 3 | 2);
        put_varint(v, b.len() as u64);
        v.extend_from_slice(b);
    }
    fn crx(proofs: &[(u64, Vec<u8>, Vec<u8>)], signed: &[u8], archive: &[u8]) -> Vec<u8> {
        let mut h = vec![];
        for (f, pk, sig) in proofs {
            let mut p = vec![];
            put_bytes(&mut p, 1, pk);
            put_bytes(&mut p, 2, sig);
            put_bytes(&mut h, *f, &p);
        }
        put_bytes(&mut h, 10000, signed);
        let mut out = b"Cr24".to_vec();
        out.extend(3u32.to_le_bytes());
        out.extend((h.len() as u32).to_le_bytes());
        out.extend(h);
        out.extend_from_slice(archive);
        out
    }

    fn verify(b: &[u8]) -> Result<usize, String> {
        crxzip::verify(b, &sec_verify)
    }

    fn tmp() -> PathBuf {
        let d = std::env::temp_dir().join(format!("iron-crx-test-{}", random_hex(8)));
        open_folder(&d).unwrap();
        d.canonicalize().unwrap()
    }

    /// Every damaged or forged copy of the real file. Each must be refused.
    fn forged() -> Vec<(&'static str, Vec<u8>)> {
        let good = FIXTURE;
        let zs = verify(good).expect("the real file checks");
        let (hdr, archive) = (&good[12..zs], &good[zs..]);
        let hf = fields(hdr).unwrap();
        let signed = one(&hf, 10000).unwrap().to_vec();
        let real: Vec<(u64, Vec<u8>, Vec<u8>)> = hf
            .iter()
            .filter(|f| f.0 == 2 || f.0 == 3)
            .map(|(n, _, b)| {
                let pf = fields(b).unwrap();
                (*n, one(&pf, 1).unwrap().to_vec(), one(&pf, 2).unwrap().to_vec())
            })
            .collect();
        let flip = |at: usize| {
            let mut b = good.to_vec();
            b[at] ^= 0x01;
            b
        };
        let key = TestKey::new();
        let pk = key.spki();
        let mut own = vec![];
        put_bytes(&mut own, 1, &Sha256::digest(&pk)[..16]);
        let mut changed = archive.to_vec();
        let mid = changed.len() / 2;
        changed[mid] ^= 1;
        let mut resigned = real.clone();
        resigned[0].2 = key.sign(&signed_message(&signed, &changed));
        let no_pub: Vec<_> = real.iter().filter(|p| Sha256::digest(&p.1)[..] != PUBLISHER_KEY_SHA256).cloned().collect();
        let crx_id = one(&fields(&signed).unwrap(), 1).unwrap().to_vec();
        let no_dev: Vec<_> = real.iter().filter(|p| Sha256::digest(&p.1)[..16] != crx_id[..]).cloned().collect();
        let mut ec_in_rsa = real.clone();
        for p in &mut ec_in_rsa {
            if p.0 == 3 {
                p.0 = 2;
            }
        }
        let mut v2 = good.to_vec();
        v2[4] = 2;
        let mut big = good.to_vec();
        big[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
        let mut out = vec![
            ("one changed byte in a packed file", flip(zs + archive.len() / 2)),
            ("one changed byte in the zip's central directory", flip(good.len() - 30)),
            ("one changed byte in a proof signature", flip(zs - 40)),
            ("Apple's zip signed with another key (its own id)", crx(&[(2, pk.clone(), key.sign(&signed_message(&own, archive)))], &own, archive)),
            ("Apple's zip signed with another key, header claims Apple's id", crx(&[(2, pk.clone(), key.sign(&signed_message(&signed, archive)))], &signed, archive)),
            ("changed zip, first proof re-signed with another key", crx(&resigned, &signed, &changed)),
            ("Web Store publisher proof removed", crx(&no_pub, &signed, archive)),
            ("Apple's own proof removed", crx(&no_dev, &signed, archive)),
            ("the publisher's EC key in the RSA field", crx(&ec_in_rsa, &signed, archive)),
            ("empty file", vec![]),
            ("version field says CRX2", v2),
            ("header size beyond the file", big),
        ];
        for (name, n) in [("truncated to 11 bytes", 11), ("truncated inside the header", 12 + (zs - 12) / 2), ("truncated right after the header", zs), ("truncated by one byte", good.len() - 1), ("truncated to half", good.len() / 2)] {
            out.push((name, good[..n].to_vec()));
        }
        out
    }

    #[test]
    fn real_apple_crx_checks_and_its_key_maps_to_the_id() {
        let zs = verify(FIXTURE).expect("real CRX");
        let hf = fields(&FIXTURE[12..zs]).unwrap();
        let ids: Vec<String> = hf.iter().filter(|f| f.0 == 2).map(|(_, _, p)| crxzip::id_text(&Sha256::digest(one(&fields(p).unwrap(), 1).unwrap())[..16])).collect();
        assert!(ids.iter().any(|i| i == EXT_ID), "{ids:?}");
    }

    #[test]
    fn every_forged_or_damaged_copy_is_refused() {
        for (name, b) in forged() {
            assert!(verify(&b).is_err(), "accepted: {name}");
        }
    }

    #[test]
    fn every_cut_of_the_header_is_refused_without_panic() {
        let zs = verify(FIXTURE).unwrap();
        for n in 0..zs + 64 {
            assert!(verify(&FIXTURE[..n]).is_err(), "accepted a cut at {n}");
        }
    }

    #[test]
    fn a_signature_check_that_always_says_yes_still_needs_apples_id() {
        // The id rule does not lean on Security.framework: a CRX made with another key fails on
        // its id even if every proof were taken as good.
        let key = TestKey::new();
        let pk = key.spki();
        let mut own = vec![];
        put_bytes(&mut own, 1, &Sha256::digest(&pk)[..16]);
        let b = crx(&[(2, pk.clone(), vec![0])], &own, b"PK");
        assert!(crxzip::verify(&b, &|_, _, _, _| true).unwrap_err().starts_with("wrong id"));
        // The same key with a header that claims Apple's id: its proof is skipped (not pinned).
        let mut apple = vec![];
        put_bytes(&mut apple, 1, &crxzip::APPLE_KEY_SHA256[..16]);
        let b = crx(&[(2, key.spki(), vec![0])], &apple, b"PK");
        assert_eq!(crxzip::verify(&b, &|_, _, _, _| true).unwrap_err(), "no proof by Apple's key");
    }

    #[test]
    fn a_proof_by_an_unknown_key_is_skipped() {
        let zs = verify(FIXTURE).unwrap();
        let (hf, archive) = (fields(&FIXTURE[12..zs]).unwrap(), &FIXTURE[zs..]);
        let signed = one(&hf, 10000).unwrap().to_vec();
        let mut proofs: Vec<(u64, Vec<u8>, Vec<u8>)> = hf
            .iter()
            .filter(|f| f.0 == 2 || f.0 == 3)
            .map(|(n, _, b)| {
                let pf = fields(b).unwrap();
                (*n, one(&pf, 1).unwrap().to_vec(), one(&pf, 2).unwrap().to_vec())
            })
            .collect();
        // A garbage signature by a key nobody pinned does not make the real file fail ...
        proofs.push((2, TestKey::new().spki(), vec![0; 256]));
        assert!(verify(&crx(&proofs, &signed, archive)).is_ok());
        // ... and Security.framework only ever sees the two pinned keys.
        let seen = std::cell::RefCell::new(vec![]);
        let spy = |k: Kind, raw: &[u8], m: &[u8], s: &[u8]| {
            seen.borrow_mut().push(k);
            sec_verify(k, raw, m, s)
        };
        assert!(crxzip::verify(FIXTURE, &spy).is_ok());
        assert_eq!(*seen.borrow(), vec![Kind::Rsa, Kind::EcP256], "the real file's third proof is skipped");
    }

    fn offline() -> Result<Vec<u8>, String> {
        Err("offline".into())
    }

    fn no_download() -> Result<Vec<u8>, String> {
        panic!("the test must not download");
    }

    #[test]
    fn a_fresh_cache_is_used_without_a_download_and_unpacks_and_rehashes() {
        let d = tmp();
        seed_cache(&d, FIXTURE).unwrap();
        let m = std::fs::metadata(d.join(FOLDER).join(CACHE)).unwrap();
        assert_eq!(m.permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(d.join(FOLDER)).unwrap().permissions().mode() & 0o777, 0o700);
        let v = get(&d, &no_download).expect("fresh cache");
        let u = unpack(&v).unwrap();
        assert!(u.files().len() > 10 && u.path().join("manifest.json").exists());
        assert_eq!(std::fs::metadata(u.path()).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(std::fs::metadata(u.path().join("manifest.json")).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(rehash(&u));
        let p = u.path().to_path_buf();
        drop(u);
        assert!(!p.exists(), "Drop deletes the folder");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_tampered_cache_is_refused_with_nothing_unpacked_then_one_download() {
        let d = tmp();
        let mut b = FIXTURE.to_vec();
        let at = b.len() / 3;
        b[at] ^= 0x80;
        seed_cache(&d, &b).unwrap();
        assert_eq!(get(&d, &offline).err(), Some(CHECK_FAILED), "refused, and the one download failed");
        assert_eq!(unpacked_count(&d), 0);
        assert!(!d.join(FOLDER).join(CACHE).exists(), "the refused copy is gone");
        // A truncated cache too; this time the one download in the same call works.
        seed_cache(&d, &FIXTURE[..FIXTURE.len() - 1]).unwrap();
        assert!(get(&d, &|| Ok(FIXTURE.to_vec())).is_ok());
        assert_eq!(std::fs::read(d.join(FOLDER).join(CACHE)).unwrap(), FIXTURE, "replaced by the checked download");
        assert_eq!(unpacked_count(&d), 0);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_cache_that_is_a_link_or_readable_by_others_is_refused() {
        let d = tmp();
        let real = d.join("elsewhere.crx");
        std::fs::write(&real, FIXTURE).unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
        open_folder(&d.join(FOLDER)).unwrap();
        std::os::unix::fs::symlink(&real, d.join(FOLDER).join(CACHE)).unwrap();
        assert_eq!(get(&d, &offline).err(), Some(CHECK_FAILED), "a link");
        assert!(real.exists(), "the link's target is left alone");
        seed_cache(&d, FIXTURE).unwrap();
        std::fs::set_permissions(d.join(FOLDER).join(CACHE), std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(get(&d, &offline).err(), Some(CHECK_FAILED), "0644");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn refresh_rules() {
        let d = tmp();
        let calls = Cell::new(0);
        let ok = || -> Result<Vec<u8>, String> {
            calls.set(calls.get() + 1);
            Ok(FIXTURE.to_vec())
        };
        let fail = || -> Result<Vec<u8>, String> {
            calls.set(calls.get() + 1);
            Err("offline".into())
        };
        // No cache, no network: the connection message.
        assert_eq!(get(&d, &fail).err(), Some(GET_FAILED));
        // No cache: download, check, keep.
        assert!(get(&d, &ok).is_ok());
        assert_eq!(calls.get(), 2);
        assert!(d.join(FOLDER).join(CACHE).exists());
        // Fresh: no download.
        assert!(get(&d, &no_download).is_ok());
        // Old (8 days): a download; if it fails, the old checked copy is used.
        let age = |days: u64| {
            let f = std::fs::OpenOptions::new().write(true).open(d.join(FOLDER).join(CACHE)).unwrap();
            f.set_modified(SystemTime::now() - Duration::from_secs(days * 24 * 3600)).unwrap();
        };
        age(8);
        assert!(get(&d, &fail).is_ok());
        assert_eq!(calls.get(), 3);
        assert!(get(&d, &ok).is_ok());
        assert_eq!(calls.get(), 4);
        assert!(get(&d, &no_download).is_ok(), "the new copy is fresh");
        // A downloaded copy that fails the check is refused and does not replace the cache.
        age(8);
        let bad = || -> Result<Vec<u8>, String> {
            let mut b = FIXTURE.to_vec();
            b[FIXTURE.len() / 2] ^= 1;
            Ok(b)
        };
        assert_eq!(get(&d, &bad).err(), Some(CHECK_FAILED));
        assert_eq!(std::fs::read(d.join(FOLDER).join(CACHE)).unwrap(), FIXTURE);
        // After a failed load the next call downloads.
        load_failed(&d);
        assert!(get(&d, &ok).is_ok());
        assert_eq!(calls.get(), 5);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn rehash_catches_a_changed_added_removed_or_linked_file() {
        let d = tmp();
        let z = zip(&[Spec { deflate: true, ..Spec::file("sub/x.js", b"hello") }, Spec::file("m.json", b"{}")]);
        // Each case unpacks fresh, changes one thing, rehashes, and drops (deletes) its folder.
        let case = |change: &dyn Fn(&Path)| {
            let u = unpack_zip(&z, &d).unwrap();
            change(u.path());
            rehash(&u)
        };
        assert!(case(&|_| {}), "an untouched folder passes");
        assert!(!case(&|p| std::fs::write(p.join("sub/x.js"), b"evil!").unwrap()), "changed file");
        assert!(!case(&|p| std::fs::write(p.join("extra.js"), b"x").unwrap()), "added file");
        assert!(!case(&|p| std::fs::remove_file(p.join("m.json")).unwrap()), "removed file");
        assert!(
            !case(&|p| {
                std::fs::remove_file(p.join("m.json")).unwrap();
                std::os::unix::fs::symlink("/etc/hosts", p.join("m.json")).unwrap();
            }),
            "file swapped for a link"
        );
        assert!(!case(&|p| std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap()), "folder opened up");
        assert!(!case(&|p| std::fs::create_dir(p.join("more")).unwrap()), "added folder");
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 0, "every Drop deleted its folder");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn the_real_file_passes_the_version_floor() {
        let v = check(FIXTURE.to_vec(), Path::new("/nonexistent"), crxzip::MIN_VERSION).expect("fixture");
        assert_eq!(v.version, [3, 4, 0, 0]);
        assert_eq!(v.version, crxzip::MIN_VERSION);
    }

    #[test]
    fn the_highest_version_seen_blocks_a_rollback_and_survives_deletes() {
        let d = tmp();
        seed_cache(&d, FIXTURE).unwrap();
        assert!(get(&d, &no_download).is_ok());
        let folder = open_folder(&d.join(FOLDER)).unwrap();
        // A later version was accepted once (stand-in: write the file as Iron would).
        store(&folder, HIGH, b"3.5").unwrap();
        assert_eq!(std::fs::metadata(d.join(FOLDER).join(HIGH)).unwrap().permissions().mode() & 0o777, 0o600);
        // The 3.4.0 cache is now a rollback: refused and deleted; the one download is 3.4.0 too.
        assert_eq!(get(&d, &|| Ok(FIXTURE.to_vec())).err(), Some(CHECK_FAILED));
        assert!(!d.join(FOLDER).join(CACHE).exists());
        load_failed(&d);
        assert_eq!(std::fs::read(d.join(FOLDER).join(HIGH)).unwrap(), b"3.5", "neither a refused cache nor load_failed deletes it");
        // A file that is not a version fails closed; a lower one never lowers the floor.
        store(&folder, HIGH, b"junk").unwrap();
        assert_eq!(get(&d, &|| Ok(FIXTURE.to_vec())).err(), Some(CHECK_FAILED));
        store(&folder, HIGH, b"1.0").unwrap();
        assert!(get(&d, &|| Ok(FIXTURE.to_vec())).is_ok());
        assert_eq!(read_high(&folder).unwrap(), crxzip::MIN_VERSION);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn unpack_sweeps_leftovers_without_following_links() {
        let (d, outside) = (tmp(), tmp());
        std::fs::write(outside.join("keep.txt"), b"x").unwrap();
        seed_cache(&d, FIXTURE).unwrap();
        let a = d.join(FOLDER);
        std::fs::create_dir_all(a.join("unpacked-old/sub")).unwrap();
        std::fs::write(a.join("unpacked-old/sub/f.js"), b"1").unwrap();
        std::os::unix::fs::symlink(&outside, a.join("unpacked-old/link")).unwrap();
        std::os::unix::fs::symlink(&outside, a.join("unpacked-link")).unwrap();
        std::fs::write(a.join("apple.crx.tmp-dead"), b"1").unwrap();
        std::fs::write(a.join("highest.tmp-dead"), b"1").unwrap();
        std::fs::write(a.join("other.txt"), b"1").unwrap();
        let v = get(&d, &no_download).unwrap();
        let u = unpack(&v).unwrap();
        let mut left: Vec<String> = std::fs::read_dir(&a).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        let fresh = u.path().file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(left, vec![CACHE.to_string(), "other.txt".into(), fresh]);
        assert!(outside.join("keep.txt").exists(), "nothing deleted through a link");
        drop(u);
        std::fs::remove_dir_all(&d).unwrap();
        std::fs::remove_dir_all(&outside).unwrap();
    }

    #[test]
    fn a_link_on_the_way_redirects_nothing() {
        // Stand-in for a swap during the unpack: the links are in place before it starts.
        let (d, outside) = (tmp(), tmp());
        let z = zip(&[Spec::file("sub/deeper/x.js", b"evil"), Spec::file("m.json", b"{}")]);
        let list = crxzip::entries(&z).unwrap();
        for (what, link) in [("an intermediate folder", "sub"), ("the file itself", "m.json")] {
            let root_path = d.join(format!("r-{link}"));
            let root = open_folder(&root_path).unwrap();
            std::os::unix::fs::symlink(&outside, root_path.join(link)).unwrap();
            let mut u = Unpacked { dir: root_path, files: BTreeMap::new(), folders: BTreeSet::new() };
            assert!(write_entries(&z, &list, &root, &mut u).is_err(), "followed a link at {what}");
            assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0, "wrote outside through {what}");
        }
        assert!(outside.exists(), "Drop removed the links, not their target");
        std::fs::remove_dir_all(&d).unwrap();
        std::fs::remove_dir_all(&outside).unwrap();
    }

    #[test]
    fn every_bad_zip_is_refused_and_writes_nothing() {
        let d = tmp();
        let big = vec![b'a'; (crxzip::MAX_ENTRY + 1) as usize];
        let bomb = vec![0u8; 4 << 20];
        let fifteen = Some(15 << 20);
        let good = zip(&[Spec::file("manifest.json", b"{}"), Spec::file("b.js", b"2")]);
        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("`..` at the start", zip(&[Spec::file("../evil.js", b"x")])),
            ("`..` in the middle", zip(&[Spec::file("a/../../evil.js", b"x")])),
            ("absolute path", zip(&[Spec::file("/tmp/evil.js", b"x")])),
            ("backslash path", zip(&[Spec::file("a\\..\\evil.js", b"x")])),
            ("symbolic link entry", zip(&[Spec { mode: 0o120777, ..Spec::file("link", b"/etc/passwd") }])),
            ("fifo entry", zip(&[Spec { mode: 0o010644, ..Spec::file("fifo", b"") }])),
            ("duplicate name", zip(&[Spec::file("a.js", b"1"), Spec::file("a.js", b"2")])),
            ("duplicate name (case only)", zip(&[Spec::file("a.js", b"1"), Spec::file("A.js", b"2")])),
            ("entry over the size cap", zip(&[Spec::file("big.bin", &big)])),
            (
                "total over the cap (five 15 MB entries declared)",
                zip(&[
                    Spec { size: fifteen, deflate: true, ..Spec::file("1", b"") },
                    Spec { size: fifteen, deflate: true, ..Spec::file("2", b"") },
                    Spec { size: fifteen, deflate: true, ..Spec::file("3", b"") },
                    Spec { size: fifteen, deflate: true, ..Spec::file("4", b"") },
                    Spec { size: fifteen, deflate: true, ..Spec::file("5", b"") },
                ]),
            ),
            ("declared size smaller than the real data (bomb)", zip(&[Spec { deflate: true, size: Some(1000), ..Spec::file("bomb.bin", &bomb) }])),
            ("bad CRC after a good file", zip(&[Spec::file("ok.js", b"fine"), Spec { crc: Some(1), ..Spec::file("a.js", b"hello") }])),
            ("encrypted flag", zip(&[Spec { flags: 1, ..Spec::file("a.js", b"hello") }])),
            ("empty component", zip(&[Spec::file("a//b.js", b"1")])),
            ("file and folder with one name", zip(&[Spec::file("a", b"1"), Spec::file("a/b.js", b"2")])),
            ("truncated archive", good[..good.len() - 5].to_vec()),
            ("not a zip", b"hello world, not a zip at all".to_vec()),
            ("decomposed Unicode name (e + combining accent)", zip(&[Spec::file("e\u{301}.js", b"1")])),
            ("composed and decomposed forms of one name", zip(&[Spec::file("\u{e9}.js", b"1"), Spec::file("e\u{301}.js", b"2")])),
        ];
        for (name, z) in cases {
            assert!(unpack_zip(&z, &d).is_err(), "accepted: {name}");
            assert_eq!(std::fs::read_dir(&d).unwrap().count(), 0, "left something for: {name}");
        }
        std::fs::remove_dir_all(&d).unwrap();
    }
}
