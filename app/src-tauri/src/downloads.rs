// Downloads: a safe file name, a private staging folder, quarantine, then a no-clobber move
// into the downloads folder, and the rows in the downloads table.
//
// Every name and URL here comes from a hostile page or server. WebKit writes only into
// `staging` (0700, inside the app data folder). A file reaches the downloads folder only
// after it carries com.apple.quarantine, and it never replaces anything there.
use rusqlite::{params, Connection};
use serde::Serialize;
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager, Runtime, Url};

use crate::ipc_guard;

/// Longest cleaned name in bytes (before a " (2)" number is added).
const MAX_NAME: usize = 200;
/// Longest extension kept when a long name is cut.
const MAX_EXT: usize = 16;
/// " (2)" up to this number, then the download is refused.
const MAX_NUMBER: u32 = 999;
/// Running downloads plus files left in staging. Stops a page from filling the disk with files.
/// shortcut: no byte cap (one huge response can still fill the disk); mac/dlctl.rs now reads each
/// download's progress, so a cap could cancel there.
const MAX_FILES: usize = 100;
/// A real click or key press allows one download in the tab that was active at that moment,
/// if it starts within this time (the server may take a while to answer).
const GESTURE_WINDOW: Duration = Duration::from_secs(30);
/// Tabs with an unused click remembered at most (one click per tab).
const MAX_CREDITS: usize = 32;
/// Ghosts kept at most (see `Ledger`). Only ghosts of addresses that are not running are dropped.
const MAX_GHOSTS: u32 = 100;
/// Rows the downloads view shows.
const MAX_LIST: i64 = 500;

/// "Ask where to save each file" (View menu). On unless this marker file is in the data folder.
const ASK_OFF_MARKER: &str = "dl-ask-off";
/// The folder Ali picked last (a text file in the data folder); the next panel starts there.
const LAST_FOLDER_FILE: &str = "dl-last-folder";
static ASK: AtomicBool = AtomicBool::new(true);
static LAST_FOLDER: Mutex<Option<PathBuf>> = Mutex::new(None);
/// Selftest only: answers the panel instead of showing it. Gets the suggested name and a reply.
#[cfg(feature = "selftest")]
pub type PanelReply = Box<dyn FnOnce(Option<PathBuf>) + Send>;
#[cfg(feature = "selftest")]
pub type PanelHook = std::sync::Arc<dyn Fn(&str, &Path, PanelReply) + Send + Sync>;
#[cfg(feature = "selftest")]
pub static PANEL_HOOK: Mutex<Option<PanelHook>> = Mutex::new(None);

/// WebKit refuses to write a destination that already exists (checked by the selftest), so
/// the reserved staging file is removed again just before WebKit gets the path. Staging is
/// private to us, and the name stays held in `running` until the download ends.
const KEEP_PLACEHOLDER: bool = false;
/// The selftest flips this once to see what WebKit does with a pre-created file.
#[cfg(feature = "selftest")]
pub static KEEP_PLACEHOLDER_FOR_TESTS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// show_download calls that would have opened Finder (the selftest never opens it).
#[cfg(feature = "selftest")]
pub static REVEALED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// delete_download calls that would have moved a file to the Trash (the selftest never does).
#[cfg(feature = "selftest")]
pub static TRASHED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// open_download calls that would have opened the file (the selftest never opens it).
#[cfg(feature = "selftest")]
pub static OPENED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Finished downloads that WebKit had already quarantined (selftest info).
#[cfg(feature = "selftest")]
pub static WEBKIT_QUARANTINED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Downloads refused for having no unused click or key press, and for a URL that is already
/// downloading (selftest counters).
pub static REFUSED_NO_GESTURE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Downloads refused because the tab is in the agent group (selftest counter).
pub static REFUSED_AGENT_TAB: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
pub static REFUSED_SAME_URL: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

// From the macOS SDK headers (sys/fcntl.h, sys/errno.h); Linux uses the same EXDEV. No libc
// crate here. create_new already fails on any existing path, symlinks included; O_NOFOLLOW
// is a second lock on the last path part.
#[cfg(target_os = "macos")]
const O_NOFOLLOW: i32 = 0x0100;
#[cfg(target_os = "linux")]
const O_NOFOLLOW: i32 = 0o400000;
#[cfg(unix)]
const EXDEV: i32 = 18;

#[derive(Debug, Clone, PartialEq)]
pub struct Running {
    url: String,
    id: i64,
    /// Where WebKit writes, in staging.
    staged: PathBuf,
    /// The cleaned name it gets in the downloads folder.
    name: String,
    /// The tab that started it (0 for a recovered one).
    tab: u32,
}

struct Credit {
    event: u64,
    tab: u32,
    at: Instant,
}

#[derive(Debug, PartialEq)]
pub enum Refusal {
    SameUrl,
    Background,
    NoGesture,
}

/// Who may start a download, and which download a "finished" report belongs to. Plain data,
/// no app handle, so it has unit tests.
///
/// wry reports the end of a download by URL only, and also reports every refused download
/// as a failed download of its URL. So: one URL downloads once at a time, and every refusal
/// adds a "ghost" for its URL. A failure report first uses up a ghost of its URL. A ghost
/// never succeeds, so a success always belongs to the running download, and two failures
/// (ghost and real) leave the real one failed in either order.
#[derive(Default)]
pub struct Ledger {
    running: Vec<Running>,
    ghosts: std::collections::HashMap<String, u32>,
    credits: Vec<Credit>,
}

impl Ledger {
    /// A real click or key press in a page, while `tab` was the active tab. A tab holds at
    /// most one unused click: the newest replaces an older one.
    pub fn gesture(&mut self, event: u64, tab: u32, at: Instant) {
        if self.credits.iter().any(|c| c.event == event) {
            return;
        }
        self.credits.retain(|c| c.tab != tab && at.saturating_duration_since(c.at) < GESTURE_WINDOW);
        if self.credits.len() >= MAX_CREDITS {
            self.credits.remove(0);
        }
        self.credits.push(Credit { event, tab, at });
    }

    /// A page committed in `tab`: clicks from before it are not good for a download any more.
    /// Redirects and attachment responses do not commit, so a real download link still works.
    pub fn committed(&mut self, tab: u32) {
        self.credits.retain(|c| c.tab != tab);
    }

    /// May `tab` start a download of `url` now? Uses up one click or key press for that tab.
    /// `any_gesture` is the selftest's stand-in for a real click (never set in a normal build).
    pub fn admit(&mut self, url: &str, tab: u32, active: Option<u32>, now: Instant, any_gesture: bool) -> Result<(), Refusal> {
        if self.running.iter().any(|r| r.url == url) {
            return Err(Refusal::SameUrl);
        }
        if active != Some(tab) {
            return Err(Refusal::Background);
        }
        if any_gesture {
            return Ok(());
        }
        let at = self.credits.iter().position(|c| c.tab == tab && now.saturating_duration_since(c.at) < GESTURE_WINDOW);
        let at = at.ok_or(Refusal::NoGesture)?;
        self.credits.remove(at);
        Ok(())
    }

    /// A download of `url` was refused, for any reason: its failure report will come.
    pub fn refused(&mut self, url: &str) {
        *self.ghosts.entry(url.to_string()).or_default() += 1;
        while self.ghosts.values().sum::<u32>() > MAX_GHOSTS {
            let spare = self.ghosts.keys().find(|u| !self.running.iter().any(|r| &r.url == *u)).cloned();
            match spare {
                Some(u) => self.ghosts.remove(&u),
                None => break,
            };
        }
    }

    pub fn begin(&mut self, r: Running) {
        self.running.push(r);
    }

    /// A finished report for `url`. Returns the running download it ends, if any.
    // The Mac ends every running download by id (`finish_id`); this is for systems without it.
    #[cfg(any(test, not(target_os = "macos")))]
    pub fn finish(&mut self, url: &str, success: bool) -> Option<Running> {
        if !success && self.use_ghost(url) {
            return None;
        }
        let at = self.running.iter().position(|r| r.url == url)?;
        Some(self.running.remove(at))
    }

    /// A failure report that is not any tracked download's: it uses up a ghost of `url` if there is
    /// one, and never ends a running download (on the Mac every running download ends by its id).
    pub fn use_ghost(&mut self, url: &str) -> bool {
        let Some(n) = self.ghosts.get_mut(url) else { return false };
        *n -= 1;
        if *n == 0 {
            self.ghosts.remove(url);
        }
        true
    }

    /// The download of row `id` ended (it is known by its WebKit object, not by address).
    pub fn finish_id(&mut self, id: i64) -> Option<Running> {
        let at = self.running.iter().position(|r| r.id == id)?;
        Some(self.running.remove(at))
    }

    fn holds(&self, staged: &Path) -> bool {
        self.running.iter().any(|r| r.staged == staged)
    }

    #[cfg(feature = "selftest")]
    pub fn ghost_total(&self) -> u32 {
        self.ghosts.values().sum()
    }
}

/// App state: the downloads folder and the private staging folder (if either is missing,
/// downloads are off), and the running downloads.
pub struct Downloads {
    dirs: Option<(PathBuf, PathBuf)>,
    inner: Mutex<Ledger>,
    asks: Mutex<Asks>,
    /// Running downloads Ali cancelled from the downloads list (their row ends as `stopped`, not deleted).
    stopping: Mutex<Vec<i64>>,
    /// The latest progress of each running download (sent with every `downloads-changed`).
    progress: Mutex<Vec<Progress>>,
}

/// Bytes so far of one running download. `total` is -1 while the size is not known.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Progress {
    pub id: i64,
    pub done: i64,
    pub total: i64,
}

/// The `downloads-changed` payload: `rows` says the list itself changed (the view reloads it); a
/// progress-only update leaves it false.
#[derive(Serialize, Clone)]
struct Changed {
    rows: bool,
    progress: Vec<Progress>,
}

impl Asks {
    /// The panel of `id` is over: free the queue, but only if it is the panel that holds it.
    fn release(&mut self, id: i64) -> bool {
        let mine = self.showing_id == Some(id);
        if mine {
            self.showing = false;
            self.showing_id = None;
        }
        mine
    }
}

/// What Ali answered at the Save panel for one download.
enum Ask {
    Waiting,
    Cancelled,
    Chosen(PathBuf),
}

/// The Save panels: queued one at a time, and the answers by download row id. A download that
/// finishes before its answer waits for it (see `finished`).
#[derive(Default)]
struct Asks {
    queue: VecDeque<(i64, String)>,
    showing: bool,
    /// The download whose panel is open now (a stale answer for another id must not free the queue).
    showing_id: Option<i64>,
    answers: HashMap<i64, Ask>,
}

impl Downloads {
    pub fn new(dir: Option<PathBuf>, staging: Option<PathBuf>) -> Self {
        Self { dirs: dir.zip(staging), inner: Mutex::default(), asks: Mutex::default(), stopping: Mutex::default(), progress: Mutex::default() }
    }

    #[cfg(feature = "selftest")]
    pub fn dir(&self) -> Option<&Path> {
        self.dirs.as_ref().map(|d| d.0.as_path())
    }

    #[cfg(feature = "selftest")]
    pub fn staging(&self) -> Option<&Path> {
        self.dirs.as_ref().map(|d| d.1.as_path())
    }

    #[cfg(feature = "selftest")]
    pub fn ghost_total(&self) -> u32 {
        self.ledger().ghost_total()
    }

    fn ledger(&self) -> std::sync::MutexGuard<'_, Ledger> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn asks(&self) -> std::sync::MutexGuard<'_, Asks> {
        self.asks.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Panels waiting or showing, and answers not yet used (selftest).
    #[cfg(feature = "selftest")]
    pub fn asks_open(&self) -> usize {
        self.asks().answers.len()
    }
}

/// Does each download ask where to save? Never on other systems (the panel is a Mac one).
pub fn ask_on() -> bool {
    cfg!(target_os = "macos") && ASK.load(Ordering::SeqCst)
}

/// Read the saved choice and the last folder. Call once at start, after the data folder is known.
pub fn ask_start(dir: &Path) {
    ASK.store(!dir.join(ASK_OFF_MARKER).is_file(), Ordering::SeqCst);
    let last = std::fs::read_to_string(dir.join(LAST_FOLDER_FILE)).ok().map(|t| PathBuf::from(t.trim())).filter(|p| p.is_absolute());
    *LAST_FOLDER.lock().unwrap_or_else(|e| e.into_inner()) = last;
}

/// The menu click. The marker is written first, and the switch changes only if that worked.
pub fn ask_set<R: Runtime>(app: &AppHandle<R>, on: bool) -> Result<(), String> {
    let marker = app.state::<crate::db::DataDir>().0.join(ASK_OFF_MARKER);
    if on {
        if marker.exists() {
            std::fs::remove_file(&marker).map_err(|e| e.to_string())?;
        }
    } else {
        std::fs::write(&marker, b"off").map_err(|e| e.to_string())?;
    }
    ASK.store(on, Ordering::SeqCst);
    Ok(())
}

/// Selftest: flip the switch without saving it.
#[cfg(feature = "selftest")]
pub fn ask_set_for_tests(on: bool) {
    ASK.store(on, Ordering::SeqCst);
}

/// Selftest: forget the last folder, so the next panel starts in the downloads folder.
#[cfg(feature = "selftest")]
pub fn ask_forget_folder_for_tests() {
    *LAST_FOLDER.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Selftest negative controls (IRON_DLASK_CONTROL=nopanel|keep|parallel|always|nofallback|cancelfail|holdqueue|nogrant|urlgrant|nochange|redirectall): each switches one
/// guard off so its selftest line must fail. Never true in a normal build.
pub(crate) fn control(_name: &str) -> bool {
    #[cfg(feature = "selftest")]
    return std::env::var("IRON_DLASK_CONTROL").is_ok_and(|v| v == _name);
    #[cfg(not(feature = "selftest"))]
    false
}

/// Queue the Save panel for download `id`. The panel opens after the current event (GCD), never
/// inside WebKit's download callback.
#[cfg(target_os = "macos")]
fn ask_enqueue(app: &AppHandle, id: i64, name: &str) {
    {
        let state = app.state::<Downloads>();
        let mut a = state.asks();
        a.answers.insert(id, Ask::Waiting);
        a.queue.push_back((id, name.to_string()));
    }
    let app = app.clone();
    crate::mac::names::later(0, move || ask_pump(&app));
}

/// Show the next queued panel, if none is showing. Main thread.
#[cfg(target_os = "macos")]
fn ask_pump(app: &AppHandle) {
    let state = app.state::<Downloads>();
    let (id, name) = {
        let mut a = state.asks();
        if a.showing && !control("parallel") {
            return;
        }
        // A download that failed while it waited has no answer slot any more: skip it.
        let next = loop {
            match a.queue.pop_front() {
                Some((id, name)) if matches!(a.answers.get(&id), Some(Ask::Waiting)) => break Some((id, name)),
                Some(_) => {}
                None => break None,
            }
        };
        let Some(next) = next else { return };
        a.showing = true;
        a.showing_id = Some(next.0);
        next
    };
    // The last-folder check reads the disk: off the main thread, then back to show the panel.
    let last = LAST_FOLDER.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let (handle, fallback) = (app.clone(), state.dirs.as_ref().map(|d| d.0.clone()));
    std::thread::spawn(move || {
        let start = last.filter(|p| p.is_dir()).or(fallback).unwrap_or_else(std::env::temp_dir);
        let app = handle.clone();
        crate::mac::names::later(0, move || ask_show(&app, id, name, start));
    });
}

/// Open the panel for `id` (main thread), unless it was dismissed while the folder was checked.
#[cfg(target_os = "macos")]
fn ask_show(app: &AppHandle, id: i64, name: String, start: PathBuf) {
    {
        let state = app.state::<Downloads>();
        let a = state.asks();
        if (a.showing_id != Some(id) && !control("parallel")) || !matches!(a.answers.get(&id), Some(Ask::Waiting)) {
            // (A Cancel from the downloads list frees the queue through `ask_dismiss`.)
            return;
        }
    }
    let handle = app.clone();
    let reply = move |p: Option<PathBuf>| ask_answered(&handle, id, p);
    #[cfg(feature = "selftest")]
    {
        let hook = PANEL_HOOK.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(h) = hook {
            h(&name, &start, Box::new(reply));
            return;
        }
    }
    crate::mac::dlpanel::ask(app, id, &name, &start, reply);
}

/// The panel for `id` ended: a path, or None for Cancel. Any thread.
#[cfg(target_os = "macos")]
fn ask_answered(app: &AppHandle, id: i64, path: Option<PathBuf>) {
    if let Some(dir) = path.as_deref().and_then(Path::parent) {
        *LAST_FOLDER.lock().unwrap_or_else(|e| e.into_inner()) = Some(dir.to_path_buf());
        // Best effort: a lost write only means the next start opens in Downloads.
        let _ = std::fs::write(app.state::<crate::db::DataDir>().0.join(LAST_FOLDER_FILE), dir.to_string_lossy().as_bytes());
    }
    let state = app.state::<Downloads>();
    // Cancel is written to the row first: it is the only thing that lets a restart delete the file.
    if path.is_none() && state.asks().answers.contains_key(&id) {
        let _ = app.state::<crate::db::Db>().run(|c| c.execute("UPDATE downloads SET state = 'cancelled' WHERE id = ?1 AND state IN ('running', 'waiting')", [id]));
    }
    {
        let mut a = state.asks();
        if !a.release(id) && control("parallel") {
            a.showing = false;
            a.showing_id = None;
        }
        if let Some(slot) = a.answers.get_mut(&id) {
            *slot = path.map_or(Ask::Cancelled, Ask::Chosen);
        }
    }
    let app = app.clone();
    crate::mac::names::later(0, move || ask_pump(&app));
}

/// The download of `id` failed while its panel was queued or open: close that panel (by id) and show the
/// next. The queue stays held until the panel has really ended, so no other panel can open under the
/// cancel, and the cancel can never reach another download's panel.
#[cfg(target_os = "macos")]
fn ask_dismiss(app: &AppHandle, id: i64) {
    if control("holdqueue") || app.state::<Downloads>().asks().showing_id != Some(id) {
        return;
    }
    let app = app.clone();
    crate::mac::names::later(0, move || {
        #[cfg(feature = "selftest")]
        let hooked = PANEL_HOOK.lock().unwrap_or_else(|e| e.into_inner()).is_some();
        #[cfg(not(feature = "selftest"))]
        let hooked = false;
        // The sheet's own end (its answer for `id` is ignored: the slot is gone) frees the queue through
        // `ask_answered`. With no sheet to end (not shown yet, or a test hook) free it here.
        if hooked || !crate::mac::dlpanel::cancel_for(id) {
            app.state::<Downloads>().asks().release(id);
            ask_pump(&app);
        }
    });
}

/// The answer for download `id`, waiting for it if Ali has not answered yet. None if this download
/// never asked. If it failed before an answer, its slot is dropped and its panel closed. A Cancel
/// that came before the failure is kept: Cancel always wins.
fn ask_take(app: &AppHandle, id: i64, success: bool) -> Option<Ask> {
    let state = app.state::<Downloads>();
    loop {
        let waiting_failed = {
            let mut a = state.asks();
            match a.answers.get(&id) {
                None => return None,
                Some(Ask::Waiting) if success => false,
                Some(Ask::Waiting) => {
                    a.answers.remove(&id);
                    true
                }
                Some(Ask::Cancelled) if !success && control("cancelfail") => {
                    a.answers.remove(&id);
                    return None;
                }
                Some(_) => return a.answers.remove(&id),
            }
        };
        if waiting_failed {
            #[cfg(target_os = "macos")]
            ask_dismiss(app, id);
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The folder and clean name for a path from the Save panel. The panel is Ali's choice, not the
/// page's, but the same checks still run: a real folder, and a name that passes `clean_name`.
fn chosen_target(path: &Path) -> Option<(PathBuf, String)> {
    let dir = path.parent()?.canonicalize().ok().filter(|d| d.is_dir())?;
    Some((dir, clean_name(&path.file_name()?.to_string_lossy())))
}

/// Is a download running? A sleeping tab would cancel it, so no tab sleeps meanwhile.
pub fn busy<R: Runtime>(app: &AppHandle<R>) -> bool {
    !app.state::<Downloads>().ledger().running.is_empty()
}

fn tab_id(label: &str) -> Option<u32> {
    label.strip_prefix("tab-")?.parse().ok()
}

/// A real click or key press (from mac.rs's event monitor, on the main thread). It counts for
/// the tab that is active at this moment.
pub fn record_gesture(app: &AppHandle, event: u64, slot: u8) {
    // Only the front window's page earns a gesture (multi-window: a click in another window is not
    // credited to the front window's tab, and a background window never earns one).
    if slot != crate::wins::key() {
        return;
    }
    // Also: the page may hold typing now, so it does not sleep (tabs.rs `gestured`).
    crate::tabs::gestured(app);
    if let Some(tab) = crate::tabs::active_id(app) {
        app.state::<Downloads>().ledger().gesture(event, tab, Instant::now());
    }
}

/// A page committed in a tab (main frame).
pub fn committed(app: &AppHandle, label: &str) {
    if let Some(tab) = tab_id(label) {
        app.state::<Downloads>().ledger().committed(tab);
    }
}

/// The user's downloads folder from Tauri's path API, fully resolved. A symlinked
/// ~/Downloads is allowed (people move it to another disk); see docs/DECISIONS.md.
pub fn resolve_dir<R: Runtime>(app: &AppHandle<R>) -> Result<PathBuf, String> {
    let dir = app.path().download_dir().map_err(|e| e.to_string())?.canonicalize().map_err(|e| e.to_string())?;
    if dir.is_dir() {
        Ok(dir)
    } else {
        Err("downloads folder is not a folder".into())
    }
}

/// The private staging folder inside the app data folder (0700), fully resolved.
pub fn staging_dir(data: &Path) -> io::Result<PathBuf> {
    let dir = data.join("downloads-staging");
    crate::db::make_private_dir(&dir)?;
    dir.canonicalize()
}

/// At start, on the main thread: rows left "running" by a crash become "failed", staging is
/// emptied (only our own regular files are in it), and the click and key watch starts.
pub fn recover(app: &AppHandle) {
    #[cfg(target_os = "macos")]
    {
        let handle = app.clone();
        let press = app.clone();
        crate::mac::watch_gestures(move |event, slot| record_gesture(&handle, event, slot), crate::confirm::mouse, move || {
            // Off the event monitor: closing a popover sends messages to the UI thread. The opening it
            // saw goes along, so a late press cannot close a popover opened since.
            let (app, gen) = (press.clone(), crate::overlay::generation());
            std::thread::spawn(move || crate::overlay::page_pressed(&app, gen));
        });
        // Each chrome's view is recorded by wins.rs `build` once it exists (mac.rs set_chrome_view).
    }
    #[cfg(windows)]
    crate::winview::watch_input(app);
    let Some((dir, staging)) = &app.state::<Downloads>().dirs else { return };
    // No staging wipe any more: only a Cancel in a row deletes a file (see `recover_files`).
    if let Err(e) = app.state::<crate::db::Db>().run(|c| recover_files(c, dir, staging)) {
        eprintln!("downloads: recovery skipped, nothing deleted: {e}");
    }
}

// Invisible characters that can disguise a name: every format (Cf), line and paragraph
// separator (Zl, Zp) from Unicode 15, plus the joiner, fillers and variation selectors.
// U+202E, for one, makes "evil\u{202E}txt.exe" look like "evilexe.txt".
fn hidden_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{00AD}' | '\u{034F}' | '\u{0600}'..='\u{0605}' | '\u{061C}' | '\u{06DD}' | '\u{070F}' | '\u{0890}'..='\u{0891}' | '\u{08E2}'
                | '\u{115F}'..='\u{1160}' | '\u{17B4}'..='\u{17B5}' | '\u{180B}'..='\u{180F}' | '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{206F}' | '\u{3164}' | '\u{FE00}'..='\u{FE0F}' | '\u{FEFF}' | '\u{FFA0}'
                | '\u{FFF9}'..='\u{FFFB}' | '\u{110BD}' | '\u{110CD}' | '\u{13430}'..='\u{1343F}' | '\u{1BCA0}'..='\u{1BCA3}'
                | '\u{1D173}'..='\u{1D17A}' | '\u{E0000}'..='\u{E007F}' | '\u{E0100}'..='\u{E01EF}'
        )
}

fn trim_edges(s: &str) -> &str {
    s.trim_start_matches(|c: char| c == '.' || c.is_whitespace()).trim_end_matches(|c: char| c == '.' || c.is_whitespace())
}

// Cut to at most `n` bytes without splitting a character.
fn cut(s: &str, n: usize) -> &str {
    let mut end = n.min(s.len());
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// A name that is safe as one file in the downloads folder: no path separators, no leading
/// dots, no control or bidi characters, no Windows reserved name, no dots or spaces at the
/// ends, at most 200 bytes (the extension is kept when the name is cut). Empty: "download".
pub fn clean_name(raw: &str) -> String {
    let mapped: String = raw
        .chars()
        .filter(|&c| !hidden_char(c))
        .map(|c| if matches!(c, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*') { '_' } else { c })
        .collect();
    let mut name = trim_edges(&mapped).to_string();
    if name.len() > MAX_NAME {
        name = match name.rsplit_once('.') {
            Some((base, ext)) if !ext.is_empty() && ext.len() <= MAX_EXT && !base.is_empty() => {
                format!("{}.{ext}", trim_edges(cut(base, MAX_NAME - ext.len() - 1)))
            }
            _ => trim_edges(cut(&name, MAX_NAME)).to_string(),
        };
    }
    if name.is_empty() || name.starts_with('.') {
        return "download".into();
    }
    // CON, PRN, AUX, NUL, COM1-9, LPT1-9, with or without an extension, any case.
    let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && matches!(stem.as_bytes()[3], b'1'..=b'9'));
    if reserved {
        name.insert(0, '_');
    }
    name
}

/// A staging file name no other download ever had: "<time and counter in hex>-<name>". A stale row can
/// then never name the staging file of a later download, whatever happened to the row.
fn staging_name(name: &str) -> String {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst) & 0xff_ffff;
    format!("{:012x}{:06x}-{name}", crate::db::now_ms().max(0), n)
}

/// The site's name back out of a staging name (a name without the token is left as it is).
fn unstaged_name(file: &str) -> &str {
    match file.split_at_checked(19) {
        Some((t, rest)) if t.ends_with('-') && t[..18].bytes().all(|b| b.is_ascii_hexdigit()) => rest,
        _ => file,
    }
}

/// "a.txt" -> "a (2).txt", "a" -> "a (2)". 1 is the name itself.
fn numbered(name: &str, n: u32) -> String {
    if n == 1 {
        return name.to_string();
    }
    match name.rsplit_once('.') {
        Some((base, ext)) if !base.is_empty() => format!("{base} ({n}).{ext}"),
        _ => format!("{name} ({n})"),
    }
}

/// Create `name` in `dir` with an exclusive create that never follows a symlink. If it is
/// taken (a file, a folder or a symlink), try "name (2)", "name (3)"... `skip` names paths
/// that are held by a running download. Returns the new, empty file and its path.
pub fn reserve(dir: &Path, name: &str, skip: impl Fn(&Path) -> bool) -> io::Result<(PathBuf, File)> {
    for n in 1..=MAX_NUMBER {
        let path = dir.join(numbered(name, n));
        if skip(&path) {
            continue;
        }
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o644).custom_flags(O_NOFOLLOW);
        }
        match options.open(&path) {
            Ok(f) => return Ok((path, f)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "no free name"))
}

/// The file at `path` is a regular file (not a symlink) directly inside `dir`. Returns its size.
pub fn verify(dir: &Path, path: &Path) -> io::Result<u64> {
    let meta = std::fs::symlink_metadata(path)?;
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?.canonicalize()?;
    if !meta.file_type().is_file() || parent != dir {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "not a regular file in the expected folder"));
    }
    Ok(meta.len())
}

/// Move a finished, quarantined file from staging into `dir` under `name` (or "name (2)"...),
/// never replacing anything: a hard link fails if the name exists. Across disks (EXDEV) it
/// copies into a new file instead, made with the same no-follow exclusive create, and that
/// file gets quarantine before any content is written. `link: false` forces the copy (tests).
pub fn publish(staged: &Path, dir: &Path, name: &str, link: bool) -> io::Result<PathBuf> {
    publish_with_id(staged, dir, name, link).map(|(p, _)| p)
}

/// The identity of a file from its metadata: (inode, birth time in nanoseconds). The device number is
/// not used: it changes when an external disk is remounted. A swapped-in file has a new birth time even
/// if it reuses the inode. None when either cannot be read (the row then records NO_ID).
fn id_of(m: &std::fs::Metadata) -> Option<(u64, u64)> {
    // Windows: a Metadata has no file index; handle_id and identity use win::file_id instead.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let born = m.created().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
        Some((m.ino(), u64::try_from(born).ok()?))
    }
    #[cfg(not(unix))]
    {
        let _ = m;
        None
    }
}

/// The identity of an open file: the handle itself, so nothing can be swapped between the look and the answer.
fn handle_id(f: &File) -> Option<(u64, u64)> {
    #[cfg(windows)]
    return crate::win::file_id(f);
    #[cfg(not(windows))]
    f.metadata().ok().and_then(|m| id_of(&m))
}

/// `publish`, also returning the identity of the published file, taken from a handle: the staged
/// file's (opened without following links, before the hard link: a link is the same inode) or, for a
/// copy, the new destination file's. None means it could not be taken (the row then records that).
fn publish_with_id(staged: &Path, dir: &Path, name: &str, link: bool) -> io::Result<(PathBuf, Option<(u64, u64)>)> {
    if link {
        // The staged handle stays open across the link; then the target is opened without following
        // links and must be the very same file, else the row records NO_ID.
        #[cfg(unix)]
        let held = {
            use std::os::unix::fs::OpenOptionsExt;
            OpenOptions::new().read(true).custom_flags(O_NOFOLLOW | libc::O_NONBLOCK).open(staged).ok()
        };
        #[cfg(windows)]
        let held = crate::win::open_no_follow(staged).ok();
        for n in 1..=MAX_NUMBER {
            let target = dir.join(numbered(name, n));
            match std::fs::hard_link(staged, &target) {
                Ok(()) => {
                    // The file is published; a staging link that will not go is cleaned at next start.
                    if let Err(e) = std::fs::remove_file(staged) {
                        eprintln!("download: staging link not removed: {e}");
                    }
                    #[cfg(unix)]
                    let id = {
                        use std::os::unix::fs::OpenOptionsExt;
                        let seen = held.as_ref().and_then(handle_id);
                        let there = OpenOptions::new().read(true).custom_flags(O_NOFOLLOW | libc::O_NONBLOCK).open(&target).ok().and_then(|f| handle_id(&f));
                        if seen.is_some() && seen == there { seen } else { None }
                    };
                    #[cfg(windows)]
                    let id = {
                        let seen = held.as_ref().and_then(handle_id);
                        let there = crate::win::path_id(&target);
                        if seen.is_some() && seen == there { seen } else { None }
                    };
                    return Ok((target, id));
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) if cross_device(&e) => break,
                Err(e) => return Err(e),
            }
        }
    }
    let (target, mut out) = reserve(dir, name, |_| false)?;
    let copied = (|| {
        #[cfg(target_os = "macos")]
        crate::mac::ensure_quarantine(&target).map_err(io::Error::other)?;
        io::copy(&mut File::open(staged)?, &mut out)?;
        out.sync_all()?;
        #[cfg(windows)]
        crate::win::ensure_motw(&target).map_err(io::Error::other)?;
        Ok(())
    })();
    if let Err(e) = copied {
        let _ = std::fs::remove_file(&target);
        return Err(e);
    }
    let id = handle_id(&out);
    std::fs::remove_file(staged)?;
    Ok((target, id))
}

fn cross_device(e: &io::Error) -> bool {
    #[cfg(unix)]
    return e.raw_os_error() == Some(EXDEV);
    // shortcut: Windows cross-volume links (ERROR_NOT_SAME_DEVICE) are not handled; 2c.
    #[cfg(not(unix))]
    {
        let _ = e;
        false
    }
}

// Database rows. `path` is the staging file while running, the published file when done.
fn insert(c: &Connection, url: &str, path: &Path, at_ms: i64) -> rusqlite::Result<i64> {
    c.execute(
        "INSERT INTO downloads (url, path, state, bytes, started_ms) VALUES (?1, ?2, 'running', 0, ?3)",
        params![url, path.to_string_lossy(), at_ms],
    )?;
    Ok(c.last_insert_rowid())
}

/// The row's `done` (or other end) state and the file's disk identity are written in ONE update, so a
/// done row never exists without it. Pass None for a state with no published file.
fn finish_row(c: &Connection, id: i64, state: &str, path: &Path, bytes: u64, at_ms: i64, ident: Option<(u64, u64)>) -> rusqlite::Result<usize> {
    // u64 stored as i64 bit for bit (SQLite integers are signed); `ident_of` turns it back.
    // A done or recovered row always has an id. If none could be taken, NO_ID is stored: no file has
    // inode 0, so Open, Show in Finder and Delete refuse that row. Only a row made before the
    // migration is NULL (old rules).
    let ident = if ident.is_none() && matches!(state, "done" | "recovered") { Some(NO_ID) } else { ident };
    let (ino, birth) = ident.map_or((None, None), |(i, b)| (Some(i as i64), Some(b as i64)));
    c.execute(
        "UPDATE downloads SET state = ?2, path = ?3, bytes = ?4, finished_ms = ?5, file_ino = ?6, file_birth = ?7 WHERE id = ?1",
        params![id, state, path.to_string_lossy(), bytes as i64, at_ms, ino, birth],
    )
}

/// Stored when a published file's identity could not be taken, or a row is half NULL (inode 0 is never a real file).
const NO_ID: (u64, u64) = (0, 0);

/// The identity stored in a row. Both columns must be there; an old row (NULL) has none.
/// Both NULL = a row from before the migration (None: old rules). Only one NULL is damage: NO_ID, refused.
fn ident_of(ino: Option<i64>, birth: Option<i64>) -> Option<(u64, u64)> {
    match (ino, birth) {
        (None, None) => None,
        (Some(i), Some(b)) => Some((i as u64, b as u64)),
        _ => Some(NO_ID),
    }
}

fn stored_identity(c: &Connection, id: i64) -> rusqlite::Result<Option<(u64, u64)>> {
    c.query_row("SELECT file_ino, file_birth FROM downloads WHERE id = ?1", [id], |r| Ok(ident_of(r.get(0)?, r.get(1)?)))
}

fn row_of(c: &Connection, id: i64) -> rusqlite::Result<Option<(String, String)>> {
    let mut stmt = c.prepare("SELECT path, state FROM downloads WHERE id = ?1")?;
    let mut rows = stmt.query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    rows.next().transpose()
}

#[derive(Serialize, Debug, PartialEq)]
pub struct Download {
    pub id: i64,
    pub url: String,
    pub name: String,
    pub state: String,
    pub bytes: i64,
    pub started_ms: i64,
    pub finished_ms: Option<i64>,
    /// A file type that can run code on a Mac (the list shows a warning with Keep and Delete).
    pub risky: bool,
    /// A safe kind that can go on the "always open" list (autoopen.rs).
    pub autoable: bool,
}

/// File types that run code when opened. shortcut: by extension only, an archive holding an app is not
/// looked into (F7); upgrade when a real type check is wanted.
const RISKY: [&str; 18] = ["dmg", "pkg", "mpkg", "command", "sh", "tool", "terminal", "workflow", "jar", "mobileconfig", "scpt", "fileloc", "inetloc", "webloc", "img", "iso", "cdr", "sparseimage"];

pub fn risky_name(name: &str) -> bool {
    Path::new(name).extension().and_then(|e| e.to_str()).is_some_and(|e| RISKY.iter().any(|r| r.eq_ignore_ascii_case(e)))
}

/// Newest first, at most 500.
pub fn list(c: &Connection) -> rusqlite::Result<Vec<Download>> {
    let mut stmt = c.prepare("SELECT id, url, path, state, bytes, started_ms, finished_ms FROM downloads WHERE state != 'cancelled' ORDER BY started_ms DESC, id DESC LIMIT ?1")?;
    let rows = stmt.query_map([MAX_LIST], |r| {
        let path: String = r.get(2)?;
        let name = Path::new(&path).file_name().map(|n| unstaged_name(&n.to_string_lossy()).to_string()).unwrap_or_default();
        Ok(Download { id: r.get(0)?, url: r.get(1)?, risky: risky_name(&name), autoable: crate::autoopen::safe_ext(&name).is_some(), name, state: r.get(3)?, bytes: r.get(4)?, started_ms: r.get(5)?, finished_ms: r.get(6)? })
    })?;
    rows.collect()
}

/// Held across reading the progress and sending it, so a send with older numbers never lands after a
/// newer one. Only ever taken off the main thread (see `requested`).
static EMIT: Mutex<()> = Mutex::new(());

fn emit_changed<R: Runtime>(app: &AppHandle<R>, rows: bool) {
    let _order = EMIT.lock().unwrap_or_else(|e| e.into_inner());
    let progress = app.state::<Downloads>().progress.lock().unwrap_or_else(|e| e.into_inner()).clone();
    crate::ipc_guard::emit_ui(app, "downloads-changed", Changed { rows, progress });
}

/// The list changed. Never call it on the main thread.
fn changed<R: Runtime>(app: &AppHandle<R>) {
    emit_changed(app, true);
}

/// New progress numbers for the running downloads (mac/dlctl.rs, at most about 4 times a second, only
/// when a number changed). An empty list: nothing runs any more.
pub fn progress(app: &AppHandle, now: Vec<Progress>) {
    *app.state::<Downloads>().progress.lock().unwrap_or_else(|e| e.into_inner()) = now;
    #[cfg(feature = "selftest")]
    PROGRESS_SENT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    // Sent from another thread (see `requested`), always the latest numbers, so the order of sends
    // does not matter.
    let app = app.clone();
    std::thread::spawn(move || emit_changed(&app, false));
}

/// Progress events sent (selftest).
#[cfg(feature = "selftest")]
pub static PROGRESS_SENT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The progress the next `downloads-changed` carries (selftest).
#[cfg(feature = "selftest")]
pub fn progress_now<R: Runtime>(app: &AppHandle<R>) -> Vec<Progress> {
    app.state::<Downloads>().progress.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Tab `label` wants to download `url`. Picks and reserves the staging file and sets
/// `destination` to it. False refuses the download. Runs on the main thread, so it only does
/// a few file and database calls. `destination` comes in as wry's guess (downloads folder
/// plus the suggested name); only its last part is used, and only after cleaning.
pub fn requested(app: &AppHandle, label: &str, url: &Url, destination: &mut PathBuf) -> bool {
    match start(app, label, url, destination) {
        Ok(path) => {
            *destination = path;
            // Off the main thread: an emit to the popover waits on its window lock, which a reparent on
            // another thread holds while it waits for the main thread (a deadlock seen in the selftest).
            let app = app.clone();
            std::thread::spawn(move || {
                changed(&app);
                // Every admitted download is Ali's own (a click, a key press or his Retry or menu choice):
                // the list opens so he sees it run.
                crate::ipc_guard::emit_ui(&app, "show-downloads", ());
            });
            true
        }
        Err(e) => {
            eprintln!("download refused: {e}");
            // wry reports this refusal as a failed download of the URL: never let it end another.
            app.state::<Downloads>().ledger().refused(url.as_str());
            false
        }
    }
}

fn start(app: &AppHandle, label: &str, url: &Url, destination: &Path) -> Result<PathBuf, String> {
    use std::sync::atomic::Ordering::SeqCst;
    if !crate::tabs::web_target(url, &ipc_guard::app_origins(app)) || url.as_str().len() > crate::nav::MAX_INPUT {
        return Err("only http and https web addresses".into());
    }
    let state = app.state::<Downloads>();
    let (_, staging) = state.dirs.as_ref().ok_or("downloads folder not available")?;
    let name = clean_name(&destination.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
    let tab = tab_id(label).ok_or("not a tab")?;
    // Claude's tabs never download, whatever clicks came before: a download is Ali's own choice.
    if crate::tabs::is_agent(app, tab) {
        REFUSED_AGENT_TAB.fetch_add(1, SeqCst);
        return Err("tabs shared with Claude cannot download".into());
    }
    // A download Iron already stopped before it had a place (`cancel:` does not stop it then: measured).
    #[cfg(target_os = "macos")]
    if crate::mac::dlctl::stopped_current() {
        return Err("this download was stopped".into());
    }
    let active = crate::tabs::active_id(app);
    #[cfg(feature = "selftest")]
    let any_gesture = crate::tabs::GESTURE_FOR_TESTS.load(SeqCst);
    #[cfg(not(feature = "selftest"))]
    let any_gesture = false;
    // A download Iron itself started for Ali (Retry, the page menu) for exactly this address in this tab.
    #[cfg(target_os = "macos")]
    let grant = crate::mac::dlctl::take_grant(url.as_str(), tab).filter(|_| !control("nogrant"));
    #[cfg(not(target_os = "macos"))]
    let grant: Option<Option<i64>> = None;
    let any_gesture = any_gesture || grant.is_some();
    // One lock over every check, reserve and register, so two downloads never share a name.
    let mut inner = state.ledger();
    match inner.admit(url.as_str(), tab, active, Instant::now(), any_gesture) {
        Ok(()) => {}
        Err(Refusal::SameUrl) => {
            REFUSED_SAME_URL.fetch_add(1, SeqCst);
            return Err("this address is already downloading".into());
        }
        Err(Refusal::Background) => return Err("only the tab you are looking at may download".into()),
        Err(Refusal::NoGesture) => {
            REFUSED_NO_GESTURE.fetch_add(1, SeqCst);
            return Err("no click or key press started this download".into());
        }
    }
    let staged_files = std::fs::read_dir(staging).map(|d| d.count()).unwrap_or(MAX_FILES);
    if inner.running.len() + staged_files >= MAX_FILES {
        return Err("too many downloads".into());
    }
    let (path, file) = reserve(staging, &staging_name(&name), |p| inner.holds(p)).map_err(|e| e.to_string())?;
    drop(file);
    if !keep_placeholder() {
        // Only our own empty file is removed; anything else stays and the download is refused.
        if verify(staging, &path).ok() != Some(0) || std::fs::remove_file(&path).is_err() {
            return Err("reserved file changed".into());
        }
    }
    let id = match app.state::<crate::db::Db>().run(|c| insert(c, url.as_str(), &path, crate::db::now_ms())) {
        Ok(id) => id,
        Err(e) => {
            let _ = std::fs::remove_file(&path);
            return Err(e);
        }
    };
    #[cfg(target_os = "macos")]
    if (ask_on() || control("always")) && !control("nopanel") {
        ask_enqueue(app, id, &name);
    }
    #[cfg(target_os = "macos")]
    crate::mac::dlctl::track(app, id);
    inner.begin(Running { url: url.as_str().to_string(), id, staged: path.clone(), name, tab });
    // A Retry replaces its failed or stopped row (that row has no file left).
    if let Some(Some(old)) = grant {
        let _ = app.state::<crate::db::Db>().run(|c| c.execute("DELETE FROM downloads WHERE id = ?1 AND state IN ('failed', 'stopped')", [old]));
    }
    Ok(path)
}

fn keep_placeholder() -> bool {
    #[cfg(feature = "selftest")]
    if KEEP_PLACEHOLDER_FOR_TESTS.load(std::sync::atomic::Ordering::SeqCst) {
        return !KEEP_PLACEHOLDER;
    }
    KEEP_PLACEHOLDER
}

/// A download ended. wry gives only the URL (no path on the Mac); `Ledger` says which
/// running download, if any, this report belongs to.
pub fn finished(app: &AppHandle, url: &Url, success: bool) {
    let state = app.state::<Downloads>();
    // A download Iron tracks (mac/dlctl.rs) is known by its WebKit object: it ends by row id, so no
    // report about another download of the same address can end it. The rest go by address.
    #[cfg(target_os = "macos")]
    let running = match crate::mac::dlctl::untrack_current() {
        crate::mac::dlctl::Report::Tracked(id) => state.ledger().finish_id(id),
        // Iron cancelled it and has ended it already.
        crate::mac::dlctl::Report::Cancelled => return,
        // Every admitted download is tracked, so this one never started here (refused, or it failed
        // before its started callback, like a refused redirect). It must not end another download
        // of the same address: it only uses up a ghost.
        crate::mac::dlctl::Report::Other => {
            state.ledger().use_ghost(url.as_str());
            return;
        }
    };
    #[cfg(not(target_os = "macos"))]
    let running = state.ledger().finish(url.as_str(), success);
    end(app, running, success);
}

/// Download `id` ended without a report from WebKit (Iron cancelled it: mac/dlctl.rs). Any thread.
pub fn ended(app: &AppHandle, id: i64, success: bool) {
    let running = app.state::<Downloads>().ledger().finish_id(id);
    end(app, running, success);
}

/// The end of running download `r`: publish, keep or delete its file, by the rules below.
fn end(app: &AppHandle, running: Option<Running>, success: bool) {
    let state = app.state::<Downloads>();
    let (Some(r), Some((dir, staging))) = (running, state.dirs.clone()) else { return };
    // A finished file that has an open question is marked in its row at once (before any thread
    // starts), so a quit now does not lose it: the next start publishes it (`recover_files`).
    let waiting = success && state.asks().answers.contains_key(&r.id);
    if waiting {
        let _ = app.state::<crate::db::Db>().run(|c| c.execute("UPDATE downloads SET state = 'waiting' WHERE id = ?1 AND state = 'running'", [r.id]));
    }
    let app = app.clone();
    // File checks, quarantine and the move happen off the main thread (and every emit: see `requested`).
    std::thread::spawn(move || {
        if waiting {
            changed(&app);
        }
        let ask = ask_take(&app, r.id, success);
        let stopped = {
            let st = app.state::<Downloads>();
            let mut s = st.stopping.lock().unwrap_or_else(|e| e.into_inner());
            let was = s.contains(&r.id);
            s.retain(|&i| i != r.id);
            was
        };
        // Cancel always removes the row and the staging file, in whatever order the events came. A Cancel
        // from the downloads list that lands after WebKit reported the finish never deletes the file: it is
        // published as usual. A Cancel that crosses a finish still inside WebKit ends the download as
        // cancelled, and its own staged file goes even if it was complete (Ali pressed Cancel). Its row
        // stays as `stopped`, so it can be retried.
        if matches!(ask, Some(Ask::Cancelled)) && !(success && stopped) && !control("keep") {
            let _ = settle(&dir, &staging, &r, false, &r.name);
            let _ = app.state::<crate::db::Db>().run(|c| {
                if stopped {
                    finish_row(c, r.id, "stopped", &r.staged, 0, crate::db::now_ms(), None)
                } else {
                    c.execute("DELETE FROM downloads WHERE id = ?1", [r.id])
                }
            });
            changed(&app);
            return;
        }
        // Where the file may go, in order: the folder Ali chose, then the downloads folder. A finished
        // file is never deleted for want of a place.
        let mut targets = vec![];
        if let Some(t) = if let Some(Ask::Chosen(p)) = &ask { chosen_target(p) } else { None } {
            targets.push(t);
        }
        if !control("nofallback") {
            targets.push((dir.clone(), r.name.clone()));
        }
        let mut out = ("kept", r.staged.clone(), 0, None);
        if !success {
            out = settle(&dir, &staging, &r, false, &r.name);
        } else {
            for (d, n) in &targets {
                out = settle(d, &staging, &r, true, n);
                if out.0 != "kept" {
                    break;
                }
            }
        }
        let (state, path, bytes, found) = out;
        let state = if stopped && state == "failed" { "stopped" } else { state };
        // The identity (taken from the publish handle) goes into the same update that says done.
        let _ = app.state::<crate::db::Db>().run(|c| finish_row(c, r.id, state, &path, bytes, crate::db::now_ms(), found));
        changed(&app);
        // F6: a finished file of a kind Ali listed opens by itself, through the same checks as the Open button.
        if state == "done" {
            let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            if let Some(fixed) = crate::autoopen::plan(&app.state::<crate::db::DataDir>().0, &name, r.tab) {
                let _ = open_inner(&app, r.id, Some(fixed));
            }
        }
    });
}

/// At start. The one rule: a staged file is deleted only when its row says Ali pressed Cancel
/// (`cancelled`). Everything else keeps its bytes: rows `running` (Iron quit mid-download: the file may
/// be partial), `waiting` and `kept` are published into the downloads folder with the usual checks;
/// `blocked`, `no-quarantine` and `failed` rows, and files with no row, are not touched. Any database
/// error returns Err and nothing is deleted.
fn recover_files(c: &Connection, dir: &Path, staging: &Path) -> rusqlite::Result<()> {
    let rows: Vec<(i64, String, String)> =
        c.prepare("SELECT id, path, state FROM downloads WHERE state IN ('cancelled', 'running', 'waiting', 'kept')")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?;
    for (id, path, was) in rows {
        let staged = PathBuf::from(path);
        let there = std::fs::symlink_metadata(&staged).is_ok();
        if was == "cancelled" {
            // Only the exact path of this row, and never one that another row also names.
            let shared: i64 = c.query_row("SELECT count(*) FROM downloads WHERE path = ?1 AND id != ?2", params![staged.to_string_lossy(), id], |r| r.get(0))?;
            if shared == 0 && verify(staging, &staged).is_ok() {
                let _ = std::fs::remove_file(&staged);
            }
            c.execute("DELETE FROM downloads WHERE id = ?1", [id])?;
            continue;
        }
        if !there {
            finish_row(c, id, "failed", &staged, 0, crate::db::now_ms(), None)?;
            continue;
        }
        let name = clean_name(unstaged_name(&staged.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
        let r = Running { url: String::new(), id, staged, name: name.clone(), tab: 0 };
        let (state, path, bytes, found) = settle(dir, staging, &r, true, &name);
        // A file from a download that never reported its end may be cut short: say so.
        let state = if was == "running" && state == "done" { "recovered" } else { state };
        finish_row(c, id, state, &path, bytes, crate::db::now_ms(), found)?;
    }
    Ok(())
}

// What a finished download ends as, where its file is, and its size. It is published into `dir`
// as `name` (the downloads folder and the site's name, or what Ali picked at the Save panel).
// "kept": the file is good but could not be moved; it stays in staging (never deleted for that).
fn settle(dir: &Path, staging: &Path, r: &Running, success: bool, name: &str) -> (&'static str, PathBuf, u64, Option<(u64, u64)>) {
    let staged = r.staged.clone();
    let checked = verify(staging, &staged);
    if !success {
        if checked.is_ok() {
            let _ = std::fs::remove_file(&staged);
        }
        return ("failed", staged, 0, None);
    }
    let bytes = match checked {
        Ok(b) => b,
        Err(e) => {
            eprintln!("download: finished file failed the check: {e}");
            return ("blocked", staged, 0, None);
        }
    };
    // Fail closed: a file that cannot be quarantined stays in staging and is never shown.
    if let Err(e) = quarantine(&staged) {
        eprintln!("download: quarantine not set: {e}");
        return ("no-quarantine", staged, bytes, None);
    }
    match publish_with_id(&staged, dir, name, true) {
        Ok((path, id)) => ("done", path, bytes, id),
        Err(e) => {
            eprintln!("download: could not move into {}: {e}", dir.display());
            ("kept", staged, bytes, None)
        }
    }
}

fn quarantine(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let _already = crate::mac::ensure_quarantine(path)?;
        #[cfg(feature = "selftest")]
        if _already {
            WEBKIT_QUARANTINED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        Ok(())
    }
    // Windows: the Mark of the Web (a Zone.Identifier stream, zone 3).
    #[cfg(windows)]
    {
        crate::win::ensure_motw(path).map(|_| ())
    }
}

/// What Iron recorded about a finished download: its path, size, end time, and (when the row
/// has one) its disk identity.
struct Finished {
    path: PathBuf,
    bytes: i64,
    finished_ms: Option<i64>,
    identity: Option<(u64, u64)>,
}

/// The record of finished row `id`. Refuses a row that is not `done`. Any failed lookup refuses.
fn finished_row<R: Runtime>(app: &AppHandle<R>, id: i64) -> Result<Finished, String> {
    finished_row_in(app, id, &["done"])
}

/// `finished_row` for any of the given states (Delete also takes a `recovered` row).
fn finished_row_in<R: Runtime>(app: &AppHandle<R>, id: i64, states: &[&str]) -> Result<Finished, String> {
    let row = app.state::<crate::db::Db>().run(|c| {
        let mut stmt = c.prepare("SELECT path, state, bytes, finished_ms, file_ino, file_birth FROM downloads WHERE id = ?1")?;
        let mut rows = stmt.query_map([id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, Option<i64>>(3)?, ident_of(r.get(4)?, r.get(5)?))))?;
        rows.next().transpose()
    })?;
    let (path, state, bytes, finished_ms, identity) = row.ok_or("no such download")?;
    if !states.contains(&state.as_str()) {
        return Err("this download is not finished".into());
    }
    let st = app.state::<Downloads>();
    st.dirs.as_ref().ok_or("downloads folder not available")?;
    Ok(Finished { path: PathBuf::from(path), bytes, finished_ms, identity })
}

/// Is the file at `f.path` still the file Iron finished? A plain file in its row's own folder. Then,
/// all on one open file (no symlink followed, never blocks on a FIFO): a regular file, the same disk
/// identity when known, the recorded size, not written after Iron finished it, and still quarantined.
/// Off the main thread on purpose: a stuck network folder must not freeze the app.
fn check_finished(f: &Finished) -> Result<(), String> {
    check_finished_with(f, true).map(|_| ())
}

/// `quarantine: false` skips the safety flag check (Delete: a file that lost its flag may still go to the Trash).
/// Returns the (device, inode) of the file it checked, so a caller can see it is still the same file later.
fn check_finished_with(f: &Finished, quarantine: bool) -> Result<Option<(u64, u64)>, String> {
    let gone = || "the file is gone or was moved".to_string();
    let folder = f.path.parent().and_then(|p| p.canonicalize().ok()).ok_or_else(gone)?;
    verify(&folder, &f.path).map_err(|_| gone())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let file = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(&f.path).map_err(|_| gone())?;
        let meta = file.metadata().map_err(|_| gone())?;
        if !meta.file_type().is_file() {
            return Err(gone());
        }
        if f.identity == Some(NO_ID) {
            return Err("this download has no recorded file id".into());
        }
        let found = id_of(&meta);
        if f.identity.is_some_and(|known| Some(known) != found) {
            return Err("the file was replaced after it was downloaded".into());
        }
        let changed_ms = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as i64);
        if !file_unchanged(meta.len(), f.bytes, changed_ms, f.finished_ms) && !control("nochange") {
            return Err("the file was changed after it was downloaded".into());
        }
        #[cfg(target_os = "macos")]
        if quarantine && !crate::mac::has_quarantine(&file) {
            return Err("the file lost its macOS safety flag".into());
        }
        Ok(found)
    }
    #[cfg(windows)]
    {
        let file = crate::win::open_no_follow(&f.path).map_err(|_| gone())?;
        let meta = file.metadata().map_err(|_| gone())?;
        // A link or junction is opened as itself and is not a plain file.
        if !meta.file_type().is_file() || std::fs::symlink_metadata(&f.path).map(|m| !m.file_type().is_file()).unwrap_or(true) {
            return Err(gone());
        }
        if f.identity == Some(NO_ID) {
            return Err("this download has no recorded file id".into());
        }
        let found = handle_id(&file);
        if f.identity.is_some_and(|known| Some(known) != found) {
            return Err("the file was replaced after it was downloaded".into());
        }
        let changed_ms = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as i64);
        if !file_unchanged(meta.len(), f.bytes, changed_ms, f.finished_ms) && !control("nochange") {
            return Err("the file was changed after it was downloaded".into());
        }
        if quarantine && !crate::win::has_motw(&f.path) {
            return Err("the file lost its Windows safety mark".into());
        }
        Ok(found)
    }
}

/// The identity (inode, birth time) of the file at `path` itself (a symlink is not followed).
pub(crate) fn identity(path: &Path) -> Option<(u64, u64)> {
    #[cfg(windows)]
    return crate::win::path_id(path);
    #[cfg(not(windows))]
    std::fs::symlink_metadata(path).ok().and_then(|m| id_of(&m))
}

/// Same size as recorded, and last written no later than when Iron finished it. Unknown means changed.
fn file_unchanged(size: u64, bytes: i64, changed_ms: Option<i64>, finished_ms: Option<i64>) -> bool {
    matches!((changed_ms, finished_ms), (Some(c), Some(f)) if c <= f) && i64::try_from(size).ok() == Some(bytes)
}

/// Open a finished download with its app (NSWorkspace, so Gatekeeper checks the quarantined file
/// first). By row id only; the chrome never sends a path.
pub fn open<R: Runtime>(app: &AppHandle<R>, id: i64) -> Result<(), String> {
    open_inner(app, id, None)
}

/// `with`: a fixed app to open it in (an auto-open); None opens it with Ali's own default app.
fn open_inner<R: Runtime>(app: &AppHandle<R>, id: i64, with: Option<&'static str>) -> Result<(), String> {
    let f = finished_row(app, id)?;
    // The checks run here, off the main thread (a stuck volume must not freeze the app); only the
    // open itself hops to the main thread. A local process that can write the folder could swap the
    // file during that hop; that is outside the web page threat model (DECISIONS).
    check_finished(&f)?;
    #[cfg(feature = "selftest")]
    {
        OPENED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        *crate::autoopen::LAST_APP.lock().unwrap_or_else(|e| e.into_inner()) = with.map(str::to_string);
        Ok(())
    }
    #[cfg(all(not(feature = "selftest"), target_os = "macos"))]
    return app.run_on_main_thread(move || match with {
        Some(fixed) => crate::mac::open_file_with(&f.path, fixed),
        None => crate::mac::open_file(&f.path),
    }).map_err(|e| e.to_string());
    // Windows: always the default app ("with" names a Mac app).
    #[cfg(all(not(feature = "selftest"), windows))]
    {
        let _ = with;
        app.run_on_main_thread(move || {
            if let Err(e) = crate::win::shell_open(&f.path) {
                eprintln!("download: {e}");
            }
        })
        .map_err(|e| e.to_string())
    }
}

/// "Always open files like this" on finished row `id`: its kind goes on the list if it is a safe one.
/// Returns the kind. The name comes from the row's own file name, never from the page.
pub fn auto_open_add(app: &AppHandle, id: i64) -> Result<String, String> {
    let f = finished_row(app, id)?;
    let name = f.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let dir = app.state::<crate::db::DataDir>().0.clone();
    // Refuse an unsafe kind before asking anything.
    let ext = crate::autoopen::safe_ext(&name).ok_or("Iron only opens a few safe kinds of file by itself (pdf, images, text and video).")?;
    if crate::autoopen::read(&dir).contains(&ext) {
        return Ok(ext);
    }
    // Opt-in: a question with Cancel as the default. Cancel changes nothing.
    if !crate::autoopen::confirm(app, &ext)? {
        return Ok(String::new());
    }
    crate::autoopen::add(&dir, &name)
}

/// The file of finished row `id` for a drag out of the list (F5): the same checks as Open (own folder, same
/// inode and birth time, recorded size, not written since, still quarantined). Off the main thread.
pub fn drag_source<R: Runtime>(app: &AppHandle<R>, id: i64) -> Result<PathBuf, String> {
    let f = finished_row(app, id)?;
    check_finished(&f)?;
    Ok(f.path)
}

/// Counts drags that passed the checks (selftest; no native session is started there).
#[cfg(feature = "selftest")]
pub static DRAGGED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Start dragging finished download `id` out of the view `label` (a native copy-only drag). By row id only.
pub fn drag_out(app: &AppHandle, label: &str, id: i64) -> Result<(), String> {
    let path = drag_source(app, id)?;
    #[cfg(feature = "selftest")]
    {
        let _ = (label, path);
        DRAGGED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
    #[cfg(all(not(feature = "selftest"), target_os = "macos"))]
    return crate::mac::dragout::start(app, label, path);
    // shortcut: no drag out on Windows yet (2c).
    #[cfg(all(not(feature = "selftest"), not(target_os = "macos")))]
    {
        let _ = (label, path);
        Err("not supported on this system yet".into())
    }
}

/// Cancel running download `id` (the downloads list). The same end as a Cancel at the Save panel: the
/// row is marked `cancelled` first (a restart then deletes only this row's exact staging file), the
/// answer is Cancel, and the end (mac/dlctl.rs, once WebKit stopped) removes the staging file. The row stays as
/// `stopped`. Only a download still running can be cancelled, so a finished file is never deleted.
pub fn cancel(app: &AppHandle, id: i64) -> Result<(), String> {
    let state = app.state::<Downloads>();
    {
        let ledger = state.ledger();
        if !ledger.running.iter().any(|r| r.id == id) {
            return Err("this download is not running".into());
        }
        state.stopping.lock().unwrap_or_else(|e| e.into_inner()).push(id);
        let _ = app.state::<crate::db::Db>().run(|c| c.execute("UPDATE downloads SET state = 'cancelled' WHERE id = ?1 AND state = 'running'", [id]));
        state.asks().answers.insert(id, Ask::Cancelled);
    }
    #[cfg(target_os = "macos")]
    {
        // Its Save panel, if open, closes (queued ones are skipped: only waiting answers are shown).
        ask_dismiss(app, id);
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = app.clone();
        app.run_on_main_thread(move || {
            let _ = tx.send(crate::mac::dlctl::cancel(&handle, id));
        })
        .map_err(|e| e.to_string())?;
        // A slow main thread: the row already says cancelled and the stop is queued, so it is pending, not failed.
        pending(rx.recv_timeout(Duration::from_secs(5)), "the download could not be stopped")
    }
    // shortcut: no cancel on Windows yet (2c needs the WebView2 download object).
    #[cfg(not(target_os = "macos"))]
    Err("not supported on this system yet".into())
}

/// The answer of a main-thread step: done, refused (`no`), or still queued after the wait (pending: Ok,
/// the list updates when it runs).
#[cfg(target_os = "macos")]
fn pending(answer: Result<bool, std::sync::mpsc::RecvTimeoutError>, no: &str) -> Result<(), String> {
    match answer {
        Ok(true) => Ok(()),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            eprintln!("download: the main thread is slow; the step is pending");
            Ok(())
        }
        _ => Err(no.into()),
    }
}

/// Start failed or stopped download `id` again: the same address from the row (never from the chrome),
/// in the tab Ali is looking at, through the usual start (staging, Save panel, quarantine). It counts as
/// Ali's choice for that one download only (mac/dlctl.rs grant). The new download gets a new row and the
/// old row goes.
pub fn retry(app: &AppHandle, id: i64) -> Result<(), String> {
    let (url, state): (String, String) = app
        .state::<crate::db::Db>()
        .run(|c| c.query_row("SELECT url, state FROM downloads WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?))).map(Some).or_else(|e| if e == rusqlite::Error::QueryReturnedNoRows { Ok(None) } else { Err(e) }))?
        .ok_or("no such download")?;
    if state != "failed" && state != "stopped" {
        return Err("only a failed or cancelled download can be tried again".into());
    }
    let url = Url::parse(&url).map_err(|_| "this address cannot be downloaded".to_string())?;
    if !crate::tabs::web_target(&url, &ipc_guard::app_origins(app)) {
        return Err("only http and https web addresses".into());
    }
    #[cfg(target_os = "macos")]
    {
        let tab = crate::tabs::active_id(app).ok_or("no tab")?;
        let w = app.get_webview(&format!("tab-{tab}")).ok_or("no tab")?;
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = app.clone();
        w.with_webview(move |pw| {
            let view = pw.inner() as usize;
            // Only an ordinary web tab (not Claude's, hidden or the home screen) may download.
            let ok = crate::tabs::menu_tab(&handle, view) == Some(tab) && crate::mac::dlctl::start(&handle, view, &url, tab, Some(id));
            let _ = tx.send(ok);
        })
        .map_err(|e| e.to_string())?;
        // A slow main thread: the start is queued and still runs its own checks, so it is pending.
        pending(rx.recv_timeout(Duration::from_secs(5)), "this tab cannot download")
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = url;
        Err("not supported on this system yet".into())
    }
}

/// Show a download in Finder. Only finished rows from our own table, by id, and only if the
/// file is still a regular file in the downloads folder.
pub fn reveal<R: Runtime>(app: &AppHandle<R>, id: i64) -> Result<(), String> {
    let (path, state) = app.state::<crate::db::Db>().run(|c| row_of(c, id))?.ok_or("no such download")?;
    if state != "done" {
        return Err("this download is not finished".into());
    }
    let path = PathBuf::from(path);
    let (dir, _) = app.state::<Downloads>().dirs.clone().ok_or("downloads folder not available")?;
    verify(&dir, &path).map_err(|_| "the file is gone or was moved".to_string())?;
    // A stored identity must match the file now (lstat, no follow). An old row has none and skips this.
    if let Some(known) = app.state::<crate::db::Db>().run(|c| stored_identity(c, id))? {
        if known == NO_ID {
            return Err("this download has no recorded file id".into());
        }
        if identity(&path) != Some(known) {
            return Err("the file was replaced after it was downloaded".into());
        }
    }
    #[cfg(feature = "selftest")]
    {
        REVEALED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
    #[cfg(all(not(feature = "selftest"), target_os = "macos"))]
    return app.run_on_main_thread(move || crate::mac::reveal(&path)).map_err(|e| e.to_string());
    #[cfg(all(not(feature = "selftest"), windows))]
    return app
        .run_on_main_thread(move || {
            if let Err(e) = crate::win::reveal(&path) {
                eprintln!("download: {e}");
            }
        })
        .map_err(|e| e.to_string());
}

/// Move finished download `id` to the Trash (never an unlink), then drop its row. Same checks as
/// `reveal`: a plain file in the downloads folder, by row id only.
pub fn trash(app: &AppHandle, id: i64) -> Result<(), String> {
    // The same file checks as Open (a plain file, the recorded size, same disk identity, not written
    // after Iron finished it), so an old row never trashes a newer file with the same name.
    let f = finished_row_in(app, id, &["done", "recovered"])?;
    let checked = check_finished_with(&f, false)?;
    #[allow(unused_variables)] // the selftest build never moves the file
    let path = f.path;
    // The selftest never touches the real Trash; it counts the call.
    #[cfg(feature = "selftest")]
    TRASHED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    // Right before the move: the name must still be the very file that passed the checks (lstat, no follow).
    // No identity to compare means nothing proves it is the same file: refuse (fail closed).
    if checked.is_none() || identity(&path) != checked {
        return Err("the file was replaced just now".into());
    }
    #[cfg(all(not(feature = "selftest"), target_os = "macos"))]
    crate::mac::trash(&path)?;
    #[cfg(all(not(feature = "selftest"), windows))]
    crate::win::trash(&path)?;
    app.state::<crate::db::Db>().run(|c| c.execute("DELETE FROM downloads WHERE id = ?1 AND state IN ('done', 'recovered')", [id]))?;
    changed(app);
    Ok(())
}

/// "Clear list": remove the rows of downloads that are over. Running, waiting and cancelling rows stay
/// (they hold live state), and so do `kept`, `no-quarantine` and `blocked` rows (a file still in staging or held back). Files are never touched.
pub fn clear(app: &AppHandle) -> Result<usize, String> {
    let n = app.state::<crate::db::Db>().run(|c| c.execute("DELETE FROM downloads WHERE state NOT IN ('running', 'waiting', 'cancelled', 'kept', 'no-quarantine', 'blocked')", []))?;
    changed(app);
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn risky_types() {
        for n in ["a.dmg", "A.PKG", "x.mpkg", "r.command", "s.sh", "t.tool", "w.terminal", "f.workflow", "j.jar", "c.mobileconfig", "s.scpt", "a.fileloc", "b.inetloc", "c.webloc"] {
            assert!(risky_name(n), "{n}");
        }
        for n in ["Foo.app", "a.zip", "notes.txt", "dmg", "a.dmg.txt", "", "sh"] {
            assert!(!risky_name(n), "{n}");
        }
    }

    static NEXT: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!("iron-dl-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
            std::fs::create_dir(&p).unwrap();
            Self(p.canonicalize().unwrap())
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn free(_: &Path) -> bool {
        false
    }

    fn recovery_db(t: &TempDir) -> (Connection, PathBuf, PathBuf) {
        let (dir, staging) = (t.0.join("dl"), t.0.join("st"));
        std::fs::create_dir(&dir).unwrap();
        std::fs::create_dir(&staging).unwrap();
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE downloads (id INTEGER PRIMARY KEY, url TEXT NOT NULL, path TEXT NOT NULL, state TEXT NOT NULL, bytes INTEGER NOT NULL, started_ms INTEGER NOT NULL, finished_ms INTEGER, file_ino INTEGER, file_birth INTEGER);").unwrap();
        (c, dir.canonicalize().unwrap(), staging.canonicalize().unwrap())
    }

    // A staged file with a row in `state`.
    fn staged_row(c: &Connection, staging: &Path, name: &str, state: &str) -> (i64, PathBuf) {
        let p = staging.join(name);
        std::fs::write(&p, b"body").unwrap();
        let id = insert(c, "http://x/", &p, 1).unwrap();
        c.execute("UPDATE downloads SET state = ?2 WHERE id = ?1", params![id, state]).unwrap();
        (id, p)
    }

    fn state_of(c: &Connection, id: i64) -> Option<String> {
        c.query_row("SELECT state FROM downloads WHERE id = ?1", [id], |r| r.get(0)).ok()
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn recovery_publishes_waiting_kept_and_running_files() {
        let t = TempDir::new();
        let (c, dir, staging) = recovery_db(&t);
        let (w, wp) = staged_row(&c, &staging, "w.bin", "waiting");
        let (k, kp) = staged_row(&c, &staging, "k.bin", "kept");
        let (r, rp) = staged_row(&c, &staging, "r.bin", "running");
        recover_files(&c, &dir, &staging).unwrap();
        for n in ["w.bin", "k.bin", "r.bin"] {
            assert_eq!(std::fs::read(dir.join(n)).unwrap(), b"body");
        }
        assert!(!wp.exists() && !kp.exists() && !rp.exists());
        assert_eq!(state_of(&c, w).as_deref(), Some("done"));
        assert_eq!(state_of(&c, k).as_deref(), Some("done"));
        assert_eq!(state_of(&c, r).as_deref(), Some("recovered"));
    }

    #[test]
    fn recovery_keeps_blocked_failed_and_unknown_files_untouched() {
        let t = TempDir::new();
        let (c, dir, staging) = recovery_db(&t);
        let kept: Vec<_> = ["blocked", "no-quarantine", "failed"].iter().map(|s| (staged_row(&c, &staging, &format!("{s}.bin"), s), *s)).collect();
        let unknown = staging.join("unknown.bin");
        std::fs::write(&unknown, b"body").unwrap();
        recover_files(&c, &dir, &staging).unwrap();
        for ((id, p), s) in kept {
            assert!(p.exists(), "{s} file was deleted");
            assert_eq!(state_of(&c, id).as_deref(), Some(s));
        }
        assert!(unknown.exists());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    }

    #[test]
    fn only_a_cancelled_row_deletes() {
        let t = TempDir::new();
        let (c, dir, staging) = recovery_db(&t);
        let (id, p) = staged_row(&c, &staging, "c.bin", "cancelled");
        recover_files(&c, &dir, &staging).unwrap();
        assert!(!p.exists());
        assert_eq!(state_of(&c, id), None);
    }

    // A stale cancelled row (its delete failed) and a newer waiting row name the same staging path:
    // the newer download's bytes are kept and published.
    #[test]
    #[cfg(target_os = "macos")]
    fn a_stale_cancelled_row_never_deletes_a_later_downloads_file() {
        let t = TempDir::new();
        let (c, dir, staging) = recovery_db(&t);
        let (_, p) = staged_row(&c, &staging, "same.bin", "cancelled");
        let b = insert(&c, "http://y/", &p, 2).unwrap();
        c.execute("UPDATE downloads SET state = 'waiting' WHERE id = ?1", [b]).unwrap();
        recover_files(&c, &dir, &staging).unwrap();
        assert_eq!(std::fs::read(dir.join("same.bin")).unwrap(), b"body");
        assert_eq!(state_of(&c, b).as_deref(), Some("done"));
    }

    // The control: names that are reused would fail this. Each staging name is new for life, even
    // when the earlier file is gone, and the site's name comes back out of it.
    #[test]
    fn staging_names_are_never_reused() {
        let t = TempDir::new();
        let a = staging_name("x.bin");
        std::fs::write(t.0.join(&a), b"1").unwrap();
        std::fs::remove_file(t.0.join(&a)).unwrap();
        let b = staging_name("x.bin");
        assert_ne!(a, b);
        assert_eq!(unstaged_name(&a), "x.bin");
        assert_eq!(unstaged_name("plain.bin"), "plain.bin");
        assert_eq!(unstaged_name("short"), "short");
    }

    #[test]
    fn a_database_error_keeps_every_file() {
        let t = TempDir::new();
        let (c, dir, staging) = recovery_db(&t);
        let (_, p) = staged_row(&c, &staging, "x.bin", "cancelled");
        c.execute_batch("DROP TABLE downloads;").unwrap();
        assert!(recover_files(&c, &dir, &staging).is_err());
        assert!(p.exists());
    }

    // The queue is freed only by the panel that holds it: another download's end never frees it.
    #[test]
    fn a_dismiss_of_one_panel_leaves_the_other_held() {
        let mut a = Asks { showing: true, showing_id: Some(2), ..Asks::default() };
        assert!(!a.release(1));
        assert!(a.showing && a.showing_id == Some(2));
        assert!(a.release(2));
        assert!(!a.showing && a.showing_id.is_none());
    }

    #[test]
    fn chosen_target_needs_a_real_folder_and_cleans_the_name() {
        let t = TempDir::new();
        assert_eq!(chosen_target(&t.0.join("a.txt")), Some((t.0.clone(), "a.txt".into())));
        assert_eq!(chosen_target(&t.0.join(".hidden")).map(|x| x.1), Some("hidden".into()));
        assert_eq!(chosen_target(&t.0.join("nope").join("a.txt")), None);
        assert_eq!(chosen_target(Path::new("/")), None);
    }

    // The path of a new reservation.
    fn r(dir: &Path, name: &str, skip: impl Fn(&Path) -> bool) -> io::Result<PathBuf> {
        reserve(dir, name, skip).map(|(p, _)| p)
    }

    #[test]
    fn names_are_cleaned() {
        for (raw, want) in [
            ("../../x", "_.._x"),
            ("../../evil.command", "_.._evil.command"),
            ("", "download"),
            ("...", "download"),
            ("   ", "download"),
            (".hidden", "hidden"),
            ("..bashrc", "bashrc"),
            ("a\\b:c", "a_b_c"),
            ("CON", "_CON"),
            ("con.txt", "_con.txt"),
            ("Lpt9.log", "_Lpt9.log"),
            ("COM0", "COM0"),
            ("CONSOLE.txt", "CONSOLE.txt"),
            ("name. . ", "name"),
            ("evil\u{202E}txt.exe", "eviltxt.exe"),
            ("a\u{2066}b\u{200F}c\u{FEFF}", "abc"),
            ("tab\there\nnew\0", "tabherenew"),
            ("soft\u{00AD}hy\u{034F}phen", "softhyphen"),
            ("mon\u{180E}go\u{2028}li\u{2029}an", "mongolian"),
            ("w\u{2060}o\u{2061}r\u{2062}d\u{2063}s\u{2064}", "words"),
            ("an\u{FFF9}no\u{FFFA}ta\u{FFFB}te", "annotate"),
            ("tag\u{E0001}\u{E0041}\u{E007F}s", "tags"),
            ("vs\u{FE00}\u{FE0F}\u{E0100}\u{E01EF}.txt", "vs.txt"),
            ("fill\u{3164}er", "filler"),
            ("مرحبا.pdf", "مرحبا.pdf"),
            ("日本語 ファイル.zip", "日本語 ファイル.zip"),
        ] {
            assert_eq!(clean_name(raw), want, "{raw:?}");
        }
    }

    #[test]
    fn long_names_keep_the_extension() {
        let n = clean_name(&format!("{}.pdf", "a".repeat(300)));
        assert_eq!(n.len(), 200);
        assert!(n.ends_with("a.pdf"));
        let n = clean_name(&"b".repeat(300));
        assert_eq!(n, "b".repeat(200));
        // Multi-byte letters are never split.
        let n = clean_name(&format!("{}.txt", "é".repeat(300)));
        assert!(n.len() <= 200 && n.ends_with(".txt"), "{}", n.len());
        // A very long "extension" is not kept on its own.
        let n = clean_name(&format!("x.{}", "c".repeat(300)));
        assert_eq!(n.len(), 200);
    }

    #[test]
    fn collisions_are_numbered() {
        let d = TempDir::new();
        let a = r(&d.0, "a.txt", free).unwrap();
        let b = r(&d.0, "a.txt", free).unwrap();
        let c = r(&d.0, "a.txt", free).unwrap();
        assert_eq!([a, b, c].map(|p| p.file_name().unwrap().to_string_lossy().into_owned()), ["a.txt", "a (2).txt", "a (3).txt"]);
        assert_eq!(r(&d.0, "noext", free).unwrap().file_name().unwrap(), "noext");
        assert_eq!(r(&d.0, "noext", free).unwrap().file_name().unwrap(), "noext (2)");
        // A name held by a running download is skipped even though no file is there.
        let held = d.0.join("held.bin");
        assert_eq!(r(&d.0, "held.bin", |p| p == held).unwrap().file_name().unwrap(), "held (2).bin");
    }

    #[cfg(unix)]
    #[test]
    fn symlink_at_target_is_not_followed() {
        let d = TempDir::new();
        let outside = TempDir::new();
        let target = outside.0.join("victim.txt");
        std::fs::write(&target, "keep").unwrap();
        std::os::unix::fs::symlink(&target, d.0.join("x.txt")).unwrap();
        std::os::unix::fs::symlink(outside.0.join("missing"), d.0.join("dangling.txt")).unwrap();
        let p = r(&d.0, "x.txt", free).unwrap();
        assert_eq!(p, d.0.join("x (2).txt"));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep");
        assert_eq!(r(&d.0, "dangling.txt", free).unwrap(), d.0.join("dangling (2).txt"));
        assert!(!outside.0.join("missing").exists(), "a dangling link must not be created through");
        assert!(verify(&d.0, &d.0.join("x.txt")).is_err(), "a symlink fails the finish check");
        assert_eq!(verify(&d.0, &p).unwrap(), 0);
        assert!(verify(&d.0, &target).is_err(), "a file outside the folder fails the finish check");
    }

    #[test]
    fn concurrent_reservations_get_different_files() {
        let d = TempDir::new();
        let dir = d.0.clone();
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let dir = dir.clone();
                std::thread::spawn(move || reserve(&dir, "same.zip", free).unwrap().0)
            })
            .collect();
        let mut got: Vec<PathBuf> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        got.sort();
        got.dedup();
        assert_eq!(got.len(), 8);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 8);
    }

    // WebKit quarantines on its own today; this checks our fallback really writes the flag.
    #[cfg(target_os = "macos")]
    #[test]
    fn quarantine_fallback_sets_the_flag() {
        let d = TempDir::new();
        let f = d.0.join("q.command");
        std::fs::write(&f, "x").unwrap();
        let read = || std::process::Command::new("/usr/bin/xattr").args(["-p", "com.apple.quarantine"]).arg(&f).output().unwrap();
        assert!(!read().status.success(), "starts without the flag");
        assert_eq!(crate::mac::ensure_quarantine(&f), Ok(false), "we set it");
        let out = read();
        // macOS fills the agent name from the app bundle, so a bare test binary leaves it empty.
        assert!(out.status.success() && !out.stdout.trim_ascii().is_empty(), "{out:?}");
        assert_eq!(crate::mac::ensure_quarantine(&f), Ok(true), "already set is left alone");
    }

    // Publishing never replaces a file or follows a symlink in the downloads folder, and the
    // copy path (another disk) gives the same result with quarantine set before the content.
    #[cfg(unix)]
    #[test]
    fn publish_never_clobbers() {
        for link in [true, false] {
            let (staging, dir, outside) = (TempDir::new(), TempDir::new(), TempDir::new());
            std::fs::write(dir.0.join("f.txt"), "theirs").unwrap();
            std::fs::write(outside.0.join("victim"), "keep").unwrap();
            std::os::unix::fs::symlink(outside.0.join("victim"), dir.0.join("f (2).txt")).unwrap();
            let staged = staging.0.join("f.txt");
            std::fs::write(&staged, "ours").unwrap();
            let got = publish(&staged, &dir.0, "f.txt", link).unwrap();
            assert_eq!(got, dir.0.join("f (3).txt"), "link={link}");
            assert_eq!(std::fs::read_to_string(&got).unwrap(), "ours");
            assert_eq!(std::fs::read_to_string(dir.0.join("f.txt")).unwrap(), "theirs");
            assert_eq!(std::fs::read_to_string(outside.0.join("victim")).unwrap(), "keep");
            assert!(!staged.exists(), "staging copy removed (link={link})");
            assert_eq!(verify(&dir.0, &got).unwrap(), 4);
            #[cfg(target_os = "macos")]
            if !link {
                assert_eq!(crate::mac::ensure_quarantine(&got), Ok(true), "copy carries quarantine");
            }
        }
    }

    fn run(url: &str, id: i64) -> Running {
        Running { url: url.into(), id, staged: PathBuf::from(format!("/s/{id}")), name: format!("f{id}"), tab: 0 }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn open_checks_refuse_a_swapped_file_a_symlink_and_a_fifo_without_blocking() {
        let t = TempDir::new();
        let path = t.0.join("f.bin");
        std::fs::write(&path, b"abc").unwrap();
        let f = |identity| Finished { path: path.clone(), bytes: 3, finished_ms: Some(i64::MAX), identity };
        // No quarantine on a test file: the good file stops at the last check.
        assert_eq!(check_finished(&f(identity(&path))).unwrap_err(), "the file lost its macOS safety flag");
        assert!(check_finished(&f(Some((1, 1)))).unwrap_err().contains("replaced"));
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(t.0.join("other"), &path).unwrap();
        assert!(check_finished(&f(None)).unwrap_err().contains("gone"));
        std::fs::remove_file(&path).unwrap();
        let c = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        // SAFETY: a NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert!(check_finished(&f(None)).is_err(), "a FIFO is refused, and the read open does not block");
    }

    #[test]
    fn a_file_is_unchanged_only_with_the_same_size_and_no_later_write() {
        assert!(file_unchanged(29, 29, Some(1_000), Some(1_000)));
        assert!(file_unchanged(29, 29, Some(999), Some(1_000)));
        assert!(!file_unchanged(29, 29, Some(1_001), Some(1_000)), "written after the finish");
        assert!(!file_unchanged(33, 29, Some(999), Some(1_000)), "grown");
        assert!(!file_unchanged(29, 29, None, Some(1_000)), "unknown write time");
        assert!(!file_unchanged(29, 29, Some(999), None), "never finished");
    }

    #[test]
    fn finish_by_id_ends_only_that_download() {
        let mut l = Ledger::default();
        l.begin(run("u", 1));
        l.begin(run("v", 2));
        l.refused("u");
        assert_eq!(l.finish_id(1).map(|r| r.id), Some(1));
        assert_eq!(l.finish_id(1), None, "a second end does nothing");
        assert_eq!(l.ghosts.get("u"), Some(&1), "the ghost waits for its own report");
        assert_eq!(l.finish("v", true).map(|r| r.id), Some(2));
        // An untracked failure report of a running address uses a ghost and never ends the download.
        l.begin(run("w", 3));
        assert!(!l.use_ghost("w"));
        assert!(l.use_ghost("u") && !l.use_ghost("u"));
        assert_eq!(l.running.iter().map(|r| r.id).collect::<Vec<_>>(), vec![3]);
    }

    #[test]
    fn ghost_first_and_real_first() {
        let t0 = Instant::now();
        for real_first in [false, true] {
            let mut l = Ledger::default();
            l.gesture(1, 7, t0);
            assert_eq!(l.admit("u", 7, Some(7), t0, false), Ok(()));
            l.begin(run("u", 1));
            assert_eq!(l.admit("u", 7, Some(7), t0, true), Err(Refusal::SameUrl));
            l.refused("u");
            // Two failure reports (ghost and real) in either order: exactly one ends the real one.
            let a = l.finish("u", false);
            let b = l.finish("u", false);
            assert!(a.is_none() && b == Some(run("u", 1)), "real_first={real_first}");
            assert!(l.running.is_empty() && l.ghosts.is_empty());
        }
        // A ghost never eats a success.
        let mut l = Ledger::default();
        l.begin(run("u", 1));
        l.refused("u");
        assert_eq!(l.finish("u", true), Some(run("u", 1)));
        assert_eq!(l.finish("u", false), None, "the ghost's own report");
        assert!(l.ghosts.is_empty());
    }

    #[test]
    fn ghosts_of_running_urls_are_never_dropped() {
        let mut l = Ledger::default();
        l.begin(run("live", 1));
        for _ in 0..101 {
            l.refused("live");
        }
        assert_eq!(l.ghosts["live"], 101);
        // Other refusals: ghosts of addresses that are not running go first when over the cap.
        for n in 0..50 {
            l.refused(&format!("other{n}"));
        }
        assert_eq!(l.ghosts["live"], 101);
        assert!(l.ghosts.keys().all(|u| u == "live"));
        for _ in 0..101 {
            assert_eq!(l.finish("live", false), None);
        }
        assert_eq!(l.finish("live", false), Some(run("live", 1)));
    }

    #[test]
    fn non_same_url_refusals_leave_a_ghost() {
        let t0 = Instant::now();
        let mut l = Ledger::default();
        assert_eq!(l.admit("a", 1, Some(1), t0, false), Err(Refusal::NoGesture));
        l.refused("a");
        // Later the same address really downloads; the old refusal's report fails first.
        l.gesture(9, 1, t0);
        assert_eq!(l.admit("a", 1, Some(1), t0, false), Ok(()));
        l.begin(run("a", 2));
        assert_eq!(l.finish("a", false), None);
        assert_eq!(l.finish("a", true), Some(run("a", 2)));
    }

    #[test]
    fn credits_are_used_once_cleared_on_commit_and_tab_bound() {
        let t0 = Instant::now();
        let mut l = Ledger::default();
        l.gesture(1, 3, t0);
        l.gesture(1, 3, t0); // the same event twice is one credit
        assert_eq!(l.admit("x", 3, Some(3), t0, false), Ok(()));
        assert_eq!(l.admit("y", 3, Some(3), t0, false), Err(Refusal::NoGesture), "used once");
        l.gesture(2, 3, t0);
        l.committed(3);
        assert_eq!(l.admit("y", 3, Some(3), t0, false), Err(Refusal::NoGesture), "cleared on commit");
        l.gesture(3, 3, t0);
        assert_eq!(l.admit("y", 4, Some(4), t0, false), Err(Refusal::NoGesture), "another tab's click");
        assert_eq!(l.admit("y", 3, Some(4), t0, false), Err(Refusal::Background), "background tab");
        assert_eq!(l.admit("y", 3, None, t0, true), Err(Refusal::Background), "test gesture still needs the active tab");
        assert_eq!(l.admit("y", 3, Some(3), t0 + GESTURE_WINDOW, false), Err(Refusal::NoGesture), "too old");
        assert_eq!(l.admit("y", 3, Some(3), t0 + Duration::from_secs(29), false), Ok(()));
    }

    #[test]
    fn one_credit_per_tab_newest_wins() {
        let t0 = Instant::now();
        let mut l = Ledger::default();
        for n in 0..10 {
            l.gesture(n, 5, t0 + Duration::from_secs(n * 2));
        }
        l.gesture(100, 6, t0);
        assert_eq!(l.credits.iter().filter(|c| c.tab == 5).count(), 1, "ten clicks are one credit");
        // The newest (18 s) is kept, so it is still good at 40 s, when the first would be too old.
        assert_eq!(l.admit("a", 5, Some(5), t0 + Duration::from_secs(40), false), Ok(()));
        assert_eq!(l.admit("b", 5, Some(5), t0 + Duration::from_secs(40), false), Err(Refusal::NoGesture));
        assert_eq!(l.admit("c", 6, Some(6), t0, false), Ok(()), "another tab's credit is its own");
    }

    #[test]
    fn rows_round_trip() {
        let c = crate::db::open(":memory:").unwrap();
        let id = insert(&c, "https://e.test/f", Path::new("/d/f.bin"), 5).unwrap();
        finish_row(&c, id, "done", Path::new("/d/f.bin"), 42, 9, None).unwrap();
        assert_eq!(row_of(&c, id).unwrap(), Some(("/d/f.bin".into(), "done".into())));
        assert_eq!(row_of(&c, id + 100).unwrap(), None);
        let rows = list(&c).unwrap();
        assert_eq!(rows, vec![Download { id, url: "https://e.test/f".into(), name: "f.bin".into(), state: "done".into(), bytes: 42, started_ms: 5, finished_ms: Some(9), risky: false, autoable: false }]);
    }

    #[test]
    fn identity_round_trips_u64_max() {
        let c = crate::db::open(":memory:").unwrap();
        let id = insert(&c, "https://e.test/f", Path::new("/d/f.bin"), 5).unwrap();
        finish_row(&c, id, "done", Path::new("/d/f.bin"), 42, 9, Some((u64::MAX, 1 << 63))).unwrap();
        assert_eq!(stored_identity(&c, id).unwrap(), Some((u64::MAX, 1 << 63)));
    }

    #[test]
    fn done_row_has_identity_in_same_update() {
        let c = crate::db::open(":memory:").unwrap();
        let id = insert(&c, "https://e.test/f", Path::new("/d/f.bin"), 5).unwrap();
        assert_eq!(stored_identity(&c, id).unwrap(), None, "a running row has none");
        finish_row(&c, id, "done", Path::new("/d/f.bin"), 42, 9, Some((7, 8))).unwrap();
        let state: String = c.query_row("SELECT state FROM downloads WHERE id = ?1", [id], |r| r.get(0)).unwrap();
        assert_eq!((state.as_str(), stored_identity(&c, id).unwrap()), ("done", Some((7, 8))));
        // Only a published file has an identity.
        let id2 = insert(&c, "https://e.test/g", Path::new("/d/g.bin"), 5).unwrap();
        finish_row(&c, id2, "failed", Path::new("/d/g.bin"), 0, 9, None).unwrap();
        assert_eq!(stored_identity(&c, id2).unwrap(), None);
    }

    #[test]
    fn null_identity_keeps_old_rules() {
        let c = crate::db::open(":memory:").unwrap();
        let id = insert(&c, "https://e.test/f", Path::new("/d/f.bin"), 5).unwrap();
        c.execute("UPDATE downloads SET state = 'done' WHERE id = ?1", [id]).unwrap(); // a row from before the migration
        assert_eq!(stored_identity(&c, id).unwrap(), None);
        assert_eq!(ident_of(Some(1), None), Some(NO_ID), "half an identity is damage, refused");
        assert_eq!(ident_of(None, Some(1)), Some(NO_ID));
    }

    #[cfg(unix)]
    #[test]
    fn capture_failure_row_is_refused_and_not_old() {
        let c = crate::db::open(":memory:").unwrap();
        let id = insert(&c, "https://e.test/f", Path::new("/d/f.bin"), 5).unwrap();
        finish_row(&c, id, "done", Path::new("/d/f.bin"), 42, 9, None).unwrap();
        let stored = stored_identity(&c, id).unwrap();
        assert_eq!(stored, Some(NO_ID), "done with no id records the failure, not NULL");
        let t = TempDir::new();
        let path = t.0.join("f.bin");
        std::fs::write(&path, b"abc").unwrap();
        let f = Finished { path: path.clone(), bytes: 3, finished_ms: Some(i64::MAX), identity: stored };
        assert!(check_finished_with(&f, false).unwrap_err().contains("no recorded file id"));
        let r = finish_row(&c, id, "recovered", Path::new("/d/f.bin"), 42, 9, None).unwrap();
        assert_eq!((r, stored_identity(&c, id).unwrap()), (1, Some(NO_ID)));
    }

    #[cfg(unix)]
    #[test]
    fn publish_identity_comes_from_the_handle() {
        use std::os::unix::fs::MetadataExt;
        for link in [true, false] {
            let t = TempDir::new();
            let (dir, staging) = (t.0.join("d"), t.0.join("s"));
            std::fs::create_dir(&dir).unwrap();
            std::fs::create_dir(&staging).unwrap();
            let staged = staging.join("x");
            std::fs::write(&staged, b"abc").unwrap();
            let staged_ino = std::fs::metadata(&staged).unwrap().ino();
            let (path, id) = publish_with_id(&staged, &dir, "f.txt", link).unwrap();
            let m = std::fs::symlink_metadata(&path).unwrap();
            assert_eq!(id, id_of(&m), "link {link}");
            assert!(id.is_some());
            // A hard link is the staged inode; a copy is a new file.
            assert_eq!(m.ino() == staged_ino, link);
        }
    }

    #[cfg(unix)]
    #[test]
    fn stored_identity_checks_match_differ_missing_and_old_row() {
        let t = TempDir::new();
        let path = t.0.join("f.bin");
        std::fs::write(&path, b"abc").unwrap();
        let f = |identity| Finished { path: path.clone(), bytes: 3, finished_ms: Some(i64::MAX), identity };
        let here = identity(&path).unwrap();
        // No quarantine check here (the flag is not on a test file).
        assert!(check_finished_with(&f(Some(here)), false).is_ok(), "matching id");
        assert!(check_finished_with(&f(Some((here.0 + 1, here.1))), false).unwrap_err().contains("replaced"), "different inode");
        assert!(check_finished_with(&f(Some((here.0, here.1 + 1))), false).unwrap_err().contains("replaced"), "different birth time");
        assert!(check_finished_with(&f(ident_of(Some(here.0 as i64), None)), false).unwrap_err().contains("no recorded file id"), "half NULL row");
        assert!(check_finished_with(&f(None), false).is_ok(), "old row, no id");
        std::fs::remove_file(&path).unwrap();
        assert!(check_finished_with(&f(Some(here)), false).unwrap_err().contains("gone"), "missing file");
        assert!(check_finished_with(&f(None), false).unwrap_err().contains("gone"), "missing file, old row");
    }
}

/// Schema step 8 (see db.rs MIGRATIONS): the disk identity of a finished file. Additive; old rows keep NULL.
pub const MIGRATION: &str = "ALTER TABLE downloads ADD COLUMN file_ino INTEGER; ALTER TABLE downloads ADD COLUMN file_birth INTEGER;";
