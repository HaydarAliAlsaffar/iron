// Sync's app side (sync.rs has the engine): one worker thread, its triggers, File > Sync, the alerts,
// and the two commands of the "Sync needs a check" view. Off by default. While off there is no
// thread and no folder access; the only cost is one flag check when Iron becomes active.
// Triggers (no idle timer, no file watcher): at start, when Iron becomes active (at most every
// 10 s), 60 s after a bookmark change, and File > Sync > Sync Now.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tauri::{AppHandle, Emitter, Manager, Webview};

use crate::db::{DataDir, Db};
use crate::sync::{self, DirFolder, Env, Status};

static ON: AtomicBool = AtomicBool::new(false);
static TX: Mutex<Option<Sender<Msg>>> = Mutex::new(None);
static STATUS: Mutex<Option<Status>> = Mutex::new(None);
/// One engine run at a time (worker, check view, Compact, turn on).
static ENGINE: Mutex<()> = Mutex::new(());
static LAST_ACTIVE: Mutex<Option<Instant>> = Mutex::new(None);
static HELD: AtomicBool = AtomicBool::new(false);
/// Ali pressed Cancel on "Apply?": not asked again on its own, only after Sync Now.
static HELD_REFUSED: AtomicBool = AtomicBool::new(false);
/// Whether the check view was already shown for the current check (shown once per check).
static CHECK_SHOWN: AtomicBool = AtomicBool::new(false);
/// Delay after a bookmark change, in ms (the selftest shortens it).
pub static CHANGE_DELAY_MS: AtomicU64 = AtomicU64::new(60_000);
/// Live worker threads and finished runs (selftest).
pub static WORKERS: AtomicUsize = AtomicUsize::new(0);
pub static RUNS: AtomicU64 = AtomicU64::new(0);
/// A coordinated read older than this is a stall.
const STALL: Duration = Duration::from_secs(30);

enum Msg {
    Tick,
    Changed,
    /// Ali said Apply to the held join with this digest.
    Approve(String),
    Stop,
}

pub const MENU_ON: &str = "sync_on";
pub const MENU_OFF: &str = "sync_off";
pub const MENU_NOW: &str = "sync_now";
pub const MENU_CHECK: &str = "sync_check";
pub const MENU_COMPACT: &str = "sync_compact";

fn data_dir(app: &AppHandle) -> Option<PathBuf> {
    app.try_state::<DataDir>().map(|d| d.0.clone())
}

fn db_file(dir: &Path) -> PathBuf {
    crate::profiles::part_dir("db", dir).join("browser.db")
}

fn send(m: Msg) {
    if let Some(tx) = TX.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        let _ = tx.send(m);
    }
}

/// At launch, after the session restore: start the worker only if sync is on.
pub fn start(app: &AppHandle) {
    let on = app.try_state::<Db>().and_then(|db| db.run(|c| Ok(sync::is_on(c))).ok()).unwrap_or(false);
    ON.store(on, Ordering::SeqCst);
    if on {
        spawn_worker(app);
        send(Msg::Tick);
    }
    refresh_menu(app);
}

/// A bookmark changed: a run 60 s later (more changes in that time join the same run).
pub fn changed(_app: &AppHandle) {
    if ON.load(Ordering::Relaxed) {
        send(Msg::Changed);
    }
}

/// Iron became active.
pub fn active(app: &AppHandle) {
    if !ON.load(Ordering::Relaxed) {
        return;
    }
    note_stall(app);
    let mut last = LAST_ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
    if last.is_some_and(|t| t.elapsed() < Duration::from_secs(10)) {
        return;
    }
    *last = Some(Instant::now());
    send(Msg::Tick);
}

fn spawn_worker(app: &AppHandle) {
    let mut tx = TX.lock().unwrap_or_else(|e| e.into_inner());
    if tx.is_some() {
        return;
    }
    let (t, rx) = channel::<Msg>();
    *tx = Some(t);
    let app = app.clone();
    WORKERS.fetch_add(1, Ordering::SeqCst);
    let r = std::thread::Builder::new().name("iron-sync".into()).spawn(move || {
        let mut due: Option<Instant> = None;
        loop {
            let msg = match due {
                Some(d) => match rx.recv_timeout(d.saturating_duration_since(Instant::now())) {
                    Ok(m) => m,
                    Err(RecvTimeoutError::Timeout) => Msg::Tick,
                    Err(RecvTimeoutError::Disconnected) => break,
                },
                None => match rx.recv() {
                    Ok(m) => m,
                    Err(_) => break,
                },
            };
            match msg {
                Msg::Changed => {
                    due.get_or_insert_with(|| Instant::now() + Duration::from_millis(CHANGE_DELAY_MS.load(Ordering::Relaxed)));
                }
                Msg::Tick => {
                    due = None;
                    run(&app, None);
                }
                Msg::Approve(d) => {
                    due = None;
                    run(&app, Some(d));
                }
                Msg::Stop => break,
            }
        }
        WORKERS.fetch_sub(1, Ordering::SeqCst);
    });
    if r.is_err() {
        WORKERS.fetch_sub(1, Ordering::SeqCst);
        *tx = None;
    }
}

fn set_status(app: &AppHandle, s: Status) {
    *STATUS.lock().unwrap_or_else(|e| e.into_inner()) = Some(s);
    refresh_menu(app);
}

pub fn status() -> Option<Status> {
    STATUS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// One run of the engine, then the status, the check view or the held-join question.
fn run(app: &AppHandle, approve: Option<String>) {
    let Some(dir) = data_dir(app) else { return };
    let Some(db) = app.try_state::<Db>() else { return };
    let r = {
        let _one = ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(Some(m)) = db.run(sync::meta) else { return };
        let folder = DirFolder { path: m.folder.clone() };
        let env = Env { db: &db, dir: &dir, folder: &folder, identity: sync::identity(&db_file(&dir)) };
        sync::tick(&env, approve.as_deref())
    };
    RUNS.fetch_add(1, Ordering::SeqCst);
    let s = r.unwrap_or_else(|e| Status::Waiting(format!("Sync stopped: {e}")));
    HELD.store(matches!(s, Status::Held(..)), Ordering::SeqCst);
    if !matches!(s, Status::Held(..)) {
        HELD_REFUSED.store(false, Ordering::SeqCst);
    }
    if s != Status::NeedsCheck {
        CHECK_SHOWN.store(false, Ordering::SeqCst);
    }
    set_status(app, s.clone());
    match s {
        Status::NeedsCheck if !CHECK_SHOWN.swap(true, Ordering::SeqCst) => {
            let _ = app.emit_to(crate::ipc_guard::CHROME, "show-sync-check", ());
        }
        // Also after an Apply: a held join still here means the set changed, so ask again.
        Status::Held(n, of, d) if !HELD_REFUSED.load(Ordering::SeqCst) => {
            let text = format!("{n} of your {of} bookmarks would be removed, because they were deleted on another Mac. Iron saves a backup first. Apply?");
            #[cfg(target_os = "macos")]
            match crate::mac::cookies::alert(app, "Sync wants to remove bookmarks", &text, &["Apply"]) {
                Ok(Some(0)) => send(Msg::Approve(d)),
                Ok(_) => HELD_REFUSED.store(true, Ordering::SeqCst),
                Err(()) => {}
            }
            #[cfg(not(target_os = "macos"))]
            let _ = text;
        }
        _ => {}
    }
}

/// A coordinated read running longer than STALL: say so and remember the file (read last after a relaunch).
fn note_stall(app: &AppHandle) {
    let stalled = sync::READING.lock().unwrap_or_else(|e| e.into_inner()).as_ref().filter(|(_, t)| t.elapsed() > STALL).map(|(n, _)| n.clone());
    if let (Some(name), Some(db)) = (stalled, app.try_state::<Db>()) {
        let _ = db.run(|c| c.execute("UPDATE sync_meta SET stall = ?1 WHERE one = 1", [&name]));
        set_status(app, Status::Paused(format!("Sync is waiting for iCloud to download {name}. It is skipped after 30 s and tried again next time.")));
    }
}

fn clock(ms: i64) -> String {
    #[cfg(unix)]
    {
        let t = (ms / 1000) as libc::time_t;
        // SAFETY: valid pointers; tm is plain data.
        let tm = unsafe {
            let mut tm: libc::tm = std::mem::zeroed();
            libc::localtime_r(&t, &mut tm);
            tm
        };
        format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
    }
    #[cfg(not(unix))]
    format!("{ms}")
}

/// The status line of File > Sync.
pub fn status_text(on: bool) -> String {
    if !on {
        return "Sync is off".into();
    }
    match status() {
        None => "Sync is starting".into(),
        Some(Status::Off) => "Sync is off".into(),
        Some(Status::Synced(ms)) => format!("Last synced {}", clock(ms)),
        Some(Status::NeedsCheck) => "Sync needs a check".into(),
        Some(Status::Held(n, ..)) => format!("Sync is waiting: {n} bookmarks would be removed"),
        Some(Status::Waiting(s) | Status::Paused(s)) => s,
    }
}

fn refresh_menu(app: &AppHandle) {
    let on = ON.load(Ordering::SeqCst);
    let (code, checking) = match app.try_state::<Db>() {
        Some(db) if on => (sync::state_code(&db).ok(), db.run(sync::meta).ok().flatten().is_some_and(|m| m.checking.is_some())),
        _ => (None, false),
    };
    #[cfg(target_os = "macos")]
    crate::menu::fill_sync(app, &status_text(on), code.as_deref(), on, checking);
    #[cfg(not(target_os = "macos"))]
    let _ = (code, checking);
}

/// File > Sync items. Only Ali's click reaches them (no command, no agent tool). Off the main thread.
pub fn on_menu(app: &AppHandle, id: &str) {
    match id {
        MENU_ON => turn_on(app),
        MENU_OFF => turn_off(app),
        MENU_NOW => {
            HELD_REFUSED.store(false, Ordering::SeqCst);
            note_stall(app);
            send(Msg::Tick);
        }
        MENU_CHECK => {
            let _ = app.emit_to(crate::ipc_guard::CHROME, "show-sync-check", ());
        }
        MENU_COMPACT => compact(app),
        _ => {}
    }
}

#[cfg(target_os = "macos")]
fn tell(app: &AppHandle, title: &str, text: &str) {
    let _ = crate::mac::cookies::alert(app, title, text, &[]);
}
#[cfg(not(target_os = "macos"))]
fn tell(_: &AppHandle, _: &str, _: &str) {}

/// Check the folder Ali picked: a real folder, not a link, not inside Iron's data and not holding it.
pub fn check_folder(picked: &Path, data: &[&Path]) -> Result<PathBuf, String> {
    let meta = std::fs::symlink_metadata(picked).map_err(|_| "That folder can't be opened.".to_string())?;
    if !meta.is_dir() {
        return Err("Pick a folder, not a link or a file.".into());
    }
    let real = std::fs::canonicalize(picked).map_err(|_| "That folder can't be opened.".to_string())?;
    for d in data {
        let d = std::fs::canonicalize(d).unwrap_or_else(|_| d.to_path_buf());
        if real.starts_with(&d) || d.starts_with(&real) {
            return Err("Pick a folder outside Iron's own data folder.".into());
        }
    }
    Ok(real)
}

fn turn_on(app: &AppHandle) {
    let (Some(dir), Some(db)) = (data_dir(app), app.try_state::<Db>()) else { return };
    if ON.load(Ordering::SeqCst) {
        return;
    }
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let cloud = home.join("Library/Mobile Documents/com~apple~CloudDocs");
    let at = [cloud.join("Iron Sync"), cloud.clone(), home.clone()].into_iter().find(|p| p.is_dir()).unwrap_or(home);
    #[cfg(target_os = "macos")]
    let picked = crate::mac::cookies::choose_folder(app, &at, "Choose the folder Iron syncs bookmarks through, for example iCloud Drive > Iron Sync (make it with New Folder). Pick the same folder on every Mac.");
    #[cfg(not(target_os = "macos"))]
    let picked: Option<PathBuf> = {
        let _ = at;
        None
    };
    let Some(picked) = picked else { return };
    let root = app.path().app_data_dir().ok();
    let mut data: Vec<&Path> = vec![&dir];
    if let Some(r) = &root {
        data.push(r);
    }
    let folder = match check_folder(&picked, &data) {
        Ok(f) => f,
        Err(e) => return tell(app, "Sync was not turned on", &e),
    };
    // Never wait on a run: one still finishing after a Turn Off ends at its next file (or its read
    // times out), so Ali can try again in a moment.
    #[cfg(feature = "selftest")]
    let lock = if sync::control("offwait") { Ok(ENGINE.lock().unwrap_or_else(|e| e.into_inner())) } else { ENGINE.try_lock() };
    #[cfg(not(feature = "selftest"))]
    let lock = ENGINE.try_lock();
    let Ok(_one) = lock else {
        return tell(app, "Sync was not turned on", "Sync is still finishing its last run. Try again in a moment.");
    };
    let started = {
        let f = DirFolder { path: folder.clone() };
        let env = Env { db: &db, dir: &dir, folder: &f, identity: sync::identity(&db_file(&dir)) };
        sync::enable(&env, &folder, &sync::mac_name())
    };
    drop(_one);
    match started {
        Ok(sync::Started::Created { flagged }) => {
            let more = if flagged > 0 { format!(" {flagged} bookmarks have names Iron can't sync; File > Sync > Sync Needs a Check lists them.") } else { String::new() };
            tell(app, "Sync is on", &format!("Iron made a new sync group in this folder. On your other Macs, turn sync on and pick the same folder.{more}"));
        }
        Ok(sync::Started::Joined) => {} // the check view opens from the first run
        Err(e) => return tell(app, "Sync was not turned on", &e),
    }
    ON.store(true, Ordering::SeqCst);
    CHECK_SHOWN.store(false, Ordering::SeqCst);
    *STATUS.lock().unwrap_or_else(|e| e.into_inner()) = None;
    spawn_worker(app);
    send(Msg::Tick);
    refresh_menu(app);
}

fn turn_off(app: &AppHandle) {
    let Some(db) = app.try_state::<Db>() else { return };
    // No ENGINE lock: a stalled read holds it, and turning off must still work (the worker reads
    // the flag at its next run).
    if let Err(e) = sync::disable(&db) {
        return tell(app, "Sync is still on", &e);
    }
    ON.store(false, Ordering::SeqCst);
    send(Msg::Stop);
    *TX.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *STATUS.lock().unwrap_or_else(|e| e.into_inner()) = None;
    refresh_menu(app);
}

fn compact(app: &AppHandle) {
    let (Some(dir), Some(db)) = (data_dir(app), app.try_state::<Db>()) else { return };
    let Ok(Some(m)) = db.run(sync::meta) else { return };
    let f = DirFolder { path: m.folder.clone() };
    let env = Env { db: &db, dir: &dir, folder: &f, identity: sync::identity(&db_file(&dir)) };
    let checked = match ENGINE.try_lock() {
        Ok(_one) => sync::compact_check(&env, HELD.load(Ordering::SeqCst)),
        Err(_) => Err("Sync is busy (or stalled). Try again in a moment.".into()),
    };
    let code = match checked {
        Ok(c) => c,
        Err(why) => return tell(app, "Compact can't run yet", &why),
    };
    let text = format!(
        "This Mac's state code is {code}. On each of your other Macs open File > Sync and check it shows the same code. If one differs, choose Sync Now there and wait, then try again.\n\nCompact moves the files this Mac has read into Iron's own archive folder. Nothing is deleted."
    );
    #[cfg(target_os = "macos")]
    let yes = matches!(crate::mac::cookies::alert(app, "Compact the sync folder?", &text, &["Compact"]), Ok(Some(0)));
    #[cfg(not(target_os = "macos"))]
    let yes = {
        let _ = text;
        false
    };
    if !yes {
        return;
    }
    let r = match ENGINE.try_lock() {
        Ok(_one) => sync::compact(&env, HELD.load(Ordering::SeqCst)),
        Err(_) => Err("Sync is busy (or stalled). Try again in a moment.".into()),
    };
    match r {
        Ok(n) => tell(app, "Sync folder compacted", &format!("{n} files moved to Iron's archive folder.")),
        Err(e) => tell(app, "Compact stopped", &e),
    }
    send(Msg::Tick);
}

/// The check view's list (SyncCheckView.svelte).
#[tauri::command]
pub async fn sync_check(webview: Webview) -> Result<sync::Check, String> {
    crate::ipc_guard::guard(&webview)?;
    let app = webview.app_handle();
    let (dir, db) = (data_dir(app).ok_or("no data folder")?, app.try_state::<Db>().ok_or("no database")?);
    let m = db.run(sync::meta)?.filter(|m| m.enabled).ok_or("Sync is off.")?;
    if m.checking.is_none() {
        return Ok(sync::Check { reason: String::new(), items: vec![], skipped: vec![], digest: String::new() });
    }
    let _one = ENGINE.try_lock().map_err(|_| "Sync is busy. Try again in a moment.".to_string())?;
    let f = DirFolder { path: m.folder.clone() };
    sync::check_list(&Env { db: &db, dir: &dir, folder: &f, identity: sync::identity(&db_file(&dir)) })
}

/// Ali's picks: address to Keep (true) or Drop (false), one for every item, and the list's digest.
#[tauri::command]
pub async fn sync_check_apply(webview: Webview, picks: BTreeMap<String, bool>, digest: String) -> Result<(), String> {
    crate::ipc_guard::guard(&webview)?;
    if digest.is_empty() {
        return Err("Nothing needs a check.".into());
    }
    if picks.len() > 2 * crate::bookmarks::MAX_BOOKMARKS as usize || picks.keys().any(|u| u.len() > crate::nav::MAX_INPUT) || digest.len() != 64 {
        return Err("too many picks".into());
    }
    let app = webview.app_handle();
    let (dir, db) = (data_dir(app).ok_or("no data folder")?, app.try_state::<Db>().ok_or("no database")?);
    let m = db.run(sync::meta)?.filter(|m| m.enabled).ok_or("Sync is off.")?;
    {
        let _one = ENGINE.try_lock().map_err(|_| "Sync is busy. Try again in a moment.".to_string())?;
        let f = DirFolder { path: m.folder.clone() };
        sync::check_apply(&Env { db: &db, dir: &dir, folder: &f, identity: sync::identity(&db_file(&dir)) }, &picks, &digest)?;
    }
    CHECK_SHOWN.store(false, Ordering::SeqCst);
    send(Msg::Tick);
    refresh_menu(app);
    Ok(())
}

/// Selftest: wait until `n` runs have finished (or `secs` pass).
#[cfg(feature = "selftest")]
pub fn wait_runs(n: u64, secs: u64) -> bool {
    let end = Instant::now() + Duration::from_secs(secs);
    while RUNS.load(Ordering::SeqCst) < n {
        if Instant::now() > end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

/// Selftest: is sync on (the flag the triggers check).
#[cfg(feature = "selftest")]
pub fn is_on() -> bool {
    ON.load(Ordering::SeqCst)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_checks() {
        let t = std::env::temp_dir().join(format!("iron-syncapp-{}", std::process::id()));
        let data = t.join("data");
        std::fs::create_dir_all(data.join("inner")).unwrap();
        std::fs::create_dir_all(t.join("shared")).unwrap();
        std::os::unix::fs::symlink(t.join("shared"), t.join("link")).unwrap();
        assert!(check_folder(&t.join("shared"), &[&data]).is_ok());
        assert!(check_folder(&t.join("link"), &[&data]).is_err(), "a link");
        assert!(check_folder(&data.join("inner"), &[&data]).is_err(), "inside the data folder");
        assert!(check_folder(&t, &[&data]).is_err(), "holds the data folder");
        assert!(check_folder(&t.join("missing"), &[&data]).is_err());
        let _ = std::fs::remove_dir_all(&t);
        assert_eq!(status_text(false), "Sync is off");
    }
}
