// The rule log: what Iron did on each tab's page, as far as Rust itself knows. Entries come only from
// our own code (shield.rs: scriptlets and hide rules installed for a frame; mac/channel.rs: a
// watchdog stall). Page messages never write text here. We say "applied", never "blocked": blocked
// requests are not known (step 16). Logging is one small push into a capped queue.
use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard, OnceLock};
use std::time::Duration;
use tauri::AppHandle;

/// Entries kept per tab. The oldest is dropped first.
pub const CAP: usize = 200;
/// Main-frame entries made before the page commits (see `record_pending`).
const PENDING_CAP: usize = 32;

#[derive(Clone, Copy, PartialEq, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Scriptlet,
    Hide,
    Watchdog,
}

#[derive(Clone, Serialize, Debug)]
pub struct Entry {
    pub id: u64,
    pub kind: Kind,
    /// The frame's host, known to Rust (empty for the watchdog).
    pub host: String,
    pub detail: String,
    /// Can "Allow on this site" be offered for this entry?
    pub can_allow: bool,
}

#[derive(Default)]
struct TabLog {
    entries: VecDeque<Entry>,
    pending: Vec<(Kind, String, String)>,
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static LOG: LazyLock<Mutex<HashMap<String, TabLog>>> = LazyLock::new(Mutex::default);

fn lock() -> MutexGuard<'static, HashMap<String, TabLog>> {
    LOG.lock().unwrap_or_else(|e| e.into_inner())
}

impl TabLog {
    fn push(&mut self, kind: Kind, host: &str, detail: &str, can_allow: bool) -> bool {
        if self.entries.iter().any(|e| e.kind == kind && e.host == host && e.detail == detail) {
            return false;
        }
        if self.entries.len() >= CAP {
            self.entries.pop_front();
        }
        let can_allow = can_allow && kind != Kind::Watchdog && !host.is_empty();
        self.entries.push_back(Entry { id: NEXT_ID.fetch_add(1, Ordering::Relaxed), kind, host: host.to_string(), detail: detail.to_string(), can_allow });
        true
    }

    /// A new page: forget the old one's entries, keep the pending ones made for this page's own host.
    fn commit(&mut self, host: Option<&str>) {
        self.entries.clear();
        for (kind, h, detail) in std::mem::take(&mut self.pending) {
            if Some(h.as_str()) == host {
                self.push(kind, &h, &detail, true);
            }
        }
    }
}

/// Add an entry for a frame of the page the tab shows now. Same entry twice is kept once.
/// `can_allow`: the host is the page's own (the log offers "Allow on this site" only then).
pub fn record(label: &str, kind: Kind, host: &str, detail: &str, can_allow: bool) {
    if lock().entry(label.to_string()).or_default().push(kind, host, detail, can_allow) {
        changed();
    }
}

/// A main-frame entry. `on_navigation` runs before the page commits, and the commit clears the log,
/// so these wait here and are kept at commit only if their host is the page's host.
pub fn record_pending(label: &str, kind: Kind, host: &str, detail: &str) {
    let mut g = lock();
    let t = g.entry(label.to_string()).or_default();
    if t.pending.len() >= PENDING_CAP {
        t.pending.remove(0);
    }
    t.pending.push((kind, host.to_string(), detail.to_string()));
}

/// The tab committed a new page (`host` is its host, if it has one).
pub fn committed(label: &str, host: Option<&str>) {
    lock().entry(label.to_string()).or_default().commit(host);
    changed();
}

/// The tab closed.
pub fn forget(label: &str) {
    lock().remove(label);
}

fn label(tab: u32) -> String {
    format!("tab-{tab}")
}

/// The entries of a tab, oldest first.
pub fn list(tab: u32) -> Vec<Entry> {
    WATCH.store(true, Ordering::Relaxed);
    lock().get(&label(tab)).map(|t| t.entries.iter().cloned().collect()).unwrap_or_default()
}

/// Is `entry` of `tab` one that can be allowed? (Our own record decides, never the caller.)
pub fn can_allow(tab: u32, entry: u64) -> bool {
    lock().get(&label(tab)).is_some_and(|t| t.entries.iter().any(|e| e.id == entry && e.can_allow))
}

// Events. The chrome gets "rulelog-changed" at most every 250 ms, and only once a panel has asked
// for the log (before that, logging does nothing but the push).
static APP: OnceLock<AppHandle> = OnceLock::new();
static WATCH: AtomicBool = AtomicBool::new(false);
static SCHEDULED: AtomicBool = AtomicBool::new(false);

pub fn init(app: &AppHandle) {
    let _ = APP.set(app.clone());
}

fn changed() {
    if !WATCH.load(Ordering::Relaxed) || SCHEDULED.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_millis(250));
        SCHEDULED.store(false, Ordering::SeqCst);
        if let Some(app) = APP.get() {
            crate::ipc_guard::emit_ui(app, "rulelog-changed", ());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cap_drops_the_oldest() {
        let mut t = TabLog::default();
        for i in 0..CAP + 25 {
            assert!(t.push(Kind::Hide, "a.com", &format!("{i} rules"), true));
        }
        assert_eq!(t.entries.len(), CAP);
        assert_eq!(t.entries.front().unwrap().detail, "25 rules");
        assert_eq!(t.entries.back().unwrap().detail, format!("{} rules", CAP + 24));
    }

    #[test]
    fn same_entry_is_kept_once() {
        let mut t = TabLog::default();
        assert!(t.push(Kind::Scriptlet, "a.com", "x", true));
        assert!(!t.push(Kind::Scriptlet, "a.com", "x", true));
        assert!(t.push(Kind::Scriptlet, "b.com", "x", true));
        assert!(t.push(Kind::Hide, "a.com", "x", true));
    }

    #[test]
    fn commit_clears_and_keeps_only_the_new_pages_pending_entries() {
        let mut t = TabLog::default();
        t.push(Kind::Hide, "old.com", "1 rule", true);
        t.pending.push((Kind::Hide, "new.com".into(), "2 rules".into()));
        t.pending.push((Kind::Scriptlet, "ads.example".into(), "x".into())); // a frame of the old page
        t.commit(Some("new.com"));
        let hosts: Vec<_> = t.entries.iter().map(|e| e.host.as_str()).collect();
        assert_eq!(hosts, ["new.com"]);
        assert!(t.pending.is_empty());
        t.commit(None);
        assert!(t.entries.is_empty());
    }

    #[test]
    fn only_the_pages_own_rules_can_be_allowed() {
        let mut t = TabLog::default();
        t.push(Kind::Hide, "a.com", "1 rule", true);
        t.push(Kind::Hide, "frame.net", "1 rule", false); // a third-party frame
        t.push(Kind::Watchdog, "", "Video stopped", true);
        assert!(t.entries[0].can_allow);
        assert!(!t.entries[1].can_allow);
        assert!(!t.entries[2].can_allow);
    }
}
