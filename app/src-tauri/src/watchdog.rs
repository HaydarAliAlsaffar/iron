// The YouTube watchdog's decisions (plan step 14). The page's script only reports a stall; the page
// controls that report, so it can fake one. So nothing happens on a report except showing a bar.
// Blocking goes off for one load only when the user clicks the bar's button (`watchdog_reload`).
//
// Rules, kept here with no WebKit in them so they have unit tests:
// - A stall counts only for the video id in the tab's committed address (`v=`). Any other id is ignored.
// - One bar per video id per tab. Dismiss, or the reload, uses it up.
// - A reload needs a pending stall for the tab and the same video id still in its address.
// - Any commit in the tab drops the pending stall (the page it was about is gone).
use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex, MutexGuard, OnceLock};
use tauri::AppHandle;

/// Video ids remembered per tab (one bar each). A page cannot grow this without bound.
const SEEN_CAP: usize = 64;

#[derive(Default)]
struct TabState {
    /// The video the bar is showing for, if any.
    pending: Option<String>,
    /// Videos that already had their bar in this tab.
    seen: HashSet<String>,
}

static STATE: LazyLock<Mutex<HashMap<String, TabState>>> = LazyLock::new(Mutex::default);
/// Every bar event sent, as (tab, video) (selftest).
#[cfg(feature = "selftest")]
pub static BARS: Mutex<Vec<(u32, String)>> = Mutex::new(Vec::new());
static APP: OnceLock<AppHandle> = OnceLock::new();

fn lock() -> MutexGuard<'static, HashMap<String, TabState>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn init(app: &AppHandle) {
    let _ = APP.set(app.clone());
}

fn label(tab: u32) -> String {
    format!("tab-{tab}")
}

/// The video id in a watch address (`v=`), if it is a plain id.
pub fn video_of(url: &str) -> Option<String> {
    let u = tauri::Url::parse(url).ok()?;
    let (_, v) = u.query_pairs().find(|(k, _)| k == "v")?;
    let ok = (1..=64).contains(&v.len()) && v.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-');
    ok.then(|| v.into_owned())
}

impl TabState {
    /// A stall report for `video`; `current` is the video in the tab's address. True: show the bar.
    fn on_stall(&mut self, current: Option<&str>, video: &str) -> bool {
        if current != Some(video) || self.seen.contains(video) {
            return false;
        }
        if self.seen.len() >= SEEN_CAP {
            self.seen.clear();
        }
        self.seen.insert(video.to_string());
        self.pending = Some(video.to_string());
        true
    }

    /// The user clicked: the pending stall is used up if it is for the video still in the address.
    fn take(&mut self, current: Option<&str>) -> Result<(), String> {
        match (&self.pending, current) {
            (Some(p), Some(c)) if p == c => {
                self.pending = None;
                Ok(())
            }
            _ => Err("no stalled video on this page".into()),
        }
    }
}

/// An accepted stall report from tab `label` (main thread, from the bridge).
pub fn stall(label: &str, video: &str) {
    let (Some(app), Some(tab)) = (APP.get(), label.strip_prefix("tab-").and_then(|s| s.parse::<u32>().ok())) else { return };
    let current = crate::tabs::url_of(app, tab).and_then(|u| video_of(&u));
    if !lock().entry(label.to_string()).or_default().on_stall(current.as_deref(), video) {
        return;
    }
    #[cfg(feature = "selftest")]
    BARS.lock().unwrap_or_else(|e| e.into_inner()).push((tab, video.to_string()));
    // The bar shows in the chrome of the window the tab is in.
    if let Some(slot) = crate::tabs::win_of(app, tab) {
        crate::ipc_guard::emit_win(app, slot, "watchdog-stall", serde_json::json!({ "tab": tab, "video": video }));
    }
    crate::tabs::changed(app);
}

/// The video with a bar waiting in this tab (the tab snapshot shows it, so a tab that becomes
/// active shows its bar). A page that moved on to another video by itself (pushState) loses it.
pub fn pending(app: &AppHandle, tab: u32) -> Option<String> {
    let p = lock().get(&label(tab)).and_then(|t| t.pending.clone())?;
    if crate::tabs::url_of(app, tab).and_then(|u| video_of(&u)).as_deref() == Some(p.as_str()) {
        return Some(p);
    }
    if let Some(t) = lock().get_mut(&label(tab)) {
        t.pending = None;
    }
    None
}

/// The tab committed a page: the stall was about the old one. (The commit pushes the tab list itself.)
pub fn committed(label: &str) {
    if let Some(t) = lock().get_mut(label) {
        t.pending = None;
    }
}

pub fn forget(label: &str) {
    lock().remove(label);
}

fn take(app: &AppHandle, tab: u32) -> Result<(), String> {
    let current = crate::tabs::url_of(app, tab).and_then(|u| video_of(&u));
    let r = lock().get_mut(&label(tab)).ok_or_else(|| "no stalled video on this page".to_string())?.take(current.as_deref());
    crate::tabs::changed(app);
    r
}

/// "Reload without blocking": reload the tab once with the lists and scripts off for that load.
pub fn reload(app: &AppHandle, tab: u32) -> Result<(), String> {
    take(app, tab)?;
    crate::shield::reload_unblocked(app, tab)
}

/// "Not now": hide the bar for this video.
pub fn dismiss(app: &AppHandle, tab: u32) -> Result<(), String> {
    take(app, tab)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_id_comes_from_v() {
        assert_eq!(video_of("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=5").as_deref(), Some("dQw4w9WgXcQ"));
        assert_eq!(video_of("https://www.youtube.com/watch?list=x&v=a_b-1").as_deref(), Some("a_b-1"));
        for bad in ["https://www.youtube.com/", "https://www.youtube.com/watch?v=", "https://www.youtube.com/watch?v=a%20b", "https://www.youtube.com/watch?v=<x>", "junk"] {
            assert_eq!(video_of(bad), None, "{bad}");
        }
        assert_eq!(video_of(&format!("https://y.com/watch?v={}", "a".repeat(65))), None);
    }

    #[test]
    fn only_the_current_video_gets_a_bar() {
        let mut t = TabState::default();
        assert!(!t.on_stall(Some("aaa"), "bbb"), "another video");
        assert!(!t.on_stall(None, "aaa"), "no video in the address");
        assert!(t.pending.is_none());
        assert!(t.on_stall(Some("aaa"), "aaa"));
        assert_eq!(t.pending.as_deref(), Some("aaa"));
    }

    #[test]
    fn one_bar_per_video() {
        let mut t = TabState::default();
        assert!(t.on_stall(Some("aaa"), "aaa"));
        assert!(!t.on_stall(Some("aaa"), "aaa"), "a second report while the bar shows");
        assert!(t.take(Some("aaa")).is_ok());
        assert!(!t.on_stall(Some("aaa"), "aaa"), "after dismiss or reload");
        assert!(t.on_stall(Some("bbb"), "bbb"), "another video has its own bar");
    }

    #[test]
    fn reload_needs_a_pending_stall_for_the_current_video() {
        let mut t = TabState::default();
        assert!(t.take(Some("aaa")).is_err(), "nothing pending");
        t.on_stall(Some("aaa"), "aaa");
        assert!(t.take(Some("bbb")).is_err(), "the address moved to another video");
        assert!(t.take(None).is_err());
        assert!(t.take(Some("aaa")).is_ok());
        assert!(t.take(Some("aaa")).is_err(), "only once");
    }

    #[test]
    fn seen_list_is_capped() {
        let mut t = TabState::default();
        for i in 0..SEEN_CAP * 3 {
            let v = format!("v{i}");
            assert!(t.on_stall(Some(&v), &v));
        }
        assert!(t.seen.len() <= SEEN_CAP);
    }
}
