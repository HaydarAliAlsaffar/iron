// Standard Mac window behaviour (Phase 8 window item): the title-bar double-click action from System
// Settings, and the window frame that comes back at the next start.
use objc2_app_kit::NSWindow;
use objc2_foundation::{ns_string, NSUserDefaults};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::atomic::{AtomicU8, Ordering};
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

/// Run the action on the main window. Main thread only. The system's own zoom and minimize, so the
/// window animates and the green button state is right.
pub fn apply(app: &AppHandle, a: Action) {
    let Some(win) = app.get_window("main") else { return };
    let Ok(p) = win.ns_window() else { return };
    // SAFETY: the pointer is the live NSWindow of the main window, and we are on the main thread.
    let w = unsafe { &*(p as *const NSWindow) };
    match a {
        Action::Zoom => w.performZoom(None),
        Action::Minimize => w.performMiniaturize(None),
        Action::Nothing => {}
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
pub fn note(app: &AppHandle) {
    let Some(win) = app.get_window("main") else { return };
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
