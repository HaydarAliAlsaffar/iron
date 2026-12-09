// Standard Mac window behaviour (Phase 8 window item): the title-bar double-click action from System
// Settings, and the window frame that comes back at the next start.
use objc2_app_kit::NSWindow;
use objc2_foundation::{ns_string, NSUserDefaults};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::Arc;
use std::sync::Mutex;
use tauri::{AppHandle, Manager};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Zoom,
    Minimize,
    Nothing,
}

/// System Settings > Desktop & Dock > "Double-click a window's title bar to". The new setting is the
/// text AppleActionOnDoubleClick (Maximize, Minimize, None); the old one is the yes/no
/// AppleMiniaturizeOnDoubleClick, used only when the text is missing. Nothing set means Zoom.
/// Anything unknown does nothing (fail safe).
pub fn decide(action: Option<&str>, miniaturize: Option<bool>) -> Action {
    match (action, miniaturize) {
        (Some("Maximize"), _) => Action::Zoom,
        (Some("Minimize"), _) => Action::Minimize,
        (Some(_), _) => Action::Nothing,
        (None, Some(true)) => Action::Minimize,
        (None, _) => Action::Zoom,
    }
}

/// 0 = read the user default. A selftest sets 1 to 3 so a hidden run never minimizes a window.
static TEST_ACTION: AtomicU8 = AtomicU8::new(0);
/// How many double-clicks reached `title_double_click` (the selftest reads it).
pub static CLICKS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

pub fn force_action(a: Option<Action>) {
    TEST_ACTION.store(a.map_or(0, |a| a as u8 + 1), Ordering::SeqCst);
}

pub fn read_action() -> Action {
    match TEST_ACTION.load(Ordering::SeqCst) {
        1 => return Action::Zoom,
        2 => return Action::Minimize,
        3 => return Action::Nothing,
        _ => {}
    }
    let d = NSUserDefaults::standardUserDefaults();
    let text = d.stringForKey(ns_string!("AppleActionOnDoubleClick")).map(|s| s.to_string());
    let mini = d.objectForKey(ns_string!("AppleMiniaturizeOnDoubleClick")).map(|_| d.boolForKey(ns_string!("AppleMiniaturizeOnDoubleClick")));
    decide(text.as_deref(), mini)
}

/// Run the action on window `slot` (the one whose title bar was double-clicked). Main thread only. The system's own zoom and minimize, so the
/// window animates and the green button state is right.
pub fn apply(app: &AppHandle, slot: u8, a: Action) {
    let Some(win) = crate::wins::window(app, slot) else { return };
    let Ok(p) = win.ns_window() else { return };
    // SAFETY: the pointer is the live NSWindow of the main window, and we are on the main thread.
    let w = unsafe { &*(p as *const NSWindow) };
    match a {
        Action::Zoom => w.performZoom(None),
        Action::Minimize => w.performMiniaturize(None),
        Action::Nothing => {}
    }
}

// ---- Closing the last window ----
// Safari's way: the red button hides the window and Iron keeps running with its menu bar. A Dock click,
// File > New Window, New Tab, Reopen Closed Tab or a link from another app shows it again.

/// False in test runs: nothing is shown or focused, and no frame is saved.
pub static REAL: AtomicBool = AtomicBool::new(false);

/// Selftest negative controls (IRON_WINDOW_CONTROL): killtabs, noshow, nolinkshow, nocancel, showignore.
#[cfg(feature = "selftest")]
pub fn control(name: &str) -> bool {
    std::env::var("IRON_WINDOW_CONTROL").is_ok_and(|v| v.split(',').any(|x| x == name))
}
#[cfg(not(feature = "selftest"))]
pub fn control(_: &str) -> bool {
    false
}

/// The window is hidden by a close (the selftest reads it: a hidden test window is never visible anyway).
/// Main thread only, like `GEN`.
pub static HIDDEN: AtomicBool = AtomicBool::new(false);
/// One number for the window's show and hide. MAIN THREAD ONLY (read and written there, never by a
/// worker): a close takes a new one when the request arrives; a show takes a newer one in the same main
/// thread step that shows the window; the hide checks it and hides in one main thread step.
static GEN: AtomicU64 = AtomicU64::new(0);
/// Selftest only: wait this long before a hide, so a test can put a show in the gap.
static HOLD_HIDE_MS: AtomicU64 = AtomicU64::new(0);
/// Selftest only: the next show fails.
static FAIL_SHOW: AtomicBool = AtomicBool::new(false);

#[cfg(feature = "selftest")]
pub fn hold_hide_for_test(ms: u64) {
    HOLD_HIDE_MS.store(ms, Ordering::SeqCst);
}
#[cfg(feature = "selftest")]
pub fn fail_next_show_for_test() {
    FAIL_SHOW.store(true, Ordering::SeqCst);
}

/// The notification observer's token, kept to remove it. Only touched on the main thread.
struct Token(Mutex<Option<objc2::rc::Retained<objc2::runtime::AnyObject>>>);
// SAFETY: the token is only stored, taken and removed on the main thread (see `Closing::unobserve`).
unsafe impl Send for Token {}
unsafe impl Sync for Token {}

/// What a close waits for before it hides: media paused in every tab (a 300 ms cap), and, if the window
/// was full screen, the real end of the exit (NSWindowDidExitFullScreenNotification).
struct Closing {
    app: AppHandle,
    gen: u64,
    left: AtomicUsize,
    media_left: AtomicUsize,
    media: AtomicBool,
    fs: AtomicBool,
    token: Token,
}

impl Closing {
    fn tick(&self) {
        if self.left.fetch_sub(1, Ordering::SeqCst) == 1 {
            let (app, gen) = (self.app.clone(), self.gen);
            let hold = HOLD_HIDE_MS.load(Ordering::SeqCst);
            std::thread::spawn(move || {
                if hold > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(hold));
                }
                let a = app.clone();
                let _ = app.run_on_main_thread(move || hide_if_current(&a, gen));
            });
        }
    }
    fn media_done(&self) {
        if !self.media.swap(true, Ordering::SeqCst) {
            self.tick();
        }
    }
    fn media_one_done(&self) {
        if self.media_left.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.media_done();
        }
    }
    fn fs_done(&self) {
        if !self.fs.swap(true, Ordering::SeqCst) {
            self.tick();
        }
    }
    /// Main thread: take the observer away (after it fired, or after the wait ran out).
    fn unobserve(&self) {
        use objc2::msg_send;
        use objc2::rc::Retained;
        use objc2::runtime::{AnyClass, AnyObject};
        let Some(tok) = self.token.0.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
        // SAFETY: documented Foundation call with the token addObserverForName returned.
        unsafe {
            if let Some(cls) = AnyClass::get(c"NSNotificationCenter") {
                let nc: Retained<AnyObject> = msg_send![cls, defaultCenter];
                let _: () = msg_send![&*nc, removeObserver: &*tok];
            }
        }
    }
}

/// Selftest control: close every tab view behind the tab list's back. It goes through `close_view` like
/// every other close, so no sound observer is left on a dead view.
pub fn kill_tabs(app: &AppHandle) {
    for (k, w) in app.webviews() {
        if k.starts_with("tab-") {
            let _ = crate::tabs::close_view(&w);
        }
    }
}

/// The close request (red button, Cmd+Shift+W) of the LAST open window `slot`, on the main thread (with
/// more windows open, wins::close closes it for good). Safari's way: the window only hides.
/// Tabs and pages stay, so the normal session saves keep the real tabs. Playing media is paused first
/// (all frames, WebKit's own call). A full-screen window hides only after macOS finished leaving full
/// screen; if that never happens the window is left as it is. A show that comes meanwhile cancels the hide.
pub fn close_window(app: &AppHandle, slot: u8) {
    if control("killtabs") {
        kill_tabs(app);
    }
    let Some(win) = crate::wins::window(app, slot) else { return };
    let full = win.is_fullscreen().unwrap_or(false);
    let tabs: Vec<_> = app.webviews().into_iter().filter(|(k, _)| k.starts_with("tab-")).map(|(_, w)| w).collect();
    let c = Arc::new(Closing {
        app: app.clone(),
        gen: GEN.fetch_add(1, Ordering::SeqCst) + 1,
        left: AtomicUsize::new(if full { 2 } else { 1 }),
        media_left: AtomicUsize::new(tabs.len()),
        media: AtomicBool::new(false),
        fs: AtomicBool::new(!full),
        token: Token(Mutex::new(None)),
    });
    if full {
        observe_exit_fullscreen(&win, &c);
        if win.set_fullscreen(false).is_err() {
            crate::crumbs::note("window", "leaving full screen failed, the window stays");
            c.unobserve();
        } else {
            let (c2, a) = (c.clone(), app.clone());
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(10));
                // No notification in 10 s: do not hide, leave the window as it is.
                let _ = a.run_on_main_thread(move || {
                    if !c2.fs.load(Ordering::SeqCst) {
                        crate::crumbs::note("window", "full screen exit did not finish, the window stays");
                        c2.unobserve();
                    }
                });
            });
        }
    }
    if tabs.is_empty() {
        c.media_done();
    }
    for w in tabs {
        let c1 = c.clone();
        // An error here leaves this tab pending: the 300 ms cap below ends the wait.
        let _ = w.with_webview(move |pw| pause_all(pw.inner(), c1));
    }
    let c3 = c.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(300));
        c3.media_done();
    });
}

/// WebKit pauses all media in all frames of this tab, then calls back on the main thread.
fn pause_all(ptr: *mut std::ffi::c_void, c: Arc<Closing>) {
    use objc2_web_kit::WKWebView;
    // SAFETY: `ptr` is the tab's WKWebView, given by `with_webview` on the main thread and alive for the
    // call; the block is copied by WebKit and holds only an Arc.
    let Some(wk) = (unsafe { ptr.cast::<WKWebView>().as_ref() }) else { return };
    let c1 = c.clone();
    let done = block2::RcBlock::new(move || c1.media_one_done());
    unsafe { wk.pauseAllMediaPlaybackWithCompletionHandler(Some(&done)) };
}

/// Tell `c` when this window finished leaving full screen, once; then the observer is removed.
fn observe_exit_fullscreen(win: &tauri::Window, c: &Arc<Closing>) {
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_foundation::NSString;
    let Ok(p) = win.ns_window() else { return };
    let c1 = c.clone();
    let block = block2::RcBlock::new(move |_n: *mut AnyObject| {
        c1.fs_done();
        c1.unobserve();
    });
    // SAFETY: documented Foundation calls. `p` is the live NSWindow (main thread); the center copies the
    // block and the token it returns is kept in `c` and removed on the main thread.
    unsafe {
        let Some(cls) = AnyClass::get(c"NSNotificationCenter") else { return };
        let nc: Retained<AnyObject> = msg_send![cls, defaultCenter];
        let name = NSString::from_str("NSWindowDidExitFullScreenNotification");
        let nil: *const AnyObject = std::ptr::null();
        let tok: Retained<AnyObject> = msg_send![&*nc, addObserverForName: &*name, object: p as *mut AnyObject, queue: nil, usingBlock: &*block];
        *c.token.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(tok);
    }
}

/// Main thread: hide, unless a later show took a newer generation. The check and the hide are one step.
fn hide_if_current(app: &AppHandle, gen: u64) {
    if GEN.load(Ordering::SeqCst) != gen {
        return;
    }
    HIDDEN.store(true, Ordering::SeqCst);
    // The last window is the front one (wins::close moves KEY to an open window).
    if let Some(w) = crate::wins::key_window(app) {
        let _ = w.hide();
    }
}

/// Main thread: take a newer generation and show the window, in one step. The result is the real one.
fn show_on_main(app: &AppHandle) -> Result<(), String> {
    if control("noshow") {
        return Ok(());
    }
    if !control("nocancel") {
        GEN.fetch_add(1, Ordering::SeqCst);
    }
    if FAIL_SHOW.swap(false, Ordering::SeqCst) {
        return Err("the window could not be shown".into());
    }
    let w = crate::wins::key_window(app).ok_or("there is no window")?;
    HIDDEN.store(false, Ordering::SeqCst);
    if REAL.load(Ordering::SeqCst) {
        w.unminimize().map_err(|e| e.to_string())?;
        w.show().map_err(|e| e.to_string())?;
        w.set_focus().map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Show the window again and wait for the answer, so the caller's tab action comes after it. Works from
/// any thread (on the main thread it runs at once). Err (no window, a failed call, queue failure, or no
/// answer in 5 s): the caller must not run its action. A fixed-text crumb is left.
pub fn show(app: &AppHandle) -> Result<(), String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let a = app.clone();
    let r = match app.run_on_main_thread(move || {
        let _ = tx.send(show_on_main(&a));
    }) {
        Ok(()) => rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap_or_else(|_| Err("no answer".into())),
        Err(_) => Err("queue failed".into()),
    };
    if r.is_err() {
        crate::crumbs::note("window", "show failed");
    }
    r
}

/// The Dock icon was clicked (runs on the main thread already: shows right here).
pub fn reopen(app: &AppHandle) {
    if show_on_main(app).is_err() {
        crate::crumbs::note("window", "show failed");
    }
}

// ---- Window frame ----

/// A rectangle in physical pixels.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Frame {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

impl Frame {
    fn overlap(&self, o: &Frame) -> i64 {
        let w = (self.x as i64 + self.w as i64).min(o.x as i64 + o.w as i64) - (self.x as i64).max(o.x as i64);
        let h = (self.y as i64 + self.h as i64).min(o.y as i64 + o.h as i64) - (self.y as i64).max(o.y as i64);
        if w > 0 && h > 0 { w * h } else { 0 }
    }
}

/// Put a saved frame on a screen that exists now: the screen it overlaps most (the first screen if it
/// overlaps none), shrunk to fit and moved inside. Returns the frame and the index of that screen.
/// `None` when there is no screen at all (the caller keeps its default size).
pub fn fit(f: Frame, screens: &[Frame], min: (u32, u32)) -> Option<(Frame, usize)> {
    let (i, s) = screens.iter().enumerate().filter(|(_, s)| s.w > 0 && s.h > 0).max_by_key(|(i, s)| (f.overlap(s), -(*i as i64)))?;
    let w = f.w.clamp(min.0.min(s.w), s.w);
    let h = f.h.clamp(min.1.min(s.h), s.h);
    let x = (f.x as i64).clamp(s.x as i64, s.x as i64 + (s.w - w) as i64) as i32;
    let y = (f.y as i64).clamp(s.y as i64, s.y as i64 + (s.h - h) as i64) as i32;
    Some((Frame { x, y, w, h }, i))
}

const FILE: &str = "window.json";
const MAX_FILE: u64 = 1024;
/// The newest frame seen by `note`, written at a clean quit by `save`.
static LAST: Mutex<Option<Frame>> = Mutex::new(None);

pub fn load(dir: &Path) -> Option<Frame> {
    let p = dir.join(FILE);
    if std::fs::metadata(&p).ok()?.len() > MAX_FILE {
        return None;
    }
    serde_json::from_slice(&std::fs::read(p).ok()?).ok()
}

pub fn write(dir: &Path, f: Frame) -> std::io::Result<()> {
    let tmp = dir.join("window.json.tmp");
    std::fs::write(&tmp, serde_json::to_vec(&f)?)?;
    std::fs::rename(tmp, dir.join(FILE))
}

/// Remember the frame (cheap: two reads, no disk). Not while full screen or zoomed: the next start
/// should come back at the size Ali chose, not at the full-screen size.
/// Only the front window's frame is kept (a restart folds windows into one).
pub fn note(app: &AppHandle) {
    let Some(win) = crate::wins::key_window(app) else { return };
    if win.is_fullscreen().unwrap_or(true) || win.is_maximized().unwrap_or(true) || win.is_minimized().unwrap_or(true) {
        return;
    }
    if let (Ok(p), Ok(s)) = (win.outer_position(), win.inner_size()) {
        *LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some(Frame { x: p.x, y: p.y, w: s.width, h: s.height });
    }
}

/// At a clean quit. A failure only means the next start uses the default size.
pub fn save(dir: &Path) {
    if let Some(f) = *LAST.lock().unwrap_or_else(|e| e.into_inner()) {
        let _ = write(dir, f);
    }
}

/// The saved frame, fitted to the screens now connected, as logical position and size for the builder.
pub fn restore(app: &AppHandle, dir: &Path) -> Option<((f64, f64), (f64, f64))> {
    let saved = load(dir)?;
    let mons = app.available_monitors().ok()?;
    let areas: Vec<Frame> = mons.iter().map(|m| {
        let a = m.work_area();
        Frame { x: a.position.x, y: a.position.y, w: a.size.width, h: a.size.height }
    }).collect();
    let scale = |i: usize| mons[i].scale_factor();
    let (f, i) = fit(saved, &areas, ((640.0 * scale(0)) as u32, (400.0 * scale(0)) as u32))?;
    let k = scale(i);
    Some((((f.x as f64) / k, (f.y as f64) / k), ((f.w as f64) / k, (f.h as f64) / k)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn double_click_setting() {
        assert_eq!(decide(None, None), Action::Zoom);
        assert_eq!(decide(Some("Maximize"), None), Action::Zoom);
        assert_eq!(decide(Some("Minimize"), None), Action::Minimize);
        assert_eq!(decide(Some("None"), None), Action::Nothing);
        assert_eq!(decide(Some("Fullscreen"), None), Action::Nothing);
        assert_eq!(decide(Some("Maximize"), Some(true)), Action::Zoom); // the text wins
        assert_eq!(decide(None, Some(true)), Action::Minimize);
        assert_eq!(decide(None, Some(false)), Action::Zoom);
    }

    const A: Frame = Frame { x: 0, y: 0, w: 2000, h: 1200 };
    const B: Frame = Frame { x: 2000, y: 0, w: 1000, h: 800 };

    #[test]
    fn frame_stays_when_it_fits() {
        let f = Frame { x: 100, y: 50, w: 1200, h: 800 };
        assert_eq!(fit(f, &[A], (640, 400)), Some((f, 0)));
    }

    #[test]
    fn frame_on_a_gone_screen_comes_back() {
        // Saved on screen B, only A is connected now.
        let f = Frame { x: 2300, y: 100, w: 600, h: 500 };
        let (g, i) = fit(f, &[A], (640, 400)).unwrap();
        assert_eq!(i, 0);
        assert!(g.x >= 0 && g.x + g.w as i32 <= 2000 && g.y >= 0 && g.y + g.h as i32 <= 1200);
        assert!(g.w >= 640 && g.h >= 400);
    }

    #[test]
    fn too_big_and_off_screen_frames_shrink_and_move() {
        let f = Frame { x: -500, y: -300, w: 9000, h: 9000 };
        assert_eq!(fit(f, &[A], (640, 400)), Some((A, 0)));
        let f = Frame { x: i32::MAX, y: i32::MIN, w: 800, h: 600 };
        let (g, _) = fit(f, &[A], (640, 400)).unwrap();
        assert_eq!(g, Frame { x: 1200, y: 0, w: 800, h: 600 });
    }

    #[test]
    fn most_overlap_wins_and_no_screen_is_none() {
        let f = Frame { x: 1900, y: 0, w: 900, h: 600 }; // 100 on A, 800 on B
        assert_eq!(fit(f, &[A, B], (640, 400)).unwrap().1, 1);
        assert_eq!(fit(f, &[], (640, 400)), None);
    }

    #[test]
    fn file_round_trip_and_garbage() {
        let d = std::env::temp_dir().join(format!("iron-window-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        assert_eq!(load(&d), None);
        let f = Frame { x: -10, y: 20, w: 1000, h: 700 };
        write(&d, f).unwrap();
        assert_eq!(load(&d), Some(f));
        std::fs::write(d.join(FILE), "{\"x\":\"a\"}").unwrap();
        assert_eq!(load(&d), None);
        std::fs::write(d.join(FILE), vec![b' '; 2000]).unwrap();
        assert_eq!(load(&d), None);
        let _ = std::fs::remove_dir_all(&d);
    }
}
