// What a web page may ask for. Without a handler, wry grants every request, so each
// tab sets this one. Camera, microphone and screen sharing return Default, which on
// macOS shows WebKit's own prompt naming the site, asked each time. Everything else
// is denied. Ali can also set Allow or Block for camera and microphone on an https site (site
// info panel); those choices live in the `permissions` table (see the store below).
use std::collections::HashMap;
use std::sync::Mutex;

use rusqlite::{params, Connection};
use serde::Serialize;
use tauri::webview::{PermissionKind, PermissionResponse};
use tauri::{AppHandle, Manager, Url};

/// On macOS, wry never asks us about geolocation. WebKit then waits for a location
/// grant the app can never get (no location entitlement, no usage string), so a page's
/// request just hangs. This script, run at the start of every frame, answers at once
/// with PERMISSION_DENIED, so sites see a normal "denied". It is a courtesy, not the
/// lock: a page that reaches the original method only gets the endless wait.
pub const GEO_DENY_JS: &str = r#"(() => {
  const g = navigator.geolocation;
  if (!g) return;
  const err = { code: 1, message: "User denied Geolocation", PERMISSION_DENIED: 1, POSITION_UNAVAILABLE: 2, TIMEOUT: 3 };
  const deny = (ok, fail) => { if (typeof fail === "function") setTimeout(() => fail(err), 0); };
  Object.defineProperty(g, "getCurrentPosition", { value: deny });
  Object.defineProperty(g, "watchPosition", { value: (ok, fail) => { deny(ok, fail); return 0; } });
})();"#;

pub fn decide(kind: PermissionKind) -> PermissionResponse {
    match kind {
        PermissionKind::Camera | PermissionKind::Microphone | PermissionKind::DisplayCapture => PermissionResponse::Default,
        // Includes kinds added in later Tauri versions: unknown means no.
        _ => PermissionResponse::Deny,
    }
}

/// A hidden page (Phase 4) has nobody to ask: every request is denied, camera and microphone too.
pub fn decide_hidden(_kind: PermissionKind) -> PermissionResponse {
    PermissionResponse::Deny
}

// ---- Remembered site choices (E4) ----
// Rows in the existing `permissions` table: origin `iron:site:<https origin>`, kind `site_camera` or
// `site_microphone`, decision `allow` or `block`. No other kind is ever read, listed or deleted here
// (agent grants, upload folders and app links share the table). Only https origins can be stored.
const PREFIX: &str = "iron:site:";
/// What the panel calls them, and the table's kind for each.
pub const PERMS: [(&str, &str); 2] = [("camera", "site_camera"), ("microphone", "site_microphone")];

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Entry {
    pub site: String,
    pub perm: String,
    pub decision: String,
}

/// The stored key for a page: its https origin. None for anything else.
pub fn site_of(url: &Url) -> Option<String> {
    if url.scheme() != "https" || url.host_str().is_none() {
        return None;
    }
    Some(url.origin().ascii_serialization())
}

/// A site key that came from a caller: it must be exactly an https origin, nothing more.
pub fn valid_site(s: &str) -> Result<String, String> {
    let bad = || "Not a site.".to_string();
    if s.len() > 255 {
        return Err(bad());
    }
    let u = Url::parse(s).map_err(|_| bad())?;
    match site_of(&u) {
        Some(k) if k == s => Ok(k),
        _ => Err(bad()),
    }
}

fn kind_of(perm: &str) -> Result<&'static str, String> {
    PERMS.iter().find(|p| p.0 == perm).map(|p| p.1).ok_or_else(|| "Not a permission.".to_string())
}

type Map = HashMap<(String, &'static str), bool>;
/// (site, table kind) to allowed: a copy of the rows, so a permission request is one map lookup.
/// ONE lock covers the database change and the copy for Set and Reset, and every read of the copy,
/// so a paused Allow can never land after a Reset. Lock order: this one, then the database's.
static MAP: Mutex<Option<Map>> = Mutex::new(None);

fn load_all(c: &Connection) -> rusqlite::Result<Vec<Entry>> {
    let mut q = c.prepare("SELECT origin, kind, decision FROM permissions WHERE kind IN ('site_camera', 'site_microphone') AND substr(origin, 1, 10) = ?1 ORDER BY origin, kind")?;
    let rows = q.query_map([PREFIX], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?;
    Ok(rows
        .filter_map(Result::ok)
        .filter_map(|(o, k, d)| {
            let site = valid_site(&o[PREFIX.len()..]).ok()?;
            let perm = PERMS.iter().find(|p| p.1 == k)?.0.to_string();
            matches!(d.as_str(), "allow" | "block").then_some(Entry { site, perm, decision: d })
        })
        .collect())
}

fn load_db(app: &AppHandle) -> Vec<Entry> {
    app.state::<crate::db::Db>().run(load_all).unwrap_or_default()
}

/// Every stored choice (read under the lock, so it never shows half of a change).
pub fn list(app: &AppHandle) -> Vec<Entry> {
    let _g = MAP.lock().unwrap_or_else(|e| e.into_inner());
    load_db(app)
}

/// Run `f` on the copy with the lock held (the copy is read from the database the first time).
fn locked<T>(app: &AppHandle, f: impl FnOnce(&mut Map) -> T) -> T {
    let mut g = MAP.lock().unwrap_or_else(|e| e.into_inner());
    let map = g.get_or_insert_with(|| load_db(app).into_iter().filter_map(|e| Some(((e.site, kind_of(&e.perm).ok()?), e.decision == "allow"))).collect());
    f(map)
}

/// Set one choice: `allow`, `block`, or `ask` (which removes the row). The database change and the copy
/// change happen together under the lock; the copy changes only if the database did. A Block ends any
/// live capture on that site (`revoke`).
pub fn set(app: &AppHandle, site: &str, perm: &str, decision: &str) -> Result<(), String> {
    let (site, kind) = (valid_site(site)?, kind_of(perm)?);
    if !matches!(decision, "allow" | "block" | "ask") {
        return Err("Not a choice.".into());
    }
    let origin = format!("{PREFIX}{site}");
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
    locked(app, |m| -> Result<(), String> {
        if decision == "ask" {
            app.state::<crate::db::Db>().run(|c| c.execute("DELETE FROM permissions WHERE origin = ?1 AND kind = ?2", params![origin, kind]))?;
            m.remove(&(site.clone(), kind));
        } else {
            app.state::<crate::db::Db>().run(|c| {
                c.execute(
                    "INSERT INTO permissions (origin, kind, decision, updated_ms) VALUES (?1, ?2, ?3, ?4) ON CONFLICT (origin, kind) DO UPDATE SET decision = excluded.decision, updated_ms = excluded.updated_ms",
                    params![origin, kind, decision, now],
                )
            })?;
            m.insert((site.clone(), kind), decision == "allow");
        }
        Ok(())
    })?;
    if decision != "allow" {
        revoke(app, &site);
    }
    Ok(())
}

fn delete_site(c: &Connection, origin: &str) -> rusqlite::Result<usize> {
    c.execute("DELETE FROM permissions WHERE origin = ?1 AND kind IN ('site_camera', 'site_microphone')", [origin])
}

/// Forget every choice for a site (Reset permissions, or Remove in the list), and end live capture there.
pub fn reset(app: &AppHandle, site: &str) -> Result<(), String> {
    let site = valid_site(site)?;
    let origin = format!("{PREFIX}{site}");
    locked(app, |m| -> Result<(), String> {
        app.state::<crate::db::Db>().run(|c| delete_site(c, &origin))?;
        m.retain(|k, _| k.0 != site);
        Ok(())
    })?;
    revoke(app, &site);
    Ok(())
}

/// Where a camera or microphone request was let through to WebKit's question or to an Allow, as
/// (tab label, the asking frame's own https origin). Any frame counts, not only the top one. Capped;
/// the oldest entry goes first. A Block or Reset reloads such a tab (WebKit keeps a per-document grant).
static NOTED: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
const NOTED_CAP: usize = 256;

fn note(label: &str, origin: &str) {
    let mut n = NOTED.lock().unwrap_or_else(|e| e.into_inner());
    n.retain(|(l, o)| !(l == label && o == origin));
    if n.len() >= NOTED_CAP {
        n.remove(0);
    }
    n.push((label.to_string(), origin.to_string()));
}

/// A tab closed: forget what it was granted.
pub fn forget_tab(label: &str) {
    NOTED.lock().unwrap_or_else(|e| e.into_inner()).retain(|(l, _)| l != label);
}

/// A tab committed a page at `url`: entries for any other origin belong to a document that is gone.
pub fn tab_moved(label: &str, url: &str) {
    let top = Url::parse(url).ok().and_then(|u| site_of(&u));
    NOTED.lock().unwrap_or_else(|e| e.into_inner()).retain(|(l, o)| l != label || Some(o) == top.as_ref());
}

/// Block or Reset: stop camera and microphone capture (WKWebView's public setCameraCaptureState and
/// setMicrophoneCaptureState, macOS 12+) in every tab where `site` is the top page OR any of its frames
/// was let through (`NOTED`), and reload the tab if it was capturing or had been asked or allowed,
/// which drops WebKit's per-document grant.
pub fn revoke(app: &AppHandle, site: &str) {
    #[cfg(target_os = "macos")]
    for t in crate::tabs::snapshot(app).tabs {
        let top = Url::parse(&t.url).ok().and_then(|u| site_of(&u)).as_deref() == Some(site);
        let label = format!("tab-{}", t.id);
        let noted = {
            let mut n = NOTED.lock().unwrap_or_else(|e| e.into_inner());
            let before = n.len();
            n.retain(|(l, o)| !(l == &label && o == site));
            n.len() != before
        };
        if !top && !noted {
            continue;
        }
        stop_tab(app, t.id, noted);
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (app, site);
}

/// Stop capture on tab `id`'s view; reload it if it was capturing or `noted`. The reload runs off the
/// main thread (a reload loads a page, and the caller may be a main-thread or locked path).
#[cfg(target_os = "macos")]
fn stop_tab(app: &AppHandle, id: u32, noted: bool) {
    let Some(wv) = app.get_webview(&format!("tab-{id}")) else { return };
    let app = app.clone();
    let _ = wv.with_webview(move |pw| {
        let active = crate::mac::capture::stop(pw.inner());
        if active || noted {
            std::thread::spawn(move || {
                let _ = crate::tabs::reload(&app, id);
            });
        }
    });
}

/// A tab was shared with Claude: drop any media grant it holds, so a camera Ali allowed to the page
/// is not Claude's to use. Stops capture and reloads if the tab was capturing or had been asked or allowed.
pub fn drop_grants(app: &AppHandle, id: u32) {
    let label = format!("tab-{id}");
    let noted = {
        let mut n = NOTED.lock().unwrap_or_else(|e| e.into_inner());
        let before = n.len();
        n.retain(|(l, _)| l != &label);
        n.len() != before
    };
    #[cfg(target_os = "macos")]
    stop_tab(app, id, noted);
    #[cfg(not(target_os = "macos"))]
    let _ = (app, noted);
}

/// The request's own origin (from WebKit's frame, never the page's address): https only, and it must be
/// exactly an https origin once written out. `port` 0 means the scheme's own.
pub fn origin_of(scheme: &str, host: &str, port: isize) -> Option<String> {
    if scheme != "https" || host.is_empty() || !(0..=65535).contains(&port) {
        return None;
    }
    let text = if port == 0 || port == 443 { format!("https://{host}") } else { format!("https://{host}:{port}") };
    valid_site(&text).ok()
}

/// The pure rule. A block holds if the asking frame's own origin is blocked, or the page's. An allow
/// only lifts the question when the top frame itself asked (`main_same`: top frame, and its origin is
/// the page's) at the origin that is allowed, in Ali's own tab, never a tab Claude drives. Everything
/// else is WebKit's normal answer.
pub fn resolve(base: PermissionResponse, frame: Option<bool>, page: Option<bool>, agent: bool, main_same: bool) -> PermissionResponse {
    if frame == Some(false) || page == Some(false) {
        return PermissionResponse::Deny;
    }
    match frame {
        Some(true) if !agent && main_same && base == PermissionResponse::Default => PermissionResponse::Allow,
        _ => base,
    }
}

/// Who asked, as WebKit gave it: (scheme, host, port) of the requesting frame and of the page, and
/// whether the frame is the top one.
pub struct Req<'a> {
    pub main: bool,
    pub frame: (&'a str, &'a str, isize),
    pub page: (&'a str, &'a str, isize),
}

/// What a normal (not hidden) tab answers for a request. No request info means no stored choice applies.
/// The decision and the note of who was let through happen under the store's lock, so a Reset cannot
/// slip between them (a Reset that comes after sees the note and reloads the tab). `agent` is asked
/// inside the lock, so a share that lands after the handler started is seen: a Claude tab never gets an
/// Allow, and a share after the answer finds the note and drops the grant (`drop_grants`).
pub fn decide_for(app: &AppHandle, label: &str, req: Option<Req>, agent: &dyn Fn() -> bool, kind: PermissionKind) -> PermissionResponse {
    let base = decide(kind);
    let perm = match kind {
        PermissionKind::Camera => "site_camera",
        PermissionKind::Microphone => "site_microphone",
        _ => return base,
    };
    let Some(r) = req else { return base };
    let frame = origin_of(r.frame.0, r.frame.1, r.frame.2);
    let page = origin_of(r.page.0, r.page.1, r.page.2);
    locked(app, |m| {
        let get = |o: &Option<String>| o.as_ref().and_then(|o| m.get(&(o.clone(), perm)).copied());
        let ans = resolve(base, get(&frame), get(&page), agent(), r.main && frame.is_some() && frame == page);
        if ans != PermissionResponse::Deny {
            if let Some(f) = &frame {
                note(label, f);
            }
        }
        ans
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn site_keys_are_https_origins_only() {
        assert_eq!(valid_site("https://example.com").unwrap(), "https://example.com");
        assert_eq!(valid_site("https://example.com:8443").unwrap(), "https://example.com:8443");
        for bad in ["", "example.com", "http://example.com", "https://example.com/", "https://example.com/a", "https://a b", "file:///x", "https://example.com:443", "iron:site:x", &format!("https://{}.com", "a".repeat(260))] {
            assert!(valid_site(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn block_holds_allow_skips_the_question_only_for_ali() {
        use PermissionResponse::*;
        // resolve(base, frame, page, agent, main_same)
        assert_eq!(resolve(Default, Some(true), None, false, true), Allow);
        assert_eq!(resolve(Default, Some(true), Some(true), true, true), Default);
        assert_eq!(resolve(Default, Some(true), None, false, false), Default);
        assert_eq!(resolve(Default, Some(false), None, true, true), Deny);
        assert_eq!(resolve(Default, None, None, false, true), Default);
        assert_eq!(resolve(Deny, Some(true), None, false, true), Deny);
        // A blocked page blocks what its frames ask; a blocked frame is blocked under an allowed page.
        assert_eq!(resolve(Default, Some(true), Some(false), false, false), Deny);
        assert_eq!(resolve(Default, Some(false), Some(true), false, false), Deny);
    }

    #[test]
    fn the_request_origin_is_an_https_origin_or_nothing() {
        assert_eq!(origin_of("https", "a.com", 0).as_deref(), Some("https://a.com"));
        assert_eq!(origin_of("https", "a.com", 443).as_deref(), Some("https://a.com"));
        assert_eq!(origin_of("https", "a.com", 8443).as_deref(), Some("https://a.com:8443"));
        for (s, h, p) in [("http", "a.com", 0), ("file", "", 0), ("https", "", 0), ("https", "a.com/x", 0), ("https", "a b", 0), ("https", "a.com", -1), ("https", "a.com", 70000)] {
            assert_eq!(origin_of(s, h, p), None, "{s} {h} {p}");
        }
    }

    fn db() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE permissions (origin TEXT NOT NULL, kind TEXT NOT NULL, decision TEXT NOT NULL, updated_ms INTEGER NOT NULL, PRIMARY KEY (origin, kind));").unwrap();
        c
    }

    #[test]
    fn list_reads_only_site_rows_and_skips_bad_ones() {
        let c = db();
        for (o, k, d) in [
            ("iron:site:https://a.com", "site_camera", "allow"),
            ("iron:site:https://a.com", "site_microphone", "block"),
            ("iron:site:https://a.com", "site_camera2", "allow"),
            ("iron:site:http://b.com", "site_camera", "allow"),
            ("iron:site:https://c.com", "site_camera", "maybe"),
            ("https://a.com", "agent", "act"),
            ("iron:https://a.com", "agent", "never"),
        ] {
            c.execute("INSERT INTO permissions VALUES (?1, ?2, ?3, 0)", params![o, k, d]).unwrap();
        }
        let l = load_all(&c).unwrap();
        assert_eq!(l, vec![Entry { site: "https://a.com".into(), perm: "camera".into(), decision: "allow".into() }, Entry { site: "https://a.com".into(), perm: "microphone".into(), decision: "block".into() }]);
    }

    #[test]
    fn a_hidden_page_denies_everything() {
        for k in [PermissionKind::Camera, PermissionKind::Microphone, PermissionKind::DisplayCapture, PermissionKind::Geolocation, PermissionKind::Other] {
            assert_eq!(decide_hidden(k), PermissionResponse::Deny, "{k:?}");
        }
    }

    #[test]
    fn media_asks_everything_else_denied() {
        for k in [PermissionKind::Camera, PermissionKind::Microphone, PermissionKind::DisplayCapture] {
            assert_eq!(decide(k), PermissionResponse::Default, "{k:?}");
        }
        for k in [
            PermissionKind::Geolocation,
            PermissionKind::Notifications,
            PermissionKind::ClipboardRead,
            PermissionKind::Midi,
            PermissionKind::Sensors,
            PermissionKind::MediaKeySystemAccess,
            PermissionKind::LocalFonts,
            PermissionKind::WindowManagement,
            PermissionKind::Other,
        ] {
            assert_eq!(decide(k), PermissionResponse::Deny, "{k:?}");
        }
    }

    #[test]
    fn reset_leaves_other_kinds_alone() {
        let c = db();
        for (o, k) in [("iron:site:https://a.com", "site_camera"), ("iron:site:https://a.com", "agent"), ("iron:site:https://b.com", "site_camera")] {
            c.execute("INSERT INTO permissions VALUES (?1, ?2, 'allow', 0)", params![o, k]).unwrap();
        }
        assert_eq!(delete_site(&c, "iron:site:https://a.com").unwrap(), 1);
        let left: i64 = c.query_row("SELECT count(*) FROM permissions", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 2);
    }

    fn has(label: &str, origin: &str) -> bool {
        NOTED.lock().unwrap().iter().any(|(l, o)| l == label && o == origin)
    }

    #[test]
    fn noted_grants_follow_the_tab_and_the_oldest_goes_first() {
        note("tab-u1", "https://a.com");
        note("tab-u1", "https://b.com");
        tab_moved("tab-u1", "https://a.com/x");
        assert!(has("tab-u1", "https://a.com") && !has("tab-u1", "https://b.com"));
        tab_moved("tab-u1", "http://elsewhere.com/");
        assert!(!has("tab-u1", "https://a.com"));
        note("tab-u2", "https://a.com");
        forget_tab("tab-u2");
        assert!(!has("tab-u2", "https://a.com"));
        for i in 0..NOTED_CAP + 5 {
            note("tab-u3", &format!("https://h{i}.com"));
        }
        assert!(has("tab-u3", &format!("https://h{}.com", NOTED_CAP + 4)));
        assert!(!has("tab-u3", "https://h0.com"));
        forget_tab("tab-u3");
    }
}

