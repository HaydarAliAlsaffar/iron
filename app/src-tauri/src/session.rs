// Session restore. The tab list is saved to session.json 2 s after a change, with a temp
// file, fsync and rename, so a crash mid-write never leaves a half file. The old file is
// kept as session.prev.json. A file named running.flag exists while the app runs and is
// removed on a clean quit. If it is there at start, the last run crashed.
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, Url};

use crate::ipc_guard;

/// A session file bigger than this is treated as corrupt.
pub const MAX_FILE: u64 = 1024 * 1024;
const MAX_TABS: usize = 100;
const MAX_CLOSED: usize = 25;
const MAX_URL: usize = crate::nav::MAX_INPUT;
/// What a home tab is saved as. Never loaded: the restore makes a home tab of it.
pub const HOME: &str = "iron:home";
const WRITE_DELAY: Duration = Duration::from_secs(2);

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Session {
    /// Tab addresses in order.
    pub tabs: Vec<String>,
    /// Index into `tabs` of the tab that was active.
    #[serde(default)]
    pub active: usize,
    /// Closed tabs for "reopen closed tab", newest last.
    #[serde(default)]
    pub closed: Vec<String>,
    /// How many of the first `tabs` are pinned (pinned tabs are always first).
    #[serde(default)]
    pub pinned: usize,
}

/// Read a session file's bytes: at most MAX_FILE, else None.
pub(crate) fn read_capped(path: &Path) -> Option<Vec<u8>> {
    let mut bytes = vec![];
    std::fs::File::open(path).ok()?.take(MAX_FILE + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= MAX_FILE).then_some(bytes)
}

/// Parse and clean a session. Anything not allowed by `ok` (not a web address, an app
/// host, too long) is dropped, and counts are capped. None means the file is corrupt.
pub fn parse(bytes: &[u8], ok: &dyn Fn(&str) -> bool) -> Option<Session> {
    if bytes.len() as u64 > MAX_FILE {
        return None;
    }
    let raw: Session = serde_json::from_slice(bytes).ok()?;
    let keep = |u: &String| u.len() <= MAX_URL && ok(u);
    let mut tabs = vec![];
    let mut active = None;
    for (i, u) in raw.tabs.iter().enumerate() {
        if (u == HOME || keep(u)) && tabs.len() < MAX_TABS {
            if i == raw.active {
                active = Some(tabs.len());
            }
            tabs.push(u.clone());
        }
    }
    let closed: Vec<String> = raw.closed.iter().filter(|u| keep(u)).cloned().collect();
    let closed = closed[closed.len().saturating_sub(MAX_CLOSED)..].to_vec();
    let active = active.unwrap_or_else(|| raw.active.min(tabs.len().saturating_sub(1)));
    // Dropped tabs shift the rest: count the pinned ones that were kept.
    let pinned = raw.tabs.iter().take(raw.pinned).filter(|u| *u == HOME || keep(u)).count().min(tabs.len());
    Some(Session { tabs, active, closed, pinned })
}

/// session.json, else session.prev.json, else None (the caller opens one new tab).
pub fn load(dir: &Path, ok: &dyn Fn(&str) -> bool) -> Option<Session> {
    ["session.json", "session.prev.json"].iter().find_map(|name| read_capped(&dir.join(name)).and_then(|b| parse(&b, ok)))
}

/// Temp file, fsync, rename. The current file becomes session.prev.json first, but only
/// if it is still a good file, so a corrupt one never replaces a good backup.
pub fn write_atomic(dir: &Path, session: &Session) -> std::io::Result<()> {
    write_file(dir, "session.json", session, true)
}

const RECOVERY: &str = "session.recovery.json";

/// The tabs of a crashed run, kept until the user picks Restore tabs or No thanks. They live
/// in their own file so the current session can keep saving to session.json.
pub fn write_recovery(dir: &Path, session: &Session) -> std::io::Result<()> {
    write_file(dir, RECOVERY, session, false)
}

fn write_file(dir: &Path, name: &str, session: &Session, keep_prev: bool) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(session)?;
    if bytes.len() as u64 > MAX_FILE {
        return Err(std::io::Error::other("session too big to save"));
    }
    let tmp = dir.join(format!("{name}.tmp"));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&tmp)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    drop(file);
    let current = dir.join(name);
    if keep_prev && read_capped(&current).is_some_and(|b| parse(&b, &|_| true).is_some()) {
        std::fs::rename(&current, dir.join("session.prev.json"))?;
    }
    std::fs::rename(&tmp, &current)?;
    #[cfg(unix)]
    std::fs::File::open(dir)?.sync_all()?; // make the renames themselves durable
    Ok(())
}

fn load_recovery(dir: &Path, ok: &dyn Fn(&str) -> bool) -> Option<Session> {
    read_capped(&dir.join(RECOVERY)).and_then(|b| parse(&b, ok)).filter(|s| !s.tabs.is_empty())
}

/// `a`, then the entries of `b` that `a` does not already have as many times. Two tabs at one
/// address stay two tabs; the same tab seen in both sessions counts once.
fn union(a: &[String], b: &[String]) -> Vec<String> {
    let mut out = a.to_vec();
    for u in b {
        let in_b = b.iter().take_while(|x| !std::ptr::eq(*x, u)).filter(|x| *x == u).count() + 1;
        if out.iter().filter(|x| *x == u).count() < in_b {
            out.push(u.clone());
        }
    }
    out
}

/// Old tabs first, then the newer session's tabs. A tab seen in both sessions is matched by
/// address and counted once, but two tabs at one address stay two. Pinned tabs of either session
/// come first and stay pinned. The active tab and the closed stack come from the newer session.
pub fn merge(old: &Session, new: &Session) -> Session {
    let (op, np) = (old.pinned.min(old.tabs.len()), new.pinned.min(new.tabs.len()));
    let pins = union(&old.tabs[..op], &new.tabs[..np]);
    let mut rest = union(&old.tabs[op..], &new.tabs[np..]);
    // A tab pinned in one session and not in the other is pinned once, not listed again.
    for u in &pins {
        if let Some(at) = rest.iter().position(|x| x == u) {
            rest.remove(at);
        }
    }
    let pinned = pins.len();
    let tabs: Vec<String> = pins.into_iter().chain(rest).collect();
    let active = new.tabs.get(new.active).and_then(|u| tabs.iter().position(|t| t == u)).unwrap_or(0);
    Session { tabs, active, closed: new.closed.clone(), pinned }
}

#[derive(Default)]
struct State {
    /// A crashed run's tabs, waiting for the user to restore or dismiss them.
    offer: Option<Session>,
    /// The tab opened at start (id, address), so a restore can drop it if untouched.
    initial: Option<(u32, String)>,
    /// Writing session.json. Off until start-up is done, and off for good (until the
    /// user resolves the offer) if the recovery file could not be saved, so the
    /// crashed session is never overwritten without a copy.
    writes: bool,
}

pub struct Store {
    dir: PathBuf,
    state: Mutex<State>,
}

impl Store {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir, state: Mutex::default() }
    }

    #[cfg(feature = "selftest")]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn flag(&self) -> PathBuf {
        self.dir.join("running.flag")
    }
}

fn store(app: &AppHandle) -> tauri::State<'_, Store> {
    app.state::<Store>()
}

static PENDING: AtomicBool = AtomicBool::new(false);

/// Something about the tabs changed. Schedules one write 2 s from now (more changes in
/// that time ride along). Called from tabs.rs `push`.
pub fn changed(app: &AppHandle) {
    if app.try_state::<Store>().is_none() || PENDING.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(WRITE_DELAY);
        PENDING.store(false, Ordering::SeqCst);
        if let Err(e) = flush(&app) {
            eprintln!("session: write failed: {e}");
        }
    });
}

fn flush(app: &AppHandle) -> std::io::Result<()> {
    let store = store(app);
    let state = store.state(); // held during the write, so two writes never overlap
    if state.writes {
        write_atomic(&store.dir, &crate::tabs::session_snapshot(app))?;
    }
    Ok(())
}

/// Start of the app: decide between restore, offer and a fresh tab. `first` is the page a
/// fresh tab opens (None: the home screen). Runs on a worker thread (tab work waits for the main thread).
pub fn start(app: &AppHandle, first: Option<Url>) {
    let store = store(app);
    let origins = ipc_guard::app_origins(app);
    let ok = |s: &str| Url::parse(s).is_ok_and(|u| crate::tabs::web_target(&u, &origins));
    let crashed = store.flag().exists();
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    if let Err(e) = options.open(store.flag()) {
        eprintln!("session: running.flag: {e}");
    }
    let current = load(&store.dir, &ok).filter(|s| !s.tabs.is_empty());
    let recovery = load_recovery(&store.dir, &ok);
    // After a crash the current file is the crashed run's session, and it becomes the
    // offer (joined with an older unresolved offer, if any). After a clean quit the
    // current file is restored on its own, and an older unresolved offer is offered again.
    let (restore_now, offer) = if crashed {
        (None, match (current, recovery) {
            (Some(c), Some(r)) => Some(merge(&r, &c)),
            (c, r) => c.or(r),
        })
    } else {
        (current, recovery)
    };
    // The offer gets its own file before session.json is ever overwritten.
    let mut writes = true;
    if let Some(o) = &offer {
        if let Err(e) = write_recovery(&store.dir, o) {
            eprintln!("session: recovery file: {e}");
            writes = false;
        }
        store.state().offer = Some(o.clone());
        let _ = app.emit_to(ipc_guard::CHROME, "session-offer", o.tabs.len());
    }
    let restored = restore_now.is_some_and(|s| crate::tabs::restore(app, &s, None).is_ok());
    if !restored {
        let (opened, start) = match first {
            Some(url) => (crate::tabs::open(app, url.clone()), url.to_string()),
            None => (crate::tabs::open_home(app), HOME.to_string()),
        };
        match opened {
            Ok(id) if offer.is_some() => store.state().initial = Some((id, start)),
            Ok(_) => {}
            Err(e) => eprintln!("first tab failed: {e}"),
        }
    }
    store.state().writes = writes;
    changed(app);
}

/// How many tabs the "Restore tabs" bar offers. 0 means no bar.
pub fn offered(app: &AppHandle) -> usize {
    store(app).state().offer.as_ref().map_or(0, |s| s.tabs.len())
}

fn remove_recovery(store: &Store) {
    if let Err(e) = std::fs::remove_file(store.dir.join(RECOVERY)) {
        if e.kind() != std::io::ErrorKind::NotFound {
            eprintln!("session: recovery file: {e}");
        }
    }
}

/// The user chose "Restore tabs". All or nothing: on an error the offer stays.
pub fn restore_offer(app: &AppHandle) -> Result<(), String> {
    let store = store(app);
    let (session, initial) = {
        let mut state = store.state();
        (state.offer.take().ok_or("nothing to restore")?, state.initial.take())
    };
    if let Err(e) = crate::tabs::restore(app, &session, initial.clone()) {
        let mut state = store.state();
        (state.offer, state.initial) = (Some(session), initial);
        return Err(e);
    }
    remove_recovery(&store);
    store.state().writes = true;
    changed(app);
    Ok(())
}

/// The user chose to leave the old tabs behind.
pub fn dismiss_offer(app: &AppHandle) {
    let store = store(app);
    let mut state = store.state();
    state.offer = None;
    state.writes = true;
    drop(state);
    remove_recovery(&store);
    changed(app);
}

/// Clean quit: save the final tabs now and remove the running flag. If the save fails
/// the flag stays, so the next start sees a crash and offers recovery.
pub fn on_exit(app: &AppHandle) {
    let Some(store) = app.try_state::<Store>() else { return };
    match flush(app) {
        Ok(()) => {
            let _ = std::fs::remove_file(store.flag());
        }
        Err(e) => eprintln!("session: final save failed, keeping running.flag: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    static NEXT: AtomicU64 = AtomicU64::new(0);

    struct Dir(PathBuf);
    impl Dir {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!("iron-session-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
            std::fs::create_dir(&p).unwrap();
            Self(p)
        }
        fn file(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn web(s: &str) -> bool {
        s.starts_with("https://") || s.starts_with("http://")
    }

    fn session(urls: &[&str], active: usize) -> Session {
        Session { tabs: urls.iter().map(|s| s.to_string()).collect(), active, closed: vec!["https://closed.test/".into()], pinned: 0 }
    }

    #[test]
    fn atomic_write_rotates_and_leaves_no_temp() {
        let d = Dir::new();
        let one = session(&["https://one.test/"], 0);
        let two = session(&["https://one.test/", "https://two.test/"], 1);
        write_atomic(&d.0, &one).unwrap();
        assert!(!d.file("session.json.tmp").exists());
        assert!(!d.file("session.prev.json").exists());
        write_atomic(&d.0, &two).unwrap();
        assert!(!d.file("session.json.tmp").exists());
        assert_eq!(load(&d.0, &web), Some(two.clone()));
        let prev = read_capped(&d.file("session.prev.json")).and_then(|b| parse(&b, &web));
        assert_eq!(prev, Some(one));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(d.file("session.json")).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn a_half_written_temp_file_changes_nothing() {
        let d = Dir::new();
        let good = session(&["https://good.test/"], 0);
        write_atomic(&d.0, &good).unwrap();
        std::fs::write(d.file("session.json.tmp"), b"{\"tabs\":[\"https://ha").unwrap(); // a crash mid-write
        assert_eq!(load(&d.0, &web), Some(good.clone()));
        write_atomic(&d.0, &good).unwrap(); // the next write replaces the stale temp
        assert_eq!(load(&d.0, &web), Some(good));
    }

    #[test]
    fn corrupt_or_huge_session_falls_back_to_prev_then_nothing() {
        let d = Dir::new();
        let good = session(&["https://good.test/"], 0);
        write_atomic(&d.0, &good).unwrap();
        write_atomic(&d.0, &good).unwrap(); // now both files are good
        std::fs::write(d.file("session.json"), b"not json {").unwrap();
        assert_eq!(load(&d.0, &web), Some(good.clone()), "corrupt main falls back to prev");
        // Writing over a corrupt main must not copy it onto the good backup.
        write_atomic(&d.0, &session(&["https://new.test/"], 0)).unwrap();
        assert_eq!(read_capped(&d.file("session.prev.json")).and_then(|b| parse(&b, &web)), Some(good));
        // Over 1 MB is corrupt, even if it is valid JSON.
        let big = format!("{{\"tabs\":[\"https://a.test/\"],\"pad\":\"{}\"}}", "x".repeat(MAX_FILE as usize));
        std::fs::write(d.file("session.json"), big).unwrap();
        std::fs::write(d.file("session.prev.json"), b"{").unwrap();
        assert_eq!(load(&d.0, &web), None);
        std::fs::remove_file(d.file("session.json")).unwrap();
        std::fs::remove_file(d.file("session.prev.json")).unwrap();
        assert_eq!(load(&d.0, &web), None, "no files at all");
    }

    #[test]
    fn parse_drops_bad_addresses_and_fixes_the_active_index() {
        let json = br#"{"tabs":["https://a.test/","file:///etc/passwd","javascript:alert(1)","https://b.test/","tauri://localhost/"],"active":3,"closed":["data:text/html,x","https://c.test/"]}"#;
        let s = parse(json, &|u| web(u)).unwrap();
        assert_eq!(s.tabs, ["https://a.test/", "https://b.test/"]);
        assert_eq!(s.active, 1, "points at b.test after the drops");
        assert_eq!(s.closed, ["https://c.test/"]);
        // A home tab is kept as home (in the closed list it would be dropped).
        let s = parse(br#"{"tabs":["iron:home","https://a.test/"],"active":0,"closed":["iron:home"]}"#, &web).unwrap();
        assert_eq!((s.tabs, s.active, s.closed.len()), (vec![HOME.to_string(), "https://a.test/".to_string()], 0, 0));
        // Active tab itself dropped: clamp into range.
        let s = parse(br#"{"tabs":["https://a.test/","file:///x"],"active":1}"#, &web).unwrap();
        assert_eq!((s.tabs.len(), s.active), (1, 0));
        // Wrong shapes are corrupt. Missing optional fields are fine.
        assert!(parse(br#"{"tabs":"x"}"#, &web).is_none());
        assert!(parse(br#"{"tabs":[],"active":-1}"#, &web).is_none());
        assert_eq!(parse(br#"{"tabs":[]}"#, &web), Some(Session::default()));
        assert!(parse(b"", &web).is_none());
    }

    #[test]
    fn pinned_count_follows_the_kept_tabs() {
        // 3 pinned, the second one is dropped: 2 are left; an old file has none; a count too big is cut.
        let s = parse(br#"{"tabs":["https://a.test/","file:///x","https://b.test/","https://c.test/"],"active":0,"pinned":3}"#, &web).unwrap();
        assert_eq!((s.tabs.len(), s.pinned), (3, 2));
        assert_eq!(parse(br#"{"tabs":["https://a.test/"]}"#, &web).unwrap().pinned, 0);
        assert_eq!(parse(br#"{"tabs":["https://a.test/"],"pinned":9}"#, &web).unwrap().pinned, 1);
    }

    #[test]
    fn counts_and_lengths_are_capped() {
        let tabs: Vec<String> = (0..300).map(|n| format!("https://e.test/{n}")).collect();
        let closed: Vec<String> = (0..60).map(|n| format!("https://c.test/{n}")).collect();
        let json = serde_json::to_vec(&Session { tabs, active: 0, closed, pinned: 0 }).unwrap();
        let s = parse(&json, &web).unwrap();
        assert_eq!(s.tabs.len(), MAX_TABS);
        assert_eq!(s.closed.len(), MAX_CLOSED);
        assert_eq!(s.closed.last().unwrap(), "https://c.test/59", "newest are kept");
        let long = Session { tabs: vec![format!("https://e.test/{}", "a".repeat(5000))], active: 0, closed: vec![], pinned: 0 };
        assert!(parse(&serde_json::to_vec(&long).unwrap(), &web).unwrap().tabs.is_empty());
    }

    #[test]
    fn merge_keeps_old_tabs_first_and_the_new_active_tab() {
        let old = session(&["https://a.test/", "https://b.test/"], 0);
        let new = session(&["https://b.test/", "https://c.test/"], 1);
        let m = merge(&old, &new);
        assert_eq!(m.tabs, ["https://a.test/", "https://b.test/", "https://c.test/"]);
        assert_eq!(m.active, 2);
        assert_eq!(m.closed, new.closed);
    }

    #[test]
    fn merge_keeps_pins_and_two_tabs_at_one_address() {
        let s = Session { pinned: 2, ..session(&["https://p1.test/", "https://p2.test/", "https://x.test/", "https://x.test/"], 3) };
        let m = merge(&s, &s.clone());
        assert_eq!(m.tabs, s.tabs, "all four tabs, both x tabs");
        assert_eq!(m.pinned, 2);
        // The newer run also pinned the x address: one x moves to the front, the other stays.
        let newer = Session { pinned: 3, ..session(&["https://p1.test/", "https://p2.test/", "https://x.test/", "https://x.test/"], 3) };
        let m = merge(&s, &newer);
        assert_eq!((m.pinned, m.tabs.len()), (3, 4));
        assert_eq!(m.tabs[2], "https://x.test/");
    }

    #[test]
    fn recovery_file_is_separate_and_survives_session_writes() {
        let d = Dir::new();
        let crashed = session(&["https://crashed.test/"], 0);
        write_recovery(&d.0, &crashed).unwrap();
        write_atomic(&d.0, &session(&["https://new.test/"], 0)).unwrap();
        write_atomic(&d.0, &session(&["https://newer.test/"], 0)).unwrap();
        assert_eq!(load_recovery(&d.0, &web), Some(crashed));
        assert_eq!(load(&d.0, &web).unwrap().tabs, ["https://newer.test/"]);
        assert!(!d.file("session.recovery.json.tmp").exists());
    }

    #[test]
    fn a_failed_save_is_reported() {
        let d = Dir::new();
        let missing = d.0.join("nope");
        assert!(write_atomic(&missing, &session(&["https://a.test/"], 0)).is_err());
        let huge = Session { tabs: (0..400).map(|n| format!("https://e.test/{n}/{}", "a".repeat(3000))).collect(), active: 0, closed: vec![], pinned: 0 };
        assert!(write_atomic(&d.0, &huge).is_err(), "over 1 MB would be read back as corrupt");
    }
}
