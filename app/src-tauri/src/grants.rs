// Agent site grants (Phase 3 step 2): may Claude act on this site? Saved choices live in the
// `permissions` table (kind `agent`). "This session" choices live in memory until Iron quits.
// The key is the origin: scheme://host:port, the port always written out. Only https can be granted;
// http asks every time. Deny by default: an unknown level, a database failure or a non-web address
// never acts.
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use tauri::{AppHandle, Manager, Url};

pub const KIND: &str = "agent";

/// A saved level for one origin.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Level {
    /// Acts on its own; asks only when a risk rule fires (the default for a new grant).
    Act,
    /// Every action asks.
    Ask,
    /// Refused without asking.
    Never,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Act => "act",
            Level::Ask => "ask",
            Level::Never => "never",
        }
    }

    /// Anything we do not know reads as `never` (fail closed).
    fn parse(s: &str) -> Level {
        match s {
            "act" => Level::Act,
            "ask" => Level::Ask,
            _ => Level::Never,
        }
    }
}

/// What to do with one agent action on one origin.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Verdict {
    /// Go ahead.
    Act,
    /// Ask Ali with Allow and Deny (an http site, an `ask` site, or a risk rule fired).
    Ask,
    /// No grant yet: ask with Allow this session, Always allow and No.
    NewSite,
    /// Refuse without asking.
    Refuse,
}

/// Scheme, host and port of a web address, or None if it is not http or https with a host. One
/// trailing dot stays: `example.com.` is its own origin, never the same as `example.com` (fail closed).
fn parts(url: &Url) -> Option<(&str, String, u16)> {
    let scheme = url.scheme();
    if !matches!(scheme, "http" | "https") {
        return None;
    }
    let host = url.host_str()?.to_string();
    if host.is_empty() {
        return None;
    }
    Some((scheme, host, url.port_or_known_default()?))
}

/// Does the host end in a dot (`example.com.`)? Iron never opens or allows such a host for Claude.
pub fn trailing_dot(url: &Url) -> bool {
    url.domain().is_some_and(|d| d.ends_with('.'))
}

/// The grant key of a web address: scheme://host:port, the port always written out.
pub fn origin_key(url: &Url) -> Option<String> {
    parts(url).map(|(scheme, host, port)| format!("{scheme}://{host}:{port}"))
}

/// The same origin as people read it: the port only when it is not the scheme's own. Never cut.
pub fn display_origin(url: &Url) -> Option<String> {
    let (scheme, host, port) = parts(url)?;
    let default = if scheme == "https" { 443 } else { 80 };
    Some(if port == default { format!("{scheme}://{host}") } else { format!("{scheme}://{host}:{port}") })
}

/// The pure rule. Order matters: `never` beats everything, then http always asks.
pub fn decide(https: bool, saved: Option<Level>, session: bool, risky: bool) -> Verdict {
    let act = if risky { Verdict::Ask } else { Verdict::Act };
    match saved {
        Some(Level::Never) => Verdict::Refuse,
        _ if !https => Verdict::Ask,
        Some(Level::Ask) => Verdict::Ask,
        Some(Level::Act) => act,
        None if session => act,
        None => Verdict::NewSite,
    }
}

/// An Always grant's first half (confirm.rs): it reads as no grant at all.
pub const PENDING: &str = "pending";

/// The saved level of `origin`, if any. A pending row is not a grant. Rows under the exact origin
/// (older grants, and every `never` or `ask`) and under its site key both count; the strictest wins.
pub fn saved(c: &Connection, origin: &str) -> rusqlite::Result<Option<Level>> {
    let site = site_key(origin);
    let mut st = c.prepare("SELECT decision FROM permissions WHERE origin IN (?1, ?2) AND kind = ?3 AND decision != ?4")?;
    let levels = st.query_map(params![origin, site, KIND, PENDING], |r| r.get::<_, String>(0))?.map(|v| v.map(|s| Level::parse(&s))).collect::<rusqlite::Result<Vec<Level>>>()?;
    Ok(strictest(&levels))
}

/// `never` beats `ask`, which beats `act`.
fn strictest(levels: &[Level]) -> Option<Level> {
    [Level::Never, Level::Ask, Level::Act].into_iter().find(|l| levels.contains(l))
}

/// The key a grant is made and looked up under (02/12/26): an https address with a registrable name
/// under a known public suffix is keyed by that name, `https://example.com` with no port, so "Allow
/// this time" and "Always allow this site" cover its subdomains (shop.example.com, pay.example.com).
/// Anything else (http, an IP, a private, special or unknown name, a trailing dot, junk) keeps its
/// exact origin key: never a wider grant than before (fail closed).
pub fn site_key(origin: &str) -> String {
    let Ok(u) = Url::parse(origin) else { return origin.to_string() };
    match u.domain().filter(|_| public_name(&u)).and_then(|d| psl::domain(d.as_bytes())).and_then(|d| std::str::from_utf8(d.as_bytes()).ok().map(str::to_string)) {
        Some(d) => format!("https://{d}"),
        None => origin.to_string(),
    }
}

/// What a grant for `url` covers, as the new-site bar shows it: "example.com and its subdomains" when
/// the grant is keyed by the registrable name, else the exact origin as shown elsewhere.
pub fn granted_shown(url: &Url) -> String {
    let Some(origin) = origin_key(url) else { return String::new() };
    let site = site_key(&origin);
    if site == origin {
        display_origin(url).unwrap_or_default()
    } else {
        format!("{} and its subdomains", display_key(&site))
    }
}

/// The site as Ali reads it in the menu: the registrable name, or the origin as shown elsewhere.
pub fn display_key(key: &str) -> String {
    match key.strip_prefix("https://") {
        Some(d) if !d.contains(':') => d.to_string(),
        _ => Url::parse(key).ok().and_then(|u| display_origin(&u)).unwrap_or_else(|| key.to_string()),
    }
}

/// Save a level. Only https origins can be saved.
#[allow(dead_code)] // the per-site level control comes later; tests use it
pub fn save(c: &Connection, origin: &str, level: Level, now_ms: i64) -> rusqlite::Result<()> {
    if !origin.starts_with("https://") {
        return Err(rusqlite::Error::InvalidParameterName("only https origins can be saved".into()));
    }
    c.execute(
        "INSERT INTO permissions (origin, kind, decision, updated_ms) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (origin, kind) DO UPDATE SET decision = excluded.decision, updated_ms = excluded.updated_ms",
        params![origin, KIND, level.as_str(), now_ms],
    )?;
    note_level(origin, level);
    Ok(())
}

/// An Always grant, first half: a pending row stamped `now_ms`, under the site key (`site_key`). It replaces only a missing or
/// another pending row, so a saved level is never lost. Only https.
pub fn save_pending(c: &Connection, origin: &str, now_ms: i64) -> rusqlite::Result<()> {
    if !origin.starts_with("https://") {
        return Err(rusqlite::Error::InvalidParameterName("only https origins can be saved".into()));
    }
    // A level already saved for this origin or its site stays as it is (no site row on top of it).
    if saved(c, origin)?.is_some() {
        return Ok(());
    }
    c.execute(
        "INSERT INTO permissions (origin, kind, decision, updated_ms) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (origin, kind) DO UPDATE SET updated_ms = excluded.updated_ms WHERE permissions.decision = ?3",
        params![site_key(origin), KIND, PENDING, now_ms],
    )
    .map(|_| ())
}

/// Second half: the pending row with exactly this stamp becomes `act`. An older write never
/// promotes a newer one's row. True if it did.
pub fn promote(c: &Connection, origin: &str, at_ms: i64) -> rusqlite::Result<bool> {
    c.execute(
        "UPDATE permissions SET decision = ?3 WHERE origin = ?1 AND kind = ?2 AND decision = ?4 AND updated_ms = ?5",
        params![site_key(origin), KIND, Level::Act.as_str(), PENDING, at_ms],
    )
    .map(|n| n == 1)
}

/// "Allow this session" grants: (origin, the sidebar job that made it (0: an outside client or
/// Ali's share), made by Let Claude Visit Any Site). Cleared by Stop and when Iron quits; a job's own
/// go when that job ends; the switch's own go when it is turned off.
static SESSION: Mutex<BTreeSet<(String, u64, bool)>> = Mutex::new(BTreeSet::new());

fn session() -> std::sync::MutexGuard<'static, BTreeSet<(String, u64, bool)>> {
    SESSION.lock().unwrap_or_else(|e| e.into_inner())
}

/// Is there a "this time" grant for `origin`'s site (`site_key`), made by anyone? Selftests and
/// checks only; a decision uses `in_session_for`.
pub fn in_session(origin: &str) -> bool {
    let site = site_key(origin);
    session().iter().any(|(o, ..)| *o == site)
}

/// Does a "this time" grant for `origin`'s site count for a call of sidebar job `job` (0: an outside
/// client or a share)? Only one that job made: a sidebar task's grant never covers an agent.sock
/// client or another task, and an outside grant never covers a sidebar task (02/12/26 review).
pub fn in_session_for(origin: &str, job: u64) -> bool {
    let site = site_key(origin);
    session().iter().any(|(o, j, _)| *o == site && *j == job)
}

/// Grant `origin` for this session to the call with stop mark `seen` (its sidebar job, or 0). Only
/// https. The Stop check is made under the lock `end_job` takes, so a job's grant lands before its
/// cleanup or not at all. `gen`: the hidden page's store the question was about (0: none); every
/// retire runs under this lock too, so a torn-down store gets no grant.
pub fn grant_session(origin: &str, seen: u64, gen: u64) -> bool {
    insert_if(origin, crate::agent::job_of(seen), false, || !crate::agent::stopped(seen) && crate::hidden::is_live(gen))
}

/// The same, made by Let Claude Visit Any Site. The switch is checked under the lock `set_anysite`
/// takes to turn it off, so a grant lands before that cleanup or not at all.
pub fn grant_by_switch(origin: &str, seen: u64, gen: u64) -> bool {
    // The page's store too (0: none). Every retire runs under this same lock, so the check is final.
    insert_if(origin, crate::agent::job_of(seen), true, || anysite() && !crate::agent::stopped(seen) && crate::hidden::is_live(gen))
}

/// The switch's grant for a page that went to a new site in a group tab: `unfreeze` (the tab's own
/// freeze check) runs under the same lock as the switch and Stop checks, and the grant is made only
/// if it unfroze that freeze. So a grant never lands for an older freeze, after the switch went off
/// or after a Stop, and nothing needs rolling back.
pub fn grant_unfreeze(origin: &str, seen: u64, unfreeze: impl FnOnce() -> bool) -> bool {
    insert_if(origin, crate::agent::job_of(seen), true, || anysite() && !crate::agent::stopped(seen) && unfreeze())
}

fn insert_if(origin: &str, job: u64, by_switch: bool, live: impl FnOnce() -> bool) -> bool {
    #[cfg(feature = "selftest")]
    let https = origin.starts_with("https://") || test_public(origin);
    #[cfg(not(feature = "selftest"))]
    let https = origin.starts_with("https://");
    if !https {
        return false;
    }
    let mut g = session();
    if !live() {
        return false;
    }
    g.insert((site_key(origin), job, by_switch));
    true
}

// ---- Let Claude Visit Any Site (Agent menu) ----

/// The menu item's id. Only Ali's click on it changes the switch: no command, tool or job can.
pub const ANYSITE_MENU: &str = "agent_menu_anysite";
/// Its row in the `permissions` table (not an origin, and not kind `agent`, so never a grant).
const ANYSITE_ORIGIN: &str = "iron:";
const ANYSITE_KIND: &str = "agent_anysite";
static ANYSITE: AtomicBool = AtomicBool::new(false);

/// Is the switch on? Off by default and when its row is missing or odd. Let Claude Act Without
/// Asking includes it.
pub fn anysite() -> bool {
    ANYSITE.load(Ordering::SeqCst) || full()
}

pub fn read_anysite(c: &Connection) -> rusqlite::Result<bool> {
    c.query_row("SELECT decision FROM permissions WHERE origin = ?1 AND kind = ?2", params![ANYSITE_ORIGIN, ANYSITE_KIND], |r| r.get::<_, String>(0))
        .optional()
        .map(|v| v.as_deref() == Some("on"))
}

fn write_anysite(c: &Connection, on: bool, now_ms: i64) -> rusqlite::Result<()> {
    c.execute(
        "INSERT INTO permissions (origin, kind, decision, updated_ms) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (origin, kind) DO UPDATE SET decision = excluded.decision, updated_ms = excluded.updated_ms",
        params![ANYSITE_ORIGIN, ANYSITE_KIND, if on { "on" } else { "off" }, now_ms],
    )
    .map(|_| ())
}

/// At start-up: read the saved switch and the held-back origins. A database error reads as off,
/// and leaves no held copy (so no page keeps loading on the switch's say). Let Claude Act Without
/// Asking is not saved: it starts off at every launch.
pub fn load_anysite(app: &AppHandle) {
    let db = app.state::<crate::db::Db>();
    let on = db.run(read_anysite).unwrap_or(false);
    *held() = db.run(read_held).ok();
    ANYSITE.store(on, Ordering::SeqCst);
}

/// Origins with a saved agent row that is not `act` or `pending` (`never`, `ask`, or a value that
/// reads as `never`), kept in memory so the main thread decides a commit without the database.
/// None until loaded, or if the load failed.
static HELD: Mutex<Option<BTreeMap<String, Level>>> = Mutex::new(None);

fn held() -> std::sync::MutexGuard<'static, Option<BTreeMap<String, Level>>> {
    HELD.lock().unwrap_or_else(|e| e.into_inner())
}

fn read_held(c: &Connection) -> rusqlite::Result<BTreeMap<String, Level>> {
    let mut st = c.prepare("SELECT origin, decision FROM permissions WHERE kind = ?1 AND decision NOT IN ('act', ?2)")?;
    let rows = st.query_map(params![KIND, PENDING], |r| Ok((r.get::<_, String>(0)?, Level::parse(&r.get::<_, String>(1)?))))?;
    rows.collect()
}

/// Keep the held copy in step with a saved level (every writer of `never` or `ask` calls this).
fn note_level(origin: &str, level: Level) {
    if let Some(map) = held().as_mut() {
        if level == Level::Act {
            map.remove(origin);
        } else {
            map.insert(origin.to_string(), level);
        }
    }
}

/// Why a Claude tab's navigation to `url` is cancelled before its request, or None. Memory only, so
/// on_navigation (main thread) can ask. Only http and https are judged. In order: a host with a
/// trailing dot (it would dodge the `never` row of the name without it); no site list in memory (a
/// failed load: fail closed); a site Ali blocked.
pub fn nav_refusal(url: &Url) -> Option<&'static str> {
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    if trailing_dot(url) {
        return Some("A host with a trailing dot is never allowed.");
    }
    if held().is_none() {
        return Some(NOT_LOADED);
    }
    blocked_now(url).then_some("The user has blocked Claude on that site.")
}

/// The refusal when the site list is not in memory (logged once, see tabs.rs).
pub const NOT_LOADED: &str = "site list not loaded";

/// Is this address on a site Ali blocked (`never`)? Memory only. No held copy says no here;
/// `nav_refusal` refuses then.
fn blocked_now(url: &Url) -> bool {
    let Some(origin) = origin_key(url) else { return false };
    #[cfg(feature = "selftest")]
    if TEST_LEVELS.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|(o, l)| *o == origin && *l == Level::Never) {
        return true;
    }
    let site = site_key(&origin);
    held().as_ref().is_some_and(|m| m.get(&origin) == Some(&Level::Never) || m.get(&site) == Some(&Level::Never))
}

/// Is `origin` held back from the switch: a `never` or `ask` row, or no held copy at all?
fn held_back(origin: &str) -> bool {
    #[cfg(feature = "selftest")]
    if TEST_LEVELS.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|(o, l)| o == origin && *l != Level::Act) {
        return true;
    }
    let site = site_key(origin);
    held().as_ref().is_none_or(|m| m.contains_key(origin) || m.contains_key(&site))
}

/// At a commit in a group tab (main thread, memory only): may this page keep loading and be let in
/// by the switch, without asking? The switch is on, the tab was not already frozen, `auto_ok` takes
/// the address and no `never` or `ask` row holds it back. Everything else stops at once and goes
/// through the normal decision.
pub fn keeps_loading(url: &Url, was_frozen: bool) -> bool {
    !was_frozen && anysite() && auto_ok(url) && origin_key(url).is_some_and(|o| !held_back(&o))
}

/// The menu click. On is saved first and takes effect only if the save worked. Off takes effect at
/// once (fail safe) and ends every grant the switch made, then is saved.
pub fn set_anysite(app: &AppHandle, on: bool) -> Result<(), String> {
    let db = app.state::<crate::db::Db>();
    if on {
        db.run(|c| write_anysite(c, true, crate::db::now_ms()))?;
        ANYSITE.store(true, Ordering::SeqCst);
        return Ok(());
    }
    switch_off(&ANYSITE, &FULL);
    db.run(|c| write_anysite(c, false, crate::db::now_ms()))
}

/// The flag goes off under the session lock that every grant's live check takes, so that check is
/// final: no switch grant can land after this. The switch's grants go only if `other` (the other
/// switch, which also lets new sites in) is off too.
fn switch_off(flag: &AtomicBool, other: &AtomicBool) {
    let mut g = session();
    flag.store(false, Ordering::SeqCst);
    if !other.load(Ordering::SeqCst) {
        g.retain(|(.., by_switch)| !by_switch);
    }
}

// ---- Let Claude Act Without Asking (Agent menu, plan 2026-12-03-full-permissions) ----

/// The menu item's id. Only Ali's click on it, then Touch ID, turns it on: no command, tool or job can.
pub const FULL_MENU: &str = "agent_menu_full";
/// Never saved (fix round 1): a failed save of "off" could bring back a stale "on" at the next start
/// with no Touch ID. Off at every launch, like the agent switch.
static FULL: AtomicBool = AtomicBool::new(false);

/// The one reader. Off at start. On skips the delete and personal info bars (risk.rs `asks`) and
/// the navigation stop on delete addresses (`nav_asks`), and includes Let Claude Visit Any Site.
pub fn full() -> bool {
    FULL.load(Ordering::SeqCst)
}

/// The menu handler, after Touch ID (on) or at once (off). Off goes under the session lock; the
/// switch grants go only if Let Claude Visit Any Site is off too.
pub fn set_full(on: bool) {
    if on {
        FULL.store(true, Ordering::SeqCst);
    } else {
        switch_off(&FULL, &ANYSITE);
    }
}

/// Run `f` (a change of the Stop mark: agent.rs) under the session lock, for the same reason. Quick
/// and memory only; holders of this lock never block on anything slow.
pub fn under_session<T>(f: impl FnOnce() -> T) -> T {
    let _g = session();
    f()
}

/// Names that are never public websites (RFC 6761 and 6762, home and company networks, Tor).
const PRIVATE_NAMES: [&str; 16] = ["localhost", "local", "lan", "internal", "intranet", "private", "corp", "home", "home.arpa", "localdomain", "test", "invalid", "example", "onion", "alt", "arpa"];

/// May the switch grant this address without asking? Only https with a registrable name under a
/// known public suffix (`psl`). An IP address, a private or special name (`.lan`, `.internal`,
/// `.test`, `.onion`, localhost ...), an unknown suffix, a bare suffix or a trailing dot asks as before.
pub fn auto_ok(url: &Url) -> bool {
    #[cfg(feature = "selftest")]
    if origin_key(url).is_some_and(|o| test_public(&o)) {
        return true;
    }
    public_name(url)
}

/// https with a registrable name under a known public suffix, not a private or special name.
fn public_name(url: &Url) -> bool {
    let Some(d) = url.domain() else { return false }; // None for an IP address
    let private = PRIVATE_NAMES.iter().any(|n| d == *n || d.strip_suffix(n).is_some_and(|rest| rest.ends_with('.')));
    url.scheme() == "https" && !d.starts_with('.') && !d.ends_with('.') && !private && psl::suffix(d.as_bytes()).is_some_and(|s| s.is_known()) && psl::domain(d.as_bytes()).is_some()
}

/// Selftest only: fixture origins (plain http on 127.0.0.1 or localhost) that `auto_ok` and the
/// session grants treat as public https, so the switch's page-change path can run end to end.
#[cfg(feature = "selftest")]
pub static TEST_PUBLIC: Mutex<Vec<String>> = Mutex::new(Vec::new());

#[cfg(feature = "selftest")]
fn test_public(origin: &str) -> bool {
    TEST_PUBLIC.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|o| o == origin)
}

/// The switch's rule: grant for this session instead of asking? Only a new site (no grant, no block)
/// that `auto_ok` takes, and never a commit in a tab that was already frozen (that asks, as before).
pub fn auto_grants(on: bool, v: Verdict, url: &Url, was_frozen: bool) -> bool {
    on && v == Verdict::NewSite && !was_frozen && auto_ok(url)
}

/// Stop (inside confirm.rs's section): every "this session" grant goes. Never blocks (memory only).
pub fn clear_session() {
    session().clear();
}

/// Sidebar job `job` ended: the grants it made go (Ali agreed to them for that job only).
pub fn end_job(job: u64) {
    if job != 0 {
        session().retain(|(_, j, _)| *j != job);
    }
}

/// Selftest only: a saved level for a fixture origin, read as if it were https. The fixture server
/// is plain http, which always asks, so the `act` rules could not be tested otherwise.
#[cfg(feature = "selftest")]
pub static TEST_LEVELS: Mutex<Vec<(String, Level)>> = Mutex::new(Vec::new());

/// The verdict for one action on `url`. A database error refuses, session grant or not. `risky`: a risk rule fired (step 5).
/// Step 3: a caller checks `agent::stops()` against its call's count after this returns.
/// `seen`: the call's stop mark; only "this time" grants of its own job count (`in_session_for`).
pub fn verdict(app: &AppHandle, url: &Url, risky: bool, seen: u64) -> Verdict {
    let Some(origin) = origin_key(url) else { return Verdict::Refuse };
    #[cfg(feature = "selftest")]
    if let Some(level) = TEST_LEVELS.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|(o, _)| *o == origin).map(|(_, l)| *l) {
        return decide(true, Some(level), false, risky);
    }
    let Ok(level) = app.state::<crate::db::Db>().run(|c| saved(c, &origin)) else { return Verdict::Refuse };
    let in_session = in_session_for(&origin, crate::agent::job_of(seen));
    #[cfg(feature = "selftest")]
    let https = url.scheme() == "https" || TEST_HTTPS.lock().unwrap_or_else(|e| e.into_inner()).contains(&origin);
    #[cfg(not(feature = "selftest"))]
    let https = url.scheme() == "https";
    decide(https, level, in_session, risky)
}

/// Selftest only: fixture origins `verdict` reads as https with no saved level, so a session or
/// Any Site grant can make one `act` (TEST_LEVELS stands for a saved level instead).
#[cfg(feature = "selftest")]
pub static TEST_HTTPS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Did Ali save Always allow (`act`) for this https site? A grant for this session and one made by
/// Let Claude Visit Any Site do not count (upload_file's Upload Without Asking needs this). A
/// database error says no.
pub fn saved_always(app: &AppHandle, url: &Url) -> bool {
    let Some(origin) = origin_key(url) else { return false };
    #[cfg(feature = "selftest")]
    if let Some(level) = TEST_LEVELS.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|(o, _)| *o == origin).map(|(_, l)| *l) {
        return level == Level::Act;
    }
    url.scheme() == "https" && app.state::<crate::db::Db>().run(|c| saved(c, &origin)).ok().flatten() == Some(Level::Act)
}

// ---- Agent > Always Allowed Sites (02/12/26) ----

/// The menu item id prefix: one item per Always allow; Ali's click removes it.
pub const ALWAYS_REMOVE: &str = "agent_always_rm:";

/// Every saved Always allow (`act`), as stored: a site key or an older exact origin.
pub fn always_list(c: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut st = c.prepare("SELECT origin FROM permissions WHERE kind = ?1 AND decision = 'act' ORDER BY origin")?;
    let rows = st.query_map([KIND], |r| r.get::<_, String>(0))?;
    rows.collect()
}

/// Remove one Always allow. Only an `act` row: a `never` or `ask` row is never touched here.
pub fn remove_always(c: &Connection, key: &str) -> rusqlite::Result<bool> {
    c.execute("DELETE FROM permissions WHERE origin = ?1 AND kind = ?2 AND decision = 'act'", params![key, KIND]).map(|n| n == 1)
}

/// The menu click (only Ali's click reaches here). The id came from the menu, which may be older
/// than the table: a row that is gone just deletes nothing.
pub fn on_menu(app: &AppHandle, id: &str) {
    let Some(key) = id.strip_prefix(ALWAYS_REMOVE) else { return };
    if let Err(e) = app.state::<crate::db::Db>().run(|c| remove_always(c, key)) {
        eprintln!("grants: remove failed: {e}");
    }
    #[cfg(target_os = "macos")]
    crate::menu::sync_always(app);
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use Level::*;
    use Verdict as V;

    // Tests that clear or count the shared session set run one at a time (agent.rs's Stop test too:
    // Stop clears session grants).
    pub(crate) static SERIAL: Mutex<()> = Mutex::new(());

    fn key(s: &str) -> Option<String> {
        origin_key(&Url::parse(s).unwrap())
    }

    // Fix round 2, race 1: the grant's live check pauses (the gap), the job ends meanwhile. The
    // cleanup waits for the insert, so no grant of the ended job is left either way.
    #[test]
    fn job_grant_never_outlives_its_job() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        for end_first in [false, true] {
            let origin = format!("https://race{end_first}.test:443");
            let ended = Arc::new(AtomicBool::new(end_first));
            let (o, e) = (origin.clone(), ended.clone());
            let t = std::thread::spawn(move || {
                insert_if(&o, 4242, false, || {
                    let live = !e.load(Ordering::SeqCst);
                    std::thread::sleep(std::time::Duration::from_millis(200));
                    live
                })
            });
            std::thread::sleep(std::time::Duration::from_millis(50));
            ended.store(true, Ordering::SeqCst);
            end_job(4242);
            let granted = t.join().unwrap();
            assert_eq!(granted, !end_first);
            assert!(!in_session(&origin), "a grant of the ended job was left (end first: {end_first})");
        }
    }

    #[test]
    fn origin_keys() {
        assert_eq!(key("https://Example.COM/a?b#c").as_deref(), Some("https://example.com:443"));
        assert_eq!(key("http://example.com/").as_deref(), Some("http://example.com:80"));
        assert_eq!(key("https://example.com:8443/x").as_deref(), Some("https://example.com:8443"));
        assert_eq!(key("https://user:pw@example.com/").as_deref(), Some("https://example.com:443"), "no user info in the key");
        assert_eq!(key("http://127.0.0.1:9/").as_deref(), Some("http://127.0.0.1:9"));
        assert_eq!(key("http://[::1]:8080/").as_deref(), Some("http://[::1]:8080"));
        assert_eq!(key("https://bücher.de/").as_deref(), Some("https://xn--bcher-kva.de:443"), "punycode, so look-alikes show");
        assert_ne!(key("https://example.com/"), key("http://example.com/"), "scheme is part of the key");
        assert_eq!(key("https://example.com./x").as_deref(), Some("https://example.com.:443"), "the exact host is the key");
        assert_ne!(key("https://example.com./x"), key("https://example.com/"), "a trailing dot is another origin");
        assert!(trailing_dot(&Url::parse("https://example.com./").unwrap()));
        assert!(!trailing_dot(&Url::parse("https://example.com/").unwrap()) && !trailing_dot(&Url::parse("http://127.0.0.1./").unwrap()));
        assert_eq!(key("http://127.0.0.1./").as_deref(), Some("http://127.0.0.1:80"), "the URL parser already makes this an IP");
        let shown = |s: &str| display_origin(&Url::parse(s).unwrap());
        assert_eq!(shown("https://Example.com.:443/a").as_deref(), Some("https://example.com."));
        assert_eq!(shown("https://example.com:8443/").as_deref(), Some("https://example.com:8443"));
        assert_eq!(shown("http://[::1]:80/").as_deref(), Some("http://[::1]"));
        assert_ne!(key("https://example.com/"), key("https://www.example.com/"), "subdomains are separate");
        for bad in ["file:///etc/passwd", "data:text/html,hi", "about:blank", "tauri://localhost/", "javascript:alert(1)", "blob:https://example.com/1"] {
            assert_eq!(key(bad), None, "{bad}");
        }
    }

    // 02/12/26: grants are keyed by the registrable name; anything odd keeps its exact origin.
    #[test]
    fn site_keys() {
        for (o, want) in [
            ("https://shop.example.com:443", "https://example.com"),
            ("https://example.com:8443", "https://example.com"),
            ("https://a.b.example.co.uk:443", "https://example.co.uk"),
            ("https://alice.github.io:443", "https://alice.github.io"),
            ("http://shop.example.com:80", "http://shop.example.com:80"),
            ("https://127.0.0.1:443", "https://127.0.0.1:443"),
            ("https://router.lan:443", "https://router.lan:443"),
            ("https://session.selftest.invalid:443", "https://session.selftest.invalid:443"),
            ("https://foo.notarealtld:443", "https://foo.notarealtld:443"),
            ("https://example.com.:443", "https://example.com.:443"),
            ("https://co.uk:443", "https://co.uk:443"),
            ("iron:", "iron:"),
            ("junk", "junk"),
        ] {
            assert_eq!(site_key(o), want, "{o}");
        }
        assert_eq!(display_key("https://example.com"), "example.com");
        assert_eq!(display_key("https://shop.example.com:443"), "https://shop.example.com");
        // The new-site bar names what the grant covers.
        let shown = |s: &str| granted_shown(&Url::parse(s).unwrap());
        assert_eq!(shown("https://shop.example.com/a?b"), "example.com and its subdomains");
        assert_eq!(shown("https://example.com:8443/"), "example.com and its subdomains");
        assert_eq!(shown("https://router.lan/"), "https://router.lan");
        assert_eq!(shown("https://127.0.0.1:8443/"), "https://127.0.0.1:8443");
        assert_eq!(shown("http://shop.example.com/"), "http://shop.example.com");
        // A subdomain's grant covers the whole site; another site is not covered.
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        assert!(insert_if("https://shop.site-key.com:443", 31, false, || true));
        assert!(in_session("https://pay.site-key.com:443") && in_session("https://site-key.com:443"));
        assert!(!in_session("https://site-key.org:443") && !in_session("https://othersite-key.com:443"));
        // 02/12/26 review: a grant counts only for the job that made it.
        assert!(in_session_for("https://pay.site-key.com:443", 31));
        assert!(!in_session_for("https://pay.site-key.com:443", 0), "a task's grant does not cover an outside client");
        assert!(!in_session_for("https://pay.site-key.com:443", 32), "nor another task");
        assert!(insert_if("https://outside.site-key.net:443", 0, false, || true));
        assert!(in_session_for("https://outside.site-key.net:443", 0));
        assert!(!in_session_for("https://outside.site-key.net:443", 31), "an outside grant does not cover a task");
        session().retain(|(o, ..)| o != "https://site-key.net");
        end_job(31);
        assert!(!in_session("https://pay.site-key.com:443"), "a job's grant ends with its job");
    }

    #[test]
    fn site_rows() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("iron-siterows-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let c = crate::db::open(dir.join("t.db")).unwrap();
        // Always allow on shop.example.com saves the site row; it covers pay.example.com.
        save_pending(&c, "https://shop.example.com:443", 5).unwrap();
        assert!(promote(&c, "https://shop.example.com:443", 5).unwrap());
        assert_eq!(saved(&c, "https://pay.example.com:443").unwrap(), Some(Act));
        assert_eq!(always_list(&c).unwrap(), vec!["https://example.com".to_string()]);
        // A `never` on one exact origin still wins over the site's Always.
        c.execute("INSERT INTO permissions VALUES ('https://bad.example.com:443', 'agent', 'never', 1)", []).unwrap();
        assert_eq!(saved(&c, "https://bad.example.com:443").unwrap(), Some(Never));
        // An older exact-origin Always still counts and can be removed.
        c.execute("INSERT INTO permissions VALUES ('https://old.org:443', 'agent', 'act', 1)", []).unwrap();
        assert_eq!(saved(&c, "https://old.org:443").unwrap(), Some(Act));
        assert_eq!(always_list(&c).unwrap().len(), 2);
        // Removing takes only an `act` row.
        assert!(!remove_always(&c, "https://bad.example.com:443").unwrap());
        assert!(remove_always(&c, "https://example.com").unwrap());
        assert_eq!(saved(&c, "https://pay.example.com:443").unwrap(), None, "removed: the site asks again");
        assert_eq!(saved(&c, "https://bad.example.com:443").unwrap(), Some(Never));
        drop(c);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decision_table() {
        // (https, saved, session, risky) -> verdict
        let table = [
            // https, nothing saved
            (true, None, false, false, V::NewSite),
            (true, None, false, true, V::NewSite),
            (true, None, true, false, V::Act),
            (true, None, true, true, V::Ask),
            // https, saved
            (true, Some(Act), false, false, V::Act),
            (true, Some(Act), false, true, V::Ask),
            (true, Some(Ask), false, false, V::Ask),
            (true, Some(Ask), true, false, V::Ask),
            (true, Some(Never), false, false, V::Refuse),
            (true, Some(Never), true, false, V::Refuse),
            // http asks every time, whatever is saved or granted, except never
            (false, None, false, false, V::Ask),
            (false, None, true, false, V::Ask),
            (false, Some(Act), false, false, V::Ask),
            (false, Some(Act), true, false, V::Ask),
            (false, Some(Ask), false, false, V::Ask),
            (false, Some(Never), false, false, V::Refuse),
        ];
        for (https, saved, session, risky, want) in table {
            assert_eq!(decide(https, saved, session, risky), want, "{https} {saved:?} {session} {risky}");
        }
    }

    // Let Claude Visit Any Site: which addresses it grants, and that off ends only its own grants.
    #[test]
    fn any_site_switch() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let u = |s: &str| Url::parse(s).unwrap();
        let new = |https| decide(https, None, false, false);
        // On: a new https site is granted; with the grant a plain action acts.
        assert!(auto_grants(true, new(true), &u("https://shop.example.com/a?b"), false));
        assert_eq!(decide(true, None, true, false), V::Act);
        // A risky action on a switch-granted site still asks.
        assert_eq!(decide(true, None, true, true), V::Ask);
        // Off: nothing is granted.
        assert!(!auto_grants(false, new(true), &u("https://shop.example.com/"), false));
        // A blocked site stays blocked, an `ask` site asks, http asks: none is a new site.
        assert_eq!(decide(true, Some(Never), false, false), V::Refuse);
        assert!(!auto_grants(true, V::Refuse, &u("https://blocked.example.com/"), false));
        assert!(!auto_grants(true, V::Ask, &u("https://ask.example.com/"), false));
        assert_eq!(new(false), V::Ask, "http is never a new site, so it asks");
        assert!(!auto_grants(true, V::NewSite, &u("http://example.com/"), false), "http never auto");
        // A commit in a tab already frozen asks.
        assert!(!auto_grants(true, V::NewSite, &u("https://example.com/"), true));
        // IPs, localhost, .local, one label and a trailing dot ask as before.
        for odd in [
            "https://127.0.0.1/", "https://[::1]/", "https://10.0.0.1:8443/", "https://0x7f.1/", "https://localhost/", "https://a.localhost/", "https://printer.local/", "https://intranet/",
            "https://example.com./", "https://router.lan/", "https://wiki.corp.internal/", "https://nas.home.arpa/", "https://x.corp/", "https://a.test/", "https://iron.selftest.invalid/",
            "https://abc.onion/", "https://foo.notarealtld/", "https://co.uk/", "https://com/", "https://my.home/", "https://1.0.0.127.in-addr.arpa/",
        ] {
            assert!(!auto_ok(&u(odd)), "{odd}");
        }
        for ok in ["https://example.com/", "https://xn--bcher-kva.de/", "https://a.b.example.co.uk:8443/"] {
            assert!(auto_ok(&u(ok)), "{ok}");
        }
        // Off ends the switch's grants (a job's too) and keeps Ali's own.
        let yes = || true;
        ANYSITE.store(true, Ordering::SeqCst);
        assert!(insert_if("https://sw.test:443", 0, true, yes) && insert_if("https://swjob.test:443", 9, true, yes) && insert_if("https://mine.test:443", 0, false, yes));
        assert!(insert_if("https://swboth.test:443", 0, true, yes) && insert_if("https://swboth.test:443", 0, false, yes));
        switch_off(&ANYSITE, &FULL);
        assert!(!anysite());
        assert!(!in_session("https://sw.test:443") && !in_session("https://swjob.test:443"));
        assert!(in_session("https://mine.test:443") && in_session("https://swboth.test:443"), "Ali's own grants stay");
        // A job's switch grant also ends with the job.
        ANYSITE.store(true, Ordering::SeqCst);
        assert!(insert_if("https://swjob2.test:443", 11, true, yes));
        end_job(11);
        assert!(!in_session("https://swjob2.test:443"));
        switch_off(&ANYSITE, &FULL);
        session().retain(|(o, ..)| o != "https://mine.test:443" && o != "https://swboth.test:443");
    }

    // Let Claude Act Without Asking off: the switch grants stay while the other switch (Any Site) is
    // still on, and go once both are off. Local flags: the real FULL is never set in unit tests.
    #[test]
    fn switch_grants_end_when_both_switches_are_off() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let (full, any) = (AtomicBool::new(true), AtomicBool::new(true));
        assert!(insert_if("https://both-on.test:443", 0, true, || true) && insert_if("https://mine-both.test:443", 0, false, || true));
        switch_off(&full, &any);
        assert!(!full.load(Ordering::SeqCst) && in_session("https://both-on.test:443"), "Any Site still on: its grants stay");
        switch_off(&any, &full);
        assert!(!in_session("https://both-on.test:443") && in_session("https://mine-both.test:443"), "both off: switch grants go, Ali's stay");
        session().retain(|(o, ..)| o != "https://mine-both.test:443");
    }

    // The page-change path: memory only, held back by `never` and `ask` rows, and one step with the freeze.
    #[test]
    fn page_change_keeps_loading_only_when_safe() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let u = |s: &str| Url::parse(s).unwrap();
        let site = u("https://shop.example.com/a");
        ANYSITE.store(true, Ordering::SeqCst);
        *held() = None;
        assert!(!keeps_loading(&site, false), "no held copy: nothing keeps loading");
        *held() = Some(BTreeMap::new());
        assert!(keeps_loading(&site, false));
        assert!(!keeps_loading(&site, true), "a tab already frozen stops and asks");
        assert!(!keeps_loading(&u("http://shop.example.com/"), false) && !keeps_loading(&u("https://router.lan/"), false));
        assert!(!blocked_now(&site) && nav_refusal(&site).is_none());
        note_level("https://shop.example.com:443", Never);
        assert!(!keeps_loading(&site, false), "a blocked site stops at commit");
        assert!(blocked_now(&u("https://shop.example.com/any?q")) && !blocked_now(&u("http://shop.example.com/")), "the exact origin only");
        note_level("https://shop.example.com:443", Ask);
        assert!(!keeps_loading(&site, false), "an ask site stops at commit");
        assert!(!blocked_now(&site), "an ask site is not cancelled before its request");
        note_level("https://shop.example.com:443", Act);
        assert!(keeps_loading(&site, false) && !blocked_now(&site));
        ANYSITE.store(false, Ordering::SeqCst);
        assert!(!keeps_loading(&site, false), "switch off: stops");
        // The grant needs the freeze lifted, the switch on and no Stop, all in one step.
        ANYSITE.store(true, Ordering::SeqCst);
        let o = "https://pc.test:443";
        assert!(!grant_unfreeze(o, 0, || false) && !in_session(o), "an older freeze: no grant");
        let mut ran = false;
        ANYSITE.store(false, Ordering::SeqCst);
        assert!(!grant_unfreeze(o, 0, || {
            ran = true;
            true
        }));
        assert!(!ran && !in_session(o), "switch off: the tab is not even unfrozen");
        // Switch off while a grant waits on the lock: it lands before the cleanup (and goes) or not at all.
        ANYSITE.store(true, Ordering::SeqCst);
        let t = std::thread::spawn(move || {
            grant_unfreeze("https://race.pc.test:443", 0, || {
                std::thread::sleep(std::time::Duration::from_millis(200));
                true
            })
        });
        std::thread::sleep(std::time::Duration::from_millis(50));
        switch_off(&ANYSITE, &FULL);
        let _ = t.join().unwrap();
        assert!(!in_session("https://race.pc.test:443"), "a switch grant outlived the switch");
        *held() = None;
    }

    #[test]
    fn claude_tab_navigations_refused_before_the_request() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let u = |s: &str| Url::parse(s).unwrap();
        *held() = Some(BTreeMap::from([("https://example.com:443".to_string(), Never), ("https://ask.example.com:443".to_string(), Ask)]));
        assert!(nav_refusal(&u("https://example.com/a")).is_some(), "blocked");
        assert!(nav_refusal(&u("https://example.com./a")).is_some(), "a trailing dot never dodges the block");
        assert!(nav_refusal(&u("http://other.org./")).is_some() && nav_refusal(&u("https://www.example.com./")).is_some(), "any trailing dot");
        assert_eq!(nav_refusal(&u("https://ask.example.com/")), None, "ask sites stop at commit instead");
        assert_eq!(nav_refusal(&u("https://www.example.com/")), None);
        assert_eq!(nav_refusal(&u("http://127.0.0.1./")), None, "the parser already makes this an IP");
        *held() = None;
        assert_eq!(nav_refusal(&u("https://www.example.com/")), Some(NOT_LOADED), "no site list: fail closed");
        assert_eq!(nav_refusal(&u("about:blank")), None);
        assert_eq!(nav_refusal(&u("data:text/html,hi")), None);
    }

    #[test]
    fn held_rows_load_from_the_table() {
        let dir = std::env::temp_dir().join(format!("iron-held-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let c = crate::db::open(dir.join("t.db")).unwrap();
        for (o, d) in [("https://n.com:443", "never"), ("https://a.com:443", "ask"), ("https://y.com:443", "act"), ("https://p.com:443", "pending"), ("https://odd.com:443", "yes")] {
            c.execute("INSERT INTO permissions VALUES (?1, 'agent', ?2, 1)", [o, d]).unwrap();
        }
        c.execute("INSERT INTO permissions VALUES ('https://cam.com:443', 'camera', 'never', 1)", []).unwrap();
        let got: Vec<(String, Level)> = read_held(&c).unwrap().into_iter().collect();
        let want = [("https://a.com:443", Ask), ("https://n.com:443", Never), ("https://odd.com:443", Never)].map(|(o, l)| (o.to_string(), l));
        assert_eq!(got, want);
        drop(c);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn any_site_row() {
        let dir = std::env::temp_dir().join(format!("iron-anysite-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let c = crate::db::open(dir.join("t.db")).unwrap();
        assert!(!read_anysite(&c).unwrap(), "off by default");
        write_anysite(&c, true, 1).unwrap();
        assert!(read_anysite(&c).unwrap());
        assert_eq!(saved(&c, ANYSITE_ORIGIN).unwrap(), None, "the switch row is never a grant");
        write_anysite(&c, false, 2).unwrap();
        assert!(!read_anysite(&c).unwrap());
        c.execute("UPDATE permissions SET decision = 'ON' WHERE kind = ?1", [ANYSITE_KIND]).unwrap();
        assert!(!read_anysite(&c).unwrap(), "an odd value reads as off");
        drop(c);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn levels_round_trip_and_unknown_is_never() {
        for l in [Act, Ask, Never] {
            assert_eq!(Level::parse(l.as_str()), l);
        }
        for junk in ["", "ACT", "allow", "act "] {
            assert_eq!(Level::parse(junk), Never, "{junk:?}");
        }
    }

    #[test]
    fn store() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("iron-grants-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let c = crate::db::open(dir.join("t.db")).unwrap();
        let o = "https://example.com:443";
        assert_eq!(saved(&c, o).unwrap(), None);
        save(&c, o, Act, 1).unwrap();
        assert_eq!(saved(&c, o).unwrap(), Some(Act));
        save(&c, o, Never, 2).unwrap();
        assert_eq!(saved(&c, o).unwrap(), Some(Never), "a second save replaces the first");
        // A pending row never replaces a saved level, and is not promoted over it.
        save_pending(&c, o, 3).unwrap();
        assert_eq!(saved(&c, o).unwrap(), Some(Never), "pending keeps a saved level");
        assert!(!promote(&c, o, 3).unwrap());
        assert_eq!(saved(&c, o).unwrap(), Some(Never));
        // Two-phase Always: pending reads as no grant; only its own stamp promotes it.
        let p = "https://pending.com:443";
        save_pending(&c, p, 10).unwrap();
        assert_eq!(saved(&c, p).unwrap(), None, "a pending row is not a grant (a crash here leaves a new site)");
        assert_eq!(decide(true, saved(&c, p).unwrap(), false, false), V::NewSite);
        save_pending(&c, p, 11).unwrap();
        assert!(!promote(&c, p, 10).unwrap(), "an older write cannot promote a newer one's row");
        assert_eq!(saved(&c, p).unwrap(), None);
        assert!(promote(&c, p, 11).unwrap());
        assert_eq!(saved(&c, p).unwrap(), Some(Act));
        save_pending(&c, p, 12).unwrap();
        assert_eq!(saved(&c, p).unwrap(), Some(Act), "a later pending write does not undo a grant");
        assert!(save_pending(&c, "http://example.com:80", 13).is_err(), "http is never saved");
        assert!(save(&c, "http://example.com:80", Act, 3).is_err(), "http is never saved");
        assert_eq!(saved(&c, "http://example.com:80").unwrap(), None);
        // Another kind on the same origin is not an agent grant.
        c.execute("INSERT INTO permissions VALUES ('https://other.com:443', 'camera', 'act', 1)", []).unwrap();
        assert_eq!(saved(&c, "https://other.com:443").unwrap(), None);
        c.execute("INSERT INTO permissions VALUES ('https://odd.com:443', 'agent', 'yes', 1)", []).unwrap();
        assert_eq!(saved(&c, "https://odd.com:443").unwrap(), Some(Never), "an unknown value fails closed");
        drop(c);
        let _ = std::fs::remove_dir_all(&dir);
        let yes = || true;
        assert!(!insert_if("http://example.com:80", 0, false, yes));
        assert!(insert_if("https://session.test:443", 0, false, yes));
        assert!(in_session("https://session.test:443"));
        assert!(!insert_if("https://dead.test:443", 0, false, || false), "a stopped call grants nothing");
        // A job's grant ends with the job; another's stays.
        assert!(insert_if("https://job.test:443", 7, false, yes) && insert_if("https://both.test:443", 7, false, yes) && insert_if("https://both.test:443", 0, false, yes));
        end_job(8);
        assert!(in_session("https://job.test:443"));
        end_job(7);
        assert!(!in_session("https://job.test:443") && in_session("https://both.test:443"));
        clear_session();
        assert!(!in_session("https://session.test:443") && !in_session("https://both.test:443"), "Stop clears session grants");
    }
}
