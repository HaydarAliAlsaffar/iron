// Profiles (Phase 7 item 5). One profile runs at a time; a switch relaunches Iron.
// A profile is a data folder plus a WebKit store. The first profile is the data folder Iron always
// had (the "root") with WebKit's default store: none of its files move. Every other profile gets
// `<root>/profiles/<first 8 of its id>/` (0700) and WebKit's `dataStoreForIdentifier:` with the same id.
// `<root>/profiles.json` lists them. With only the first profile the file does not exist and the
// pick costs one failed open at launch.
// Names come from Ali (a text box), so they are checked. Paths are built only from an id this file
// made and checked (32 lowercase hex characters), never from a name.
// Everything else that is per profile (cookies aside) is free: it lives under the data folder this
// file picks (browser.db, session, home, dark.json, filters, rule lists, user scripts, the sleep
// marker, open.sock, the agent socket, the password helper's folders). One lock, `<root>/app.lock`,
// covers the whole root: one Iron at a time, whatever the profile.
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The first profile's id. It is not a WebKit store id: the first profile uses the default store.
pub const FIRST: &str = "default";
const FIRST_NAME: &str = "Default";
pub const FILE: &str = "profiles.json";
/// Inside the first profile's own data folder: any recursive clear or export of the root must skip it.
pub const DIR: &str = "profiles";
pub const TRASH: &str = ".trash";
pub const NAME_MAX: usize = 40;
pub const MAX_PROFILES: usize = 20;
const READY: &str = "ready";
const DELETING: &str = "deleting";
/// A bigger profiles.json is not read (it is a short list).
const FILE_MAX: u64 = 64 * 1024;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Entry {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub last_used: i64,
    #[serde(default = "ready")]
    pub state: String,
}

fn ready() -> String {
    READY.into()
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct List {
    /// The profile the last start opened (a second Iron sends its links to this one).
    #[serde(default)]
    pub pick: Option<String>,
    /// Set by a switch just before the relaunch; the next start tries it and clears it.
    #[serde(default)]
    pub switch_to: Option<String>,
    #[serde(default)]
    pub profiles: Vec<Entry>,
}

impl List {
    fn get(&self, id: &str) -> Option<&Entry> {
        self.profiles.iter().find(|e| e.id == id)
    }

    fn name_of(&self, id: &str) -> String {
        self.get(id).map_or_else(|| FIRST_NAME.to_string(), |e| e.name.clone())
    }

    /// The list as read from disk, or why it can't be used. Anything odd fails the whole file (bad
    /// id, bad name, unknown state, a repeated id, two ids that share a folder name, too many, a pick
    /// naming no entry): Iron then opens only the first profile and writes nothing, so the file stays
    /// as it was for a look by hand. The first profile is added if the file lacks it.
    fn check(mut self) -> Result<Self, String> {
        if self.profiles.len() > MAX_PROFILES {
            return Err("it lists too many profiles".into());
        }
        let mut ids: Vec<&str> = vec![];
        let mut folders: Vec<&str> = vec![];
        for e in &self.profiles {
            if !(e.id == FIRST || valid_id(&e.id)) {
                return Err("an entry has a bad id".into());
            }
            if check_name(&e.name).ok().as_deref() != Some(e.name.as_str()) {
                return Err("an entry has a bad name".into());
            }
            if !(e.state == READY || e.state == DELETING) || (e.id == FIRST && e.state != READY) {
                return Err("an entry has a bad state".into());
            }
            if ids.contains(&e.id.as_str()) {
                return Err("an id is listed twice".into());
            }
            ids.push(&e.id);
            let folder = if e.id == FIRST { FIRST } else { &e.id[..SHORT] };
            #[cfg(feature = "selftest")]
            let skip = test::control("alias"); // negative control: folder names are not compared
            #[cfg(not(feature = "selftest"))]
            let skip = false;
            if folders.contains(&folder) && !skip {
                return Err("two profiles share one folder".into());
            }
            folders.push(folder);
        }
        for p in [&self.pick, &self.switch_to].into_iter().flatten() {
            if p != FIRST && !ids.contains(&p.as_str()) {
                return Err("it picks a profile it does not list".into());
            }
        }
        if self.get(FIRST).is_none() {
            self.profiles.insert(0, Entry { id: FIRST.into(), name: FIRST_NAME.into(), last_used: 0, state: READY.into() });
        }
        Ok(self)
    }

    /// Profiles that can be opened, in list order.
    pub fn usable(&self) -> impl Iterator<Item = &Entry> {
        self.profiles.iter().filter(|e| e.state == READY)
    }
}

/// The profile this Iron runs. Set once, at the pick, before anything uses the data folder.
pub struct Running {
    pub id: String,
    /// The WebKit store id; None for the first profile (the default store).
    pub uuid: Option<[u8; 16]>,
    pub root: PathBuf,
    /// Why the wanted profile did not open (shown in the chrome after the restore).
    pub note: Option<String>,
    /// Its folder (the root for the first profile).
    pub dir: PathBuf,
}

static RUNNING: OnceLock<Running> = OnceLock::new();

pub fn running() -> Option<&'static Running> {
    RUNNING.get()
}

/// The store the running profile's views and cookie calls use: None before the pick (callers fail
/// closed), Some(None) for WebKit's default store, Some(Some(id)) for a profile's own store.
pub fn store_id() -> Option<Option<[u8; 16]>> {
    #[cfg(feature = "selftest")]
    if let Some(o) = *test::STORE.lock().unwrap_or_else(|e| e.into_inner()) {
        return Some(o);
    }
    running().map(|r| r.uuid)
}

/// A selftest or diagnostic run's (`--selftest`, `--probe`, `--shots`, `--crash-probe`) own persistent WebKit store, used in place of the default store (Ali's real one).
/// The same id every run and in every child, so a group that restarts keeps its data.
#[cfg(feature = "selftest")]
pub fn selftest_store() -> Option<[u8; 16]> {
    std::env::args().any(|a| matches!(a.as_str(), "--selftest" | "--probe" | "--shots" | "--crash-probe")).then_some(*b"IronSelftestStor")
}

/// What the pick found. `list` is None when profiles.json is missing or unreadable (then nothing is
/// ever written back: a file Iron cannot read is not replaced).
pub struct Picked {
    pub dir: PathBuf,
    pub id: String,
    list: Option<List>,
    /// This start came from a switch (the window takes the focus: the relaunch runs in the background).
    pub switched: bool,
    /// Why the wanted profile did not open, for the chrome.
    pub note: Option<String>,
}

/// A profile id of ours: 32 lowercase hex characters, not all zero (WebKit throws on a zero id).
pub fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) && id.bytes().any(|b| b != b'0')
}

fn uuid_of(id: &str) -> Option<[u8; 16]> {
    if !valid_id(id) {
        return None;
    }
    let mut out = [0u8; 16];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&id[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

/// Characters that hide or reorder text: bidi marks and overrides, zero width, line separators, soft
/// hyphen, joiners and variation selectors, tag characters, Hangul fillers.
fn hidden_char(c: char) -> bool {
    matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2028}' | '\u{2029}' | '\u{2060}'..='\u{2069}' | '\u{061C}' | '\u{FEFF}' | '\u{00AD}' | '\u{034F}' | '\u{180E}' | '\u{FE00}'..='\u{FE0F}' | '\u{E0000}'..='\u{E007F}' | '\u{115F}' | '\u{1160}' | '\u{3164}' | '\u{FFA0}')
}

/// Ali's name for a profile, trimmed, or why it is refused. The name is only ever shown (menu text);
/// it never becomes part of a path.
pub fn check_name(raw: &str) -> Result<String, &'static str> {
    let n = raw.trim();
    if n.chars().all(|c| c.is_whitespace() || hidden_char(c)) {
        return Err("Type a name.");
    }
    if n.chars().count() > NAME_MAX {
        return Err("Use 40 characters or fewer.");
    }
    if n.chars().any(|c| c.is_control() || hidden_char(c)) {
        return Err("The name has a hidden or control character.");
    }
    if n.contains(['/', '\\', ':']) {
        return Err("Leave out / \\ and :.");
    }
    if n.chars().all(|c| c == '.') {
        return Err("A name can't be only dots.");
    }
    Ok(n.to_string())
}

fn now_s() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// A new random id (a version 4 UUID, as hex).
fn new_id() -> String {
    let mut b = [0u8; 16];
    #[cfg(target_os = "macos")]
    // SAFETY: the buffer is valid for 16 bytes.
    unsafe {
        libc::arc4random_buf(b.as_mut_ptr().cast(), b.len())
    };
    // shortcut: not a crypto source on Windows (the id only has to be unique); use the OS RNG in 2c.
    #[cfg(not(target_os = "macos"))]
    {
        use std::hash::{BuildHasher, Hasher};
        for half in b.chunks_mut(8) {
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
            half.copy_from_slice(&h.finish().to_le_bytes());
        }
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// profiles.json: Ok(None) if it does not exist, Err if it exists but cannot be used.
fn read(root: &Path) -> Result<Option<List>, String> {
    let path = root.join(FILE);
    let m = match std::fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    if !m.is_file() || m.len() > FILE_MAX {
        return Err("profiles.json is not a small regular file".into());
    }
    let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let list = serde_json::from_str::<List>(&text).map_err(|e| format!("profiles.json: {e}"))?;
    list.check().map(Some)
}

/// The list to change: the file's, or a new one holding only the first profile. A file that exists
/// but cannot be read is never replaced.
fn read_for_write(root: &Path) -> Result<List, String> {
    match read(root)? {
        Some(l) => Ok(l),
        None => List { pick: Some(FIRST.into()), switch_to: None, profiles: vec![] }.check(),
    }
}

/// A temp file of its own (create_new, owner-only), fsync, rename, fsync the folder. Callers hold OPS.
fn write(root: &Path, list: &List) -> Result<(), String> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let tmp = root.join(format!("{FILE}.{}.{}.tmp", std::process::id(), NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    let go = || -> std::io::Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&tmp)?;
        file.write_all(&serde_json::to_vec_pretty(list)?)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, root.join(FILE))?;
        #[cfg(unix)]
        std::fs::File::open(root)?.sync_all()?;
        Ok(())
    };
    go().map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("profiles.json could not be saved: {e}")
    })
}

/// Every read-modify-write of profiles.json, with its folder and WebKit steps, runs under this one
/// lock (menu actions run on threads of their own). Only one Iron writes: the one holding the root lock.
/// Never taken on the main thread (a delete holds it while it waits for the main thread).
static OPS: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn ops() -> Option<std::sync::MutexGuard<'static, ()>> {
    #[cfg(feature = "selftest")]
    if test::control("nomutex") {
        return None; // negative control: no serialising
    }
    Some(OPS.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Selftest: hold every read-modify-write open this long between its read and its write.
#[cfg(feature = "selftest")]
fn rmw_pause() {
    let ms = test::RMW_PAUSE_MS.load(std::sync::atomic::Ordering::SeqCst);
    if ms > 0 {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
}
#[cfg(not(feature = "selftest"))]
fn rmw_pause() {}

/// `dir` as a private folder of ours: made 0700 if missing; if there, a real folder (not a link)
/// owned by this user, set to 0700.
fn private_dir(dir: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(dir) {
        Ok(m) => {
            #[cfg(target_os = "macos")]
            {
                use std::os::unix::fs::MetadataExt;
                // SAFETY: getuid has no failure mode.
                if !m.file_type().is_dir() || m.uid() != unsafe { libc::getuid() } {
                    return Err("its folder is not a folder of yours".into());
                }
            }
            #[cfg(not(target_os = "macos"))]
            if !m.file_type().is_dir() {
                return Err("its folder is not a folder".into());
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => std::fs::create_dir(dir).map_err(|e| format!("its folder could not be made: {e}"))?,
        Err(e) => return Err(e.to_string()),
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// The folder of profile `id` (only for an id that passed `valid_id`).
/// The folder is named by the id's first 8 characters, not all 32: a Unix socket path (open.sock,
/// agent.sock) must fit in 104 bytes, and `<Application Support>/app.iron.browser/profiles/<32>/` would
/// not leave room. `create` makes sure no two profiles share the 8.
pub fn dir_of(root: &Path, id: &str) -> PathBuf {
    if id == FIRST {
        root.to_path_buf()
    } else {
        root.join(DIR).join(&id[..SHORT.min(id.len())])
    }
}

/// How many characters of the id name its folder.
const SHORT: usize = 8;

/// Open profile `id` from `list`: its folder made or checked. Err says why, in words for Ali.
fn open(root: &Path, list: &List, id: &str) -> Result<PathBuf, String> {
    let e = list.get(id).ok_or("it is not in the list")?;
    if e.state != READY {
        return Err("it is being deleted".into());
    }
    #[cfg(not(target_os = "macos"))]
    if id != FIRST {
        // shortcut: WebView2 has no per-profile store wired yet, so only the first profile opens on Windows (2c).
        return Err("profiles need the Mac build".into());
    }
    if id != FIRST {
        #[cfg(feature = "selftest")]
        if test::FAIL_OPEN.lock().unwrap_or_else(|e| e.into_inner()).as_deref() == Some(id) {
            return Err("the selftest made it fail".into());
        }
        #[cfg(feature = "selftest")]
        if test::control("opencheck") {
            return Ok(dir_of(root, id)); // negative control: the folder is not checked
        }
        private_dir(&root.join(DIR))?;
        private_dir(&dir_of(root, id))?;
    }
    Ok(dir_of(root, id))
}

/// Pick the profile for this start, after the root lock and before anything reads the profile's
/// folder. Writes nothing (`commit` does that). A switch that fails opens the profile
/// that ran before it and says why; anything else that is wrong opens the first profile, never a guess.
pub fn pick(root: &Path) -> Picked {
    let first = |list: Option<List>, note: Option<String>| Picked { dir: root.to_path_buf(), id: FIRST.into(), list, switched: false, note };
    let list = match read(root) {
        Ok(Some(l)) => l,
        Ok(None) => return set_running(root, first(None, None)),
        Err(e) => {
            crate::crumbs::note("profiles", &format!("profiles.json unusable, the first profile opens: {e}"));
            return set_running(root, first(None, Some(format!("Iron's profile list has a problem ({e}), so it opened only the first profile and changed nothing."))));
        }
    };
    let before = list.pick.clone().unwrap_or_else(|| FIRST.into());
    let picked = match list.switch_to.clone() {
        Some(to) => match open(root, &list, &to) {
            Ok(dir) => Picked { dir, id: to, list: None, switched: true, note: None },
            Err(why) => {
                crate::crumbs::note("profiles", &format!("switch failed: {why}"));
                let note = Some(format!("Could not open the profile {}: {why}. Iron opened {} again.", list.name_of(&to), list.name_of(&before)));
                match open(root, &list, &before) {
                    Ok(dir) => Picked { dir, id: before.clone(), list: None, switched: true, note },
                    Err(why_before) => {
                        let note = Some(format!("Could not open the profile {} ({why}) or {} ({why_before}). Iron opened the first profile.", list.name_of(&to), list.name_of(&before)));
                        Picked { switched: true, ..first(None, note) }
                    }
                }
            }
        },
        None => match open(root, &list, &before) {
            Ok(dir) => Picked { dir, id: before.clone(), list: None, switched: false, note: None },
            Err(why) => {
                crate::crumbs::note("profiles", &format!("the picked profile did not open, the first one does: {why}"));
                first(None, Some(format!("Could not open the profile {}: {why}. Iron opened the first profile.", list.name_of(&before))))
            }
        },
    };
    set_running(root, Picked { list: Some(list), ..picked })
}

fn set_running(root: &Path, p: Picked) -> Picked {
    let uuid = uuid_of(&p.id);
    let _ = RUNNING.set(Running { id: p.id.clone(), uuid, root: root.to_path_buf(), note: p.note.clone(), dir: p.dir.clone() });
    p
}

/// A note found after the pick (a failed commit), shown with the pick's own note.
static LATE_NOTE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// After the root lock: save which profile runs (a second Iron reads it to find this one) and clear a
/// switch. Nothing to write when there is no profiles.json. If the save fails, `forward_dir` still
/// finds this Iron by its socket, and the chrome says so.
pub fn commit(p: &Picked) {
    let Some(root) = running().map(|r| r.root.clone()) else { return };
    if p.list.is_none() {
        return;
    }
    let _ops = ops();
    let r = match read(&root) {
        Ok(Some(mut list)) => {
            list.pick = Some(p.id.clone());
            list.switch_to = None;
            let now = now_s();
            if let Some(e) = list.profiles.iter_mut().find(|e| e.id == p.id) {
                e.last_used = now;
            }
            write(&root, &list)
        }
        Ok(None) => Err("profiles.json is gone".into()),
        Err(e) => Err(e),
    };
    if let Err(e) = r {
        crate::crumbs::note("profiles", &format!("commit: {e}"));
        *LATE_NOTE.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!("Iron could not save which profile is open ({e}). Links from other apps still find it."));
    }
}

/// How long a relaunch waits for the Iron it replaces to quit.
const AFTER_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

/// Why the root lock was not taken. `Busy`: another Iron runs (forward the links). `Slow`: the Iron
/// this relaunch replaces did not quit in time (say so, do not forward to an Iron that is closing).
pub enum LockError {
    Busy,
    Slow,
    Other(std::io::Error),
}

/// The one lock of the data root (`app.lock`, the file the first profile always used), taken before
/// profiles.json is read and kept for the life of the process: one Iron at a time, whatever the
/// profile. A relaunch from a switch (`--after-pid <pid>`) waits for that Iron to quit first.
pub fn lock_root(root: &Path) -> Result<std::fs::File, LockError> {
    #[cfg(feature = "selftest")]
    if test::control("rootlock") {
        return std::fs::File::open(root).map_err(LockError::Other); // negative control: no root lock
    }
    let busy = |e: &std::io::Error| e.kind() == std::io::ErrorKind::WouldBlock;
    match crate::db::lock_dir(root) {
        Err(e) if busy(&e) => {}
        r => return r.map_err(LockError::Other),
    }
    let Some(pid) = after_pid(std::env::args().skip(1)).filter(|_| !nowait()) else { return Err(LockError::Busy) };
    if !wait_exit(pid, AFTER_WAIT) {
        return Err(LockError::Slow);
    }
    // The kernel drops a dead process's locks as it exits; allow a moment for that.
    let end = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        match crate::db::lock_dir(root) {
            Err(e) if busy(&e) && std::time::Instant::now() < end => std::thread::sleep(std::time::Duration::from_millis(50)),
            Err(e) if busy(&e) => return Err(LockError::Busy),
            r => return r.map_err(LockError::Other),
        }
    }
}

#[cfg(feature = "selftest")]
fn nowait() -> bool {
    test::control("nowait") // negative control: a relaunch does not wait for the old Iron
}
#[cfg(not(feature = "selftest"))]
fn nowait() -> bool {
    false
}

/// The `--after-pid <pid>` a switch passes to its relaunch: exactly one, plain digits, a pid above 1
/// that is not this process. Anything else is ignored (no wait).
fn after_pid(args: impl Iterator<Item = String>) -> Option<i32> {
    let args: Vec<String> = args.collect();
    let at: Vec<usize> = args.iter().enumerate().filter(|(_, a)| *a == "--after-pid").map(|(i, _)| i).collect();
    let [i] = at[..] else { return None };
    let v = args.get(i + 1)?;
    if v.is_empty() || v.len() > 10 || !v.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    v.parse::<i32>().ok().filter(|&p| p > 1 && p != std::process::id() as i32)
}

/// Wait for `pid` to exit (kqueue NOTE_EXIT), at most `limit`. True when it is gone, or is not an Iron
/// (another program's pid is never waited for).
#[cfg(target_os = "macos")]
fn wait_exit(pid: i32, limit: std::time::Duration) -> bool {
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the buffer is valid for its size; the call writes at most that many bytes.
    let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if n <= 0 {
        return true; // gone already
    }
    let path = std::fs::canonicalize(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(&buf[..n as usize]));
    if path.ok() != std::env::current_exe().ok().and_then(|e| std::fs::canonicalize(e).ok()) {
        return true;
    }
    // SAFETY: plain kqueue calls on a fd this function owns and closes; the event structs are
    // fully initialised and live across the calls.
    unsafe {
        let kq = libc::kqueue();
        if kq < 0 {
            return false;
        }
        let ch = libc::kevent { ident: pid as usize, filter: libc::EVFILT_PROC, flags: libc::EV_ADD | libc::EV_ONESHOT, fflags: libc::NOTE_EXIT, data: 0, udata: std::ptr::null_mut() };
        let mut ev: libc::kevent = std::mem::zeroed();
        let ts = libc::timespec { tv_sec: limit.as_secs() as libc::time_t, tv_nsec: 0 };
        let r = libc::kevent(kq, &ch, 1, &mut ev, 1, &ts);
        let err = std::io::Error::last_os_error().raw_os_error();
        libc::close(kq);
        match r {
            0 => false, // timed out
            r if r > 0 && ev.flags & libc::EV_ERROR == 0 => true,
            // ESRCH: it exited before the watch was set.
            r if r > 0 && ev.data == libc::ESRCH as isize => true,
            r if r < 0 && err == Some(libc::ESRCH) => true,
            // kqueue refused the watch: ask the pid itself until the limit.
            _ => {
                let end = std::time::Instant::now() + limit;
                while libc::kill(pid, 0) == 0 && std::time::Instant::now() < end {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                libc::kill(pid, 0) != 0
            }
        }
    }
}
#[cfg(not(target_os = "macos"))]
fn wait_exit(_: i32, _: std::time::Duration) -> bool {
    false // shortcut: no relaunch wait off the Mac, profiles are Mac only for now (2c)
}

/// For a second Iron that did not get the root lock: the folder whose open.sock answers. The saved
/// pick first (a failed commit can leave it stale), then the root and every usable profile; if none
/// answers yet (the running Iron is still starting), the pick. Reads only.
pub fn forward_dir(root: &Path) -> PathBuf {
    let list = read(root).ok().flatten();
    let picked = list.as_ref().and_then(|l| l.pick.clone().filter(|id| l.get(id).is_some_and(|e| e.state == READY))).map_or_else(|| root.to_path_buf(), |id| dir_of(root, &id));
    #[cfg(unix)]
    {
        let mut dirs = vec![picked.clone(), root.to_path_buf()];
        dirs.extend(list.iter().flat_map(|l| l.usable()).filter(|e| e.id != FIRST).map(|e| dir_of(root, &e.id)));
        if let Some(d) = dirs.into_iter().find(|d| std::os::unix::net::UnixStream::connect(d.join(crate::links::SOCKET)).is_ok()) {
            return d;
        }
    }
    picked
}

/// Held for the life of the process: the root lock.
#[allow(dead_code)]
pub struct Locks(pub std::fs::File);

/// The quit of a switch (main.rs, after the session is saved): start the next Iron without waiting
/// for it. It waits for this process to exit (`--after-pid`), then takes the root lock.
pub fn on_exit() {
    if switching() {
        relaunch();
    }
}

/// Start Iron again: `open -n` on the .app (LaunchServices, as Tauri's restart does), or the binary
/// itself outside a bundle, with `--after-pid <this pid>` and nothing else (a link on the first command
/// line must not open again). Not waited for: Tauri's own restart waits for `open`, which could stall
/// against a new Iron waiting for this one.
fn relaunch() {
    use std::process::{Command, Stdio};
    let Ok(exe) = std::env::current_exe() else { return };
    let named = |p: Option<&Path>, n: &str| p.and_then(|p| p.file_name()).is_some_and(|f| f == n);
    let macos = exe.parent();
    let contents = macos.and_then(Path::parent);
    let app = contents.and_then(Path::parent).filter(|a| named(macos, "MacOS") && named(contents, "Contents") && a.extension().is_some_and(|x| x == "app"));
    let pid = std::process::id().to_string();
    let mut cmd = match app {
        Some(a) => {
            let mut c = Command::new("/usr/bin/open");
            c.arg("-n").arg(a).arg("--args");
            c
        }
        None => Command::new(&exe),
    };
    cmd.arg("--after-pid").arg(&pid);
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    if let Err(e) = cmd.spawn() {
        crate::crumbs::note("profiles", &format!("switch: relaunch failed: {e}"));
    }
}

/// The folder one part of Iron uses: the profile's `dir`. In a selftest build a negative control can
/// point one part ("db", "apw") at the root instead, to prove the isolation lines catch it.
pub fn part_dir(part: &str, dir: &Path) -> PathBuf {
    #[cfg(feature = "selftest")]
    if test::control(part) {
        if let Some(r) = running() {
            return r.root.clone();
        }
    }
    let _ = part;
    dir.to_path_buf()
}

/// The profiles to show in the menu and which one runs: (id, name, running).
pub fn menu_list() -> Vec<(String, String, bool)> {
    let Some(r) = running() else { return vec![] };
    let Ok(list) = read(&r.root).and_then(|l| l.map_or_else(|| List::default().check(), Ok)) else {
        // An unusable profiles.json: only the first profile, as the pick did.
        return vec![(FIRST.into(), FIRST_NAME.into(), r.id == FIRST)];
    };
    list.usable().map(|e| (e.id.clone(), e.name.clone(), e.id == r.id)).collect()
}

/// Make a new profile named `raw`: checked name, new id, its 0700 folder, then the list entry.
pub fn create(root: &Path, raw: &str) -> Result<Entry, String> {
    if cfg!(not(target_os = "macos")) {
        return Err("Profiles need the Mac build.".into());
    }
    #[cfg(feature = "selftest")]
    let name = if test::control("name") { raw.to_string() } else { check_name(raw).map_err(String::from)? };
    #[cfg(not(feature = "selftest"))]
    let name = check_name(raw).map_err(String::from)?;
    let _ops = ops();
    let mut list = read_for_write(root)?;
    rmw_pause();
    if list.profiles.iter().any(|e| e.name.to_lowercase() == name.to_lowercase()) {
        return Err("A profile with that name exists.".into());
    }
    if list.profiles.len() >= MAX_PROFILES {
        return Err("Iron keeps at most 20 profiles.".into());
    }
    // A new id whose folder name no profile (or folder) has yet.
    let taken = |id: &str| list.profiles.iter().any(|e| e.id.get(..SHORT) == id.get(..SHORT)) || std::fs::symlink_metadata(dir_of(root, id)).is_ok();
    let id = (0..8).map(|_| new_id()).find(|id| !taken(id)).ok_or("no free profile id")?;
    private_dir(&root.join(DIR))?;
    std::fs::create_dir(dir_of(root, &id)).map_err(|e| format!("its folder could not be made: {e}"))?;
    private_dir(&dir_of(root, &id))?;
    let e = Entry { id, name, last_used: 0, state: READY.into() };
    list.profiles.push(e.clone());
    write(root, &list)?;
    Ok(e)
}

/// Ask for profile `id` at the next start (the switch writes this, then relaunches).
pub fn ask_switch(root: &Path, id: &str) -> Result<(), String> {
    let _ops = ops();
    let mut list = read_for_write(root)?;
    if list.get(id).is_none_or(|e| e.state != READY) {
        return Err("That profile is not in the list.".into());
    }
    if running().is_some_and(|r| r.id == id) {
        return Err("That profile is open now.".into());
    }
    list.switch_to = Some(id.into());
    write(root, &list)
}

/// Step 1 of a delete: mark it `deleting` (saved first, so a crash retries), then move its folder to
/// `profiles/.trash/<id>` (same volume, so it is a rename and can be undone by hand). The WebKit store
/// goes in step 2 (`removed`). Never the first or the running profile.
#[cfg(test)]
fn mark_deleting(root: &Path, id: &str) -> Result<[u8; 16], String> {
    let _ops = ops();
    mark_deleting_locked(root, id)
}

fn mark_deleting_locked(root: &Path, id: &str) -> Result<[u8; 16], String> {
    if id == FIRST {
        return Err("The first profile can't be deleted.".into());
    }
    if running().is_some_and(|r| r.id == id) {
        return Err("The open profile can't be deleted. Switch to another one first.".into());
    }
    let uuid = uuid_of(id).ok_or("That profile is not in the list.")?;
    let mut list = read_for_write(root)?;
    rmw_pause();
    let e = list.profiles.iter_mut().find(|e| e.id == id).ok_or("That profile is not in the list.")?;
    e.state = DELETING.into();
    if list.pick.as_deref() == Some(id) {
        list.pick = Some(FIRST.into());
    }
    if list.switch_to.as_deref() == Some(id) {
        list.switch_to = None;
    }
    write(root, &list)?;
    to_trash(root, id)?;
    Ok(uuid)
}

/// Move the profile's folder into the trash folder (nothing to do if it is there already).
fn to_trash(root: &Path, id: &str) -> Result<(), String> {
    let src = dir_of(root, id);
    let trash = root.join(DIR).join(TRASH);
    let dst = trash.join(id);
    let m = match std::fs::symlink_metadata(&src) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.to_string()),
    };
    // Only a plain folder of ours right inside profiles/, and never the root's or the running
    // profile's folder (compared by device and inode, so no other name for it passes).
    if !m.file_type().is_dir() || id == FIRST {
        return Err("its folder is not a plain folder".into());
    }
    let inside = std::fs::canonicalize(root.join(DIR)).ok().zip(std::fs::canonicalize(&src).ok()).is_some_and(|(p, s)| s.parent() == Some(p.as_path()));
    if !inside {
        return Err("its folder is not inside profiles/".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let same = |p: &Path| std::fs::metadata(p).is_ok_and(|o| o.dev() == m.dev() && o.ino() == m.ino());
        if same(root) || running().is_some_and(|r| same(&r.dir)) {
            return Err("its folder is the open profile's".into());
        }
    }
    private_dir(&root.join(DIR))?;
    private_dir(&trash)?;
    if std::fs::symlink_metadata(&dst).is_ok() {
        return Err("an older copy is in the trash folder".into());
    }
    std::fs::rename(&src, &dst).map_err(|e| format!("its folder could not be moved: {e}"))
}

/// Step 2 of a delete: WebKit removed the store. The entry leaves the list (the folder stays in the
/// trash folder).
#[cfg(test)]
fn removed(root: &Path, id: &str) -> Result<(), String> {
    let _ops = ops();
    removed_locked(root, id)
}

fn removed_locked(root: &Path, id: &str) -> Result<(), String> {
    let mut list = read_for_write(root)?;
    rmw_pause();
    list.profiles.retain(|e| e.id != id);
    write(root, &list)
}

/// Profiles left `deleting` by a delete that did not finish (WebKit refused, or Iron quit): (id, store id).
pub fn unfinished(root: &Path) -> Vec<(String, [u8; 16])> {
    read(root).ok().flatten().map(|l| l.profiles.iter().filter(|e| e.state == DELETING).filter_map(|e| Some((e.id.clone(), uuid_of(&e.id)?))).collect()).unwrap_or_default()
}

/// Finish the deletes left over (at launch, off the main thread): move the folder if it is still
/// there, ask WebKit again, then drop the entry. A refusal keeps the state for the next launch.
#[cfg(target_os = "macos")]
pub fn retry_deletes(app: &tauri::AppHandle) {
    let Some(root) = running().map(|r| r.root.clone()) else { return };
    let _ops = ops();
    for (id, uuid) in unfinished(&root) {
        let r = to_trash(&root, &id).and_then(|()| crate::mac::stores::remove_profile_store(app, uuid)).and_then(|()| removed_locked(&root, &id));
        if let Err(e) = r {
            crate::crumbs::note("profiles", &format!("a delete is still not finished: {e}"));
        }
    }
}

/// Delete profile `id` (Ali confirmed): both steps. Err leaves it `deleting` for the next launch.
#[cfg(target_os = "macos")]
pub fn delete(app: &tauri::AppHandle, id: &str) -> Result<(), String> {
    let root = running().map(|r| r.root.clone()).ok_or("no profile runs")?;
    let _ops = ops();
    let uuid = mark_deleting_locked(&root, id)?;
    crate::mac::stores::remove_profile_store(app, uuid)?;
    // Its saved addresses (autofill.rs). A failure leaves the item; the profile still goes.
    if crate::autofill::remove_profile(id).is_err() {
        eprintln!("profiles: its saved addresses stay in the Keychain");
    }
    removed_locked(&root, id)
}

/// A switch asked for the relaunch (`on_exit`).
static SWITCHING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Hidden and selftest runs never relaunch (the relaunch would repeat their command line).
pub static NO_RELAUNCH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn switching() -> bool {
    SWITCHING.load(std::sync::atomic::Ordering::SeqCst)
}

/// Switch to profile `id`: write the wish, then quit and relaunch. The quit runs the normal Exit path
/// (password helper, agent and Claude stopped, history drained, the session saved), then `on_exit`
/// starts the next Iron with `--after-pid`, which waits for this process to exit, takes the root lock and opens
/// `id` (or the old profile, with a note, if `id` does not open).
pub fn switch(app: &tauri::AppHandle, id: &str) -> Result<(), String> {
    if NO_RELAUNCH.load(std::sync::atomic::Ordering::SeqCst) {
        return Err("This run can't relaunch.".into());
    }
    let root = running().map(|r| r.root.clone()).ok_or("no profile runs")?;
    ask_switch(&root, id)?;
    SWITCHING.store(true, std::sync::atomic::Ordering::SeqCst);
    crate::crumbs::note("profiles", "switch: relaunching");
    app.exit(0); // the Exit path saves everything, then `on_exit` starts the next Iron
    Ok(())
}

/// After the session restore: show why a wanted profile did not open, and finish old deletes.
pub fn after_start(app: &tauri::AppHandle) {
    use tauri::Emitter;
    let late = LATE_NOTE.lock().unwrap_or_else(|e| e.into_inner()).take();
    for n in running().and_then(|r| r.note.clone()).into_iter().chain(late) {
        let _ = app.emit_to(crate::ipc_guard::CHROME, "note", n);
    }
    #[cfg(target_os = "macos")]
    if running().is_some_and(|r| !unfinished(&r.root).is_empty()) {
        retry_deletes(app);
        crate::menu::sync_profiles(app);
    }
}

/// File > Profile clicks (menu.rs `direct`, on a thread of their own: alerts wait for Ali).
/// Ids from the menu are re-checked against the list; a name is checked before it is used.
#[cfg(target_os = "macos")]
pub fn on_menu(app: &tauri::AppHandle, item: &str) {
    use crate::mac::cookies::{alert, ask_text};
    let Some(root) = running().map(|r| r.root.clone()) else { return };
    let name_of = |id: &str| read(&root).ok().flatten().and_then(|l| l.get(id).map(|e| e.name.clone())).unwrap_or_default();
    let r = if let Some(id) = item.strip_prefix(crate::menu::PROFILE_USE) {
        if running().is_some_and(|r| r.id == id) {
            Ok(()) // the open one: nothing to do (the check mark is put back below)
        } else {
            switch(app, id)
        }
    } else if item == crate::menu::PROFILE_NEW {
        match ask_text(app, "New profile", "A profile has its own tabs, history, bookmarks, cookies and sign-ins. Iron opens it now.", "Create") {
            Ok(Some(raw)) => create(&root, &raw).and_then(|e| switch(app, &e.id)),
            _ => Ok(()),
        }
    } else if let Some(id) = item.strip_prefix(crate::menu::PROFILE_DELETE) {
        let name = name_of(id);
        let text = "Its tabs, history, bookmarks, cookies and sign-ins go. Its folder stays in profiles/.trash in Iron's data folder.";
        match alert(app, &format!("Delete the profile {name}?"), text, &["Delete"]) {
            Ok(Some(0)) => delete(app, id),
            _ => Ok(()),
        }
    } else {
        Ok(())
    };
    if let Err(e) = r {
        crate::crumbs::note("profiles", &format!("menu: {e}"));
        let _ = alert(app, "Profiles", &e, &[]);
    }
    crate::menu::sync_profiles(app);
}

/// Every `defaultDataStore` use in `src` outside `profile_store` (mac/stores.rs), as "file:line".
/// The plan's grep check, run by cargo test and by the selftest.
#[cfg(any(test, feature = "selftest"))]
pub fn default_store_uses(src: &Path) -> Vec<String> {
    // The call (`defaultDataStore(mtm)`) and the selector form (`msg_send![cls, defaultDataStore]`).
    let tokens = [concat!("default", "DataStore("), concat!("default", "DataStore]")];
    let mut out = vec![];
    let mut stack = vec![src.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                stack.push(p);
                continue;
            }
            if p.extension().is_none_or(|x| x != "rs") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&p) else { continue };
            let in_stores = p.ends_with("mac/stores.rs");
            let mut inside = false;
            for (n, line) in text.lines().enumerate() {
                if in_stores && (line.starts_with("pub fn profile_store") || line.starts_with("pub fn real_default_store")) {
                    inside = true;
                } else if inside && line.starts_with('}') {
                    inside = false;
                }
                let code = line.split("//").next().unwrap_or("");
                if tokens.iter().any(|t| code.contains(t)) && !inside {
                    out.push(format!("{}:{}", p.display(), n + 1));
                }
            }
        }
    }
    out
}

#[cfg(feature = "selftest")]
pub mod test {
    use std::sync::Mutex;
    /// Use this store instead of the running profile's (Some(None): the default store).
    pub static STORE: Mutex<Option<Option<[u8; 16]>>> = Mutex::new(None);
    /// `profile_store` gives no store (a forced store failure).
    pub static FAIL_STORE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    /// WebKit's removal is reported as failed.
    pub static FAIL_REMOVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    /// Every read-modify-write pauses this long between its read and its write (the overlap line).
    pub static RMW_PAUSE_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    /// Opening this profile fails (a forced switch failure).
    pub static FAIL_OPEN: Mutex<Option<String>> = Mutex::new(None);

    /// A negative control is on (`IRON_PROFILE_CONTROL=<name>`): `store` (every profile uses the
    /// default store), `db`, `apw` (that part uses the root folder, see `part_dir`), `name` (names are
    /// not checked), `rootlock` (no root lock), `nowait` (a relaunch does not wait for the old pid), `alias`
    /// (folder names are not compared), `nomutex` (no OPS lock), `opencheck` (a profile's folder is
    /// not checked before it is used).
    pub fn control(name: &str) -> bool {
        std::env::var("IRON_PROFILE_CONTROL").is_ok_and(|v| v == name)
    }

    pub fn uuid_of(id: &str) -> Option<[u8; 16]> {
        super::uuid_of(id)
    }

    pub fn list(root: &std::path::Path) -> Option<super::List> {
        super::read(root).ok().flatten()
    }

    /// Change the saved pick and switch wish of the list at `root` (as a start or a switch would).
    pub fn set_pick(root: &std::path::Path, pick: &str, switch_to: Option<&str>) -> Result<(), String> {
        let _ops = super::ops();
        let mut l = super::read_for_write(root)?;
        l.pick = Some(pick.into());
        l.switch_to = switch_to.map(String::from);
        super::write(root, &l)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("iron-profiles-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn names_are_checked() {
        assert_eq!(check_name("  Work  ").unwrap(), "Work");
        assert_eq!(check_name("École 2").unwrap(), "École 2");
        assert_eq!(check_name(&"a".repeat(40)).unwrap().len(), 40);
        for bad in ["", "   ", "a/b", "a\\b", "a:b", ".", "..", "....", "a\u{202e}b", "a\u{200f}", "x\u{2066}y", "a\u{7}", "a\nb", "a\u{200b}b", "a\u{feff}", &"a".repeat(41)] {
            assert!(check_name(bad).is_err(), "{bad:?}");
        }
        for bad in ["a\u{ad}b", "a\u{34f}", "a\u{180e}", "a\u{fe0f}", "a\u{e0041}", "\u{115f}", "\u{1160}", "\u{3164}", "\u{ffa0}", "\u{3000}\u{200b}"] {
            assert!(check_name(bad).is_err(), "{bad:?}");
        }
        assert_eq!(check_name("\u{3164}\u{3164}"), Err("Type a name."));
    }

    #[test]
    fn after_pid_is_strict() {
        let a = |v: &[&str]| after_pid(v.iter().map(|s| s.to_string()));
        assert_eq!(a(&["--after-pid", "4321"]), Some(4321));
        assert_eq!(a(&["--data-dir", "/x", "--after-pid", "77"]), Some(77));
        let me = std::process::id().to_string();
        for bad in [&["--after-pid"][..], &["--after-pid", ""], &["--after-pid", "+5"], &["--after-pid", "-5"], &["--after-pid", "1"], &["--after-pid", "0"], &["--after-pid", "12a"], &["--after-pid", "99999999999"], &["--after-pid", "5", "--after-pid", "6"], &["--after-pid", &me], &["4321"]] {
            assert_eq!(a(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn ids_are_checked() {
        let id = new_id();
        assert!(valid_id(&id), "{id}");
        assert_ne!(id, new_id());
        assert_eq!(uuid_of(&id).map(|u| u[6] >> 4), Some(4));
        for bad in ["", "default", "../../etc", &"0".repeat(32), &"A".repeat(32), &"a".repeat(31), &"a".repeat(33), "0123456789abcdef0123456789abcdeg"] {
            assert!(!valid_id(bad), "{bad:?}");
        }
    }

    #[test]
    fn check_fails_the_whole_file() {
        let e = |id: &str, name: &str, state: &str| Entry { id: id.into(), name: name.into(), last_used: 0, state: state.into() };
        let c = "c".repeat(32);
        let ok = List { pick: Some(c.clone()), switch_to: None, profiles: vec![e(&c, "Fine", READY)] }.check().unwrap();
        assert_eq!(ok.profiles.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), vec![FIRST, c.as_str()], "the first profile is added");
        let same8 = format!("{}{}", &c[..8], "d".repeat(24));
        let bad = [
            List { pick: None, switch_to: None, profiles: vec![e("../x", "Bad", READY)] },
            List { pick: None, switch_to: None, profiles: vec![e(&c, "a/b", READY)] },
            List { pick: None, switch_to: None, profiles: vec![e(&c, "Ok", "odd")] },
            List { pick: None, switch_to: None, profiles: vec![e(&c, "One", READY), e(&c, "Two", READY)] },
            List { pick: None, switch_to: None, profiles: vec![e(&c, "One", READY), e(&same8, "Two", DELETING)] },
            List { pick: None, switch_to: None, profiles: vec![e(FIRST, "Default", DELETING)] },
            List { pick: Some("f".repeat(32)), switch_to: None, profiles: vec![e(&c, "One", READY)] },
            List { pick: None, switch_to: Some("f".repeat(32)), profiles: vec![] },
        ];
        for l in bad {
            assert!(l.clone().check().is_err(), "{l:?}");
        }
    }

    #[test]
    fn trash_takes_only_a_plain_folder_inside_profiles() {
        let root = tmp("trash");
        let id = "a".repeat(32);
        std::fs::create_dir_all(root.join(DIR)).unwrap();
        // A link named like the profile's folder, pointing at the root: refused, nothing moved.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&root, dir_of(&root, &id)).unwrap();
            assert!(to_trash(&root, &id).is_err());
            assert!(root.join(FILE).exists() || root.exists());
            std::fs::remove_file(dir_of(&root, &id)).unwrap();
        }
        assert!(to_trash(&root, FIRST).is_err() || !root.join(DIR).join(TRASH).join(FIRST).exists());
        std::fs::create_dir(dir_of(&root, &id)).unwrap();
        to_trash(&root, &id).unwrap();
        assert!(root.join(DIR).join(TRASH).join(&id).is_dir());
        assert!(to_trash(&root, &id).is_ok(), "nothing left to move");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn create_switch_delete_files() {
        let root = tmp("files");
        assert!(read(&root).unwrap().is_none(), "no file with one profile");
        let e = create(&root, "Work").unwrap();
        assert!(valid_id(&e.id));
        let dir = dir_of(&root, &e.id);
        assert_eq!(dir.file_name().unwrap().len(), SHORT);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
            assert_eq!(std::fs::metadata(root.join(FILE)).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert!(create(&root, "work").is_err(), "names are unique, any case");
        assert!(create(&root, "a/b").is_err());
        let l = read(&root).unwrap().unwrap();
        assert_eq!(l.profiles.len(), 2);
        // A pick of the new profile opens its folder.
        let list = List { pick: Some(e.id.clone()), ..l.clone() };
        assert_eq!(open(&root, &list, &e.id).unwrap(), dir);
        // A folder that became a link is refused.
        #[cfg(unix)]
        {
            let other = tmp("files-link");
            std::fs::remove_dir(&dir).unwrap();
            std::os::unix::fs::symlink(&other, &dir).unwrap();
            assert!(open(&root, &list, &e.id).is_err());
            std::fs::remove_file(&dir).unwrap();
            std::fs::create_dir(&dir).unwrap();
            let _ = std::fs::remove_dir_all(&other);
        }
        let uuid = mark_deleting(&root, &e.id).unwrap();
        assert_eq!(Some(uuid), uuid_of(&e.id));
        assert!(!dir.exists() && root.join(DIR).join(TRASH).join(&e.id).is_dir());
        assert_eq!(unfinished(&root).len(), 1);
        let l = read(&root).unwrap().unwrap();
        assert!(open(&root, &l, &e.id).is_err(), "a deleting profile does not open");
        removed(&root, &e.id).unwrap();
        assert!(unfinished(&root).is_empty());
        assert!(mark_deleting(&root, FIRST).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn no_default_store_outside_profile_store() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        assert_eq!(default_store_uses(&src), Vec::<String>::new());
        // The check itself finds a use (a positive control).
        let d = tmp("grep");
        std::fs::write(d.join("x.rs"), concat!("fn f() {\n    let s = WKWebsiteDataStore::default", "DataStore(mtm); // here\n}\n")).unwrap();
        assert_eq!(default_store_uses(&d).len(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }
}
