//! App links (02/12/26): a page's link, redirect, frame or window.open to an address that is not a
//! web page (mailto:, discord:, zoommtg:, tel:) goes to the Mac app that owns it, after Ali says yes.
//!
//! The tab's navigation policy (tabs.rs) cancels every such load in WebKit and calls `request`.
//! tabs.rs `app_link_attempt` sorts the attempt (`How`): a followed link on the top page right after
//! Ali's click may use an Always allow; any other attempt after his click asks with no checkbox; a
//! frame (or another view, such as an opener driving its popup) names its own site and never uses
//! Always allow (no known site: refused); a server redirect names the redirecting site, never uses
//! Always allow; with no click, only the top page's own load asks, once per page, once in all tabs
//! until Ali's next click or key press (`NOCLICK_SPENT`), and not from a site cancelled twice lately
//! (`QUOTA`). A link typed in the address bar asks too (`typed`). Claude's tabs and hidden pages never
//! ask. A blocked kind (`NEVER`), a blocked app (`NEVER_APPS`) and a link no app opens do nothing.
//! The question always shows the link (cut, cleaned; with its query for kinds off the Always list)
//! and the app, has Cancel as its default button, and ends when its tab closes or commits a new page.
//! Always allow is offered only for common kinds (`BOX`), kept per (site, kind) with the app's bundle
//! id in the `permissions` table, used only while the same app opens that kind, and listed under
//! History > Allowed App Links, where a click removes it. The hand-off opens the link with the exact
//! app shown, after a last look at the tab on the main thread, never through a shell.
//! Logs carry the kind and the site only: these addresses often carry sign-in codes.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager, Url};

/// Rows in the `permissions` table: origin "iron:applink:<scheme>:<site origin key>", decision the
/// bundle id of the app that was shown.
const KIND: &str = "app_link";
const PREFIX: &str = "iron:applink:";
/// The longest app link Iron hands over.
const MAX_URL: usize = crate::nav::MAX_INPUT;
/// What Claude's click result says when its tab's page tried one (agent_tools.rs `finish`).
pub const AGENT_REFUSED: &str = "The page tried to open an app (a link that is not http or https). App links are not allowed in Claude's tabs, so Iron did not open it.";

/// Not app links: the web's own and Iron's own schemes. The tab loads or refuses these as before.
const WEB: &[&str] = &["http", "https", "about", "blob", "data", "file", "javascript", "tauri", "ipc", "asset"];

/// Never handed to an app, with or without a question: handlers that run commands or scripts,
/// connect to or mount another computer, or open system settings, with no question of their own
/// (DECISIONS 02/12/26). The Windows ones are for Phase 2c.
const NEVER: &[&str] = &[
    "applescript",
    "x-man-page",
    "help",
    "x-help-action",
    "shortcuts",
    "workflow",
    "ssh",
    "telnet",
    "x-apple.systempreferences",
    "smb",
    "afp",
    "nfs",
    "cifs",
    "ftp",
    "ftps",
    "sftp",
    "vnc",
    "rdp",
    "ms-msdt",
    "search-ms",
    "search",
    "ms-officecmd",
];

/// The only kinds Always allow is offered for: common apps whose links only open a chat, a call, a
/// meeting, a store page or a document. Every other kind asks every time.
const BOX: &[&str] = &[
    "mailto", "tel", "facetime", "facetime-audio", "discord", "slack", "zoommtg", "zoomus", "msteams", "tg", "whatsapp", "spotify", "itms-apps", "macappstore", "notion", "figma",
];

/// Apps a link is never handed to, whatever its kind: they run commands or scripts, connect to
/// another computer or change settings (bundle ids read on this Mac with mdls, 02/12/26; iTerm's
/// from its own docs, not installed here).
const NEVER_APPS: &[&str] = &[
    "com.apple.Terminal",
    "com.apple.ScriptEditor2",
    "com.apple.shortcuts",
    "com.apple.Automator",
    "com.apple.ScreenSharing",
    "com.apple.NetAuthAgent",
    "com.apple.systempreferences",
    "com.googlecode.iterm2",
];

/// The per-site memory: QUOTA_CANCELS Cancels of no-click questions from one site in QUOTA_WINDOW,
/// and that site asks no more with no click until Iron quits.
const QUOTA_CANCELS: usize = 2;
const QUOTA_WINDOW: Duration = Duration::from_secs(600);

/// Is `u` an app link (any scheme that is not the web's or Iron's)? Blocked ones too: `request`
/// refuses those.
pub fn is_app_link(u: &Url) -> bool {
    !WEB.contains(&u.scheme())
}

/// May a link of this scheme ever be handed over?
fn allowed_scheme(scheme: &str) -> bool {
    !NEVER.contains(&scheme) || control("noblock")
}

/// May Always allow be offered or used for this kind?
fn box_scheme(scheme: &str) -> bool {
    #[cfg(feature = "selftest")]
    if scheme == test::SCHEME || control("anybox") {
        return true;
    }
    BOX.contains(&scheme)
}

fn note(msg: &str) {
    crate::crumbs::note("applink", msg);
}

/// What the app link rules need to know about one navigation (tabs.rs fills it from WebKit).
#[derive(Clone, Debug, Default)]
pub struct Nav {
    /// The top frame asked (WebKit's source frame).
    pub main: bool,
    /// The top frame is the one being sent there (not a frame, not a new window).
    pub top_load: bool,
    /// A followed link (WebKit's LinkActivated), not a script's own navigation or a new window.
    pub link: bool,
    /// The asking frame's web origin as an address, or None if it has no known site.
    pub source: Option<Url>,
}

/// An attempt tabs.rs let through: the page, its commit count, how it may go, and who asks.
#[derive(Clone, Debug)]
pub struct Attempt {
    pub page: String,
    pub commits: u32,
    pub how: How,
    /// A frame (or another view) asked: its origin as shown, or None when not known.
    pub asker: Option<String>,
    /// A server redirect from this web address (not the page) led here.
    pub via: Option<Url>,
}

/// How an app link attempt may go (tabs.rs `app_link_attempt`, or the address bar).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum How {
    /// A followed link on the top page right after Ali's click: Always allow is used and offered.
    Click,
    /// Any other attempt by the top page right after Ali's click: asks, no Always allow.
    Gestured,
    /// A frame asked right after Ali's click: asks, naming the frame's site, no Always allow.
    Frame,
    /// The top page's own load with no click (a sign-in or "launching" page): asks at most once per
    /// page and within the per-site limit, with no Always allow, never opens by itself.
    NoClick,
    /// Ali typed it in the address bar.
    Typed,
}

/// The app macOS would open a link with.
#[derive(Clone, Debug, PartialEq)]
pub struct Handler {
    pub name: String,
    /// The app's own path: the hand-off opens the link with exactly this app.
    pub path: String,
    pub bundle: Option<String>,
}

/// A page in tab `id` asked for app link `u`. Called from the tab's navigation policy or its
/// new-window handler, on the main thread: it never waits here. The load is cancelled by the caller
/// whatever happens.
pub fn request(app: &AppHandle, id: u32, u: &Url, nav: &Nav) {
    #[cfg(feature = "selftest")]
    test::ATTEMPTS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let scheme = u.scheme().to_string();
    if !allowed_scheme(&scheme) {
        return note(&format!("refused a {scheme} link: that kind is never handed to an app"));
    }
    if u.as_str().len() > MAX_URL {
        return note(&format!("refused a {scheme} link: longer than {MAX_URL} characters"));
    }
    match crate::tabs::app_link_attempt(app, id, nav) {
        Ok(a) => spawn_decide(app, id, u, a),
        Err(why) => note(&format!("dropped a {scheme} link: {why}")),
    }
}

/// The address bar (main.rs `navigate`): Ali typed `input` in tab `id`. None when it is not an app
/// link ("<scheme>://..." with a scheme that is not the web's or Iron's): the normal parse goes on.
/// Some(Err) when it can never open; Some(Ok) once the question is on its way. Ali's typing is the
/// gesture; the blocked list still applies.
pub fn typed(app: &AppHandle, id: u32, input: &str) -> Option<Result<(), String>> {
    let s = input.trim();
    if control("notyped") || !s.contains("://") || s.len() > MAX_URL || s.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let u = Url::parse(s).ok().filter(is_app_link)?;
    #[cfg(feature = "selftest")]
    test::ATTEMPTS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let scheme = u.scheme().to_string();
    if !allowed_scheme(&scheme) {
        return Some(Err(format!("scheme not allowed: {scheme}")));
    }
    if handler(&u).is_none() {
        return Some(Err(format!("No app on this Mac opens {scheme} links.")));
    }
    let (page, commits) = match crate::tabs::app_link_typed(app, id) {
        Ok(p) => p,
        Err(why) => return Some(Err(why.into())),
    };
    spawn_decide(app, id, &u, Attempt { page, commits, how: How::Typed, asker: None, via: None });
    Some(Ok(()))
}

fn spawn_decide(app: &AppHandle, id: u32, u: &Url, a: Attempt) {
    let (app, url) = (app.clone(), u.clone());
    std::thread::spawn(move || {
        decide(&app, id, &url, &a);
        crate::tabs::app_link_done(&app, id);
    });
}

/// Some no-click question was shown since Ali's last click or key press (Chrome's rule): no more
/// until the next one, in any tab.
static NOCLICK_SPENT: AtomicBool = AtomicBool::new(false);

/// Ali clicked or pressed a key on a page, or typed an address (tabs.rs `gestured`, main.rs `navigate`).
pub fn real_input() {
    NOCLICK_SPENT.store(false, Ordering::SeqCst);
}

/// Who asks, as the question names it: the top site, or "<frame site> (inside <top site>)". None
/// when it cannot be named (no web page, or a frame with no known site): such an attempt is refused.
fn asker_text(how: How, top: Option<&str>, asker: Option<&str>) -> Option<String> {
    match how {
        How::Typed => Some(String::new()),
        How::Frame => {
            let (top, asker) = (top?, asker.filter(|a| !a.is_empty()).or_else(|| control("anyframe").then_some("a frame"))?);
            Some(if asker == top { top.to_string() } else { format!("{asker} (inside {top})") })
        }
        _ => top.map(str::to_string),
    }
}

/// Off the main thread: find the app, ask (unless always allowed), check the tab again on the main
/// thread, hand over with that app.
fn decide(app: &AppHandle, id: u32, url: &Url, a: &Attempt) {
    let (scheme, how) = (url.scheme(), a.how);
    let top = Url::parse(&a.page).ok().and_then(|p| Some((crate::grants::origin_key(&p)?, crate::grants::display_origin(&p)?, p.host_str()?.to_string())));
    // A server redirect: the redirecting site asks, and its site carries the no-click memory.
    let via = a.via.as_ref().and_then(|v| Some((crate::grants::display_origin(v)?, v.host_str()?.to_string())));
    let from = match (&a.via, &via) {
        (Some(_), None) => None,
        // The page is named too: a page can start a load that never commits (a 204) and then send itself
        // to the app, so the redirecting site alone could be a name the page picked.
        (_, Some(v)) => Some(match &top {
            Some(t) if !control("nofrom") => format!("{} (from {})", v.0, t.1),
            _ => v.0.clone(),
        }),
        _ => asker_text(how, top.as_ref().map(|t| t.1.as_str()), a.asker.as_deref()),
    };
    let Some(from) = from else {
        return note(&format!("refused a {scheme} link: the page or frame that asked has no known site"));
    };
    let quota_key = via.as_ref().map(|v| site_of(&v.1)).or_else(|| top.as_ref().map(|t| site_of(&t.2))).unwrap_or_default();
    if how == How::NoClick && quota_full(&quota_key) {
        return note(&format!("dropped a {scheme} link from {from}: that site's questions with no click were cancelled twice lately"));
    }
    let Some(h) = handler(url) else {
        return note(&format!("dropped a {scheme} link from {from}: no app opens it, or that app is never used"));
    };
    let boxable = box_scheme(scheme);
    let link = link_text(url, !boxable);
    // Always allow: only a followed link on the top page itself after a click (no redirect), a common
    // kind, an app with a bundle id, and (to use it) a grant for that same app.
    let boxed = (how == How::Click || (how == How::NoClick && control("noclickalways"))) && a.via.is_none() && boxable && h.bundle.is_some();
    let key = top.as_ref().map(|t| t.0.as_str());
    let granted = key.and_then(|k| granted(app, k, scheme));
    let auto = boxed && granted.is_some_and(|g| Some(&g) == h.bundle.as_ref() || control("anyapp"));
    let (open, always) = if auto {
        (true, false)
    } else {
        let text = if how == How::Typed { format!("You typed {link}") } else { format!("{from} wants to open {link}") };
        let check = boxed.then(|| format!("Always allow {from} to open {scheme} links"));
        // One no-click question until Ali's next click or key press, in all tabs.
        if how == How::NoClick && NOCLICK_SPENT.swap(true, Ordering::SeqCst) && !control("noglobal") {
            return note(&format!("dropped a {scheme} link from {from}: a question with no click was already shown since the last click"));
        }
        let answer = ask(app, id, &format!("Open {}?", h.name), &text, check.as_deref());
        if how == How::NoClick {
            quota_count(&quota_key, !matches!(answer, Some((true, _))));
        }
        match answer {
            Some((true, always)) => (true, always && boxed),
            _ => (control("cancelopens"), false),
        }
    };
    if !open {
        return note(&format!("{scheme} link from {from}: not opened"));
    }
    // The last look at the tab and the hand-off, in one step on the main thread.
    if !hand_checked(app, id, a.commits, url, &h.path) {
        return note(&format!("{scheme} link from {from}: the page changed or the tab is Claude's now, not opened"));
    }
    if let (true, Some(k), Some(b)) = (always, key, h.bundle.as_deref()) {
        save(app, k, scheme, b);
    }
    note(&format!("{scheme} link from {from}: handed to {}", h.name));
}

/// The link as the question shows it: the kind and the host or path start, cleaned, at most 60
/// characters ("discord://invite/abc", "mailto:a@b.com"); with `query` (kinds off the Always list) its
/// query too, at most 120.
fn link_text(u: &Url, query: bool) -> String {
    let s = match u.host_str() {
        Some(h) => format!("{}://{h}{}", u.scheme(), u.path()),
        None => format!("{}:{}", u.scheme(), u.path()),
    };
    let (s, max) = match u.query().filter(|_| query) {
        Some(q) => (format!("{s}?{q}"), 120),
        None => (s, 60),
    };
    let s = clean(&s, max + 1);
    if s.chars().count() > max { format!("{}\u{2026}", s.chars().take(max - 1).collect::<String>()) } else { s }
}

/// The app that opens `url`, or None (no app, Iron itself, or an app in `NEVER_APPS`).
fn handler(url: &Url) -> Option<Handler> {
    lookup(url).filter(|h| !h.name.is_empty() && (!h.bundle.as_deref().is_some_and(never_app) || control("noappblock") || control("noblock")))
}

fn never_app(bundle: &str) -> bool {
    NEVER_APPS.iter().any(|b| b.eq_ignore_ascii_case(bundle))
}

fn lookup(url: &Url) -> Option<Handler> {
    #[cfg(feature = "selftest")]
    if [test::SCHEME, test::OTHER_SCHEME, test::TERM_SCHEME].contains(&url.scheme()) || control("nolookup") {
        return Some(test::app(url.scheme()));
    }
    #[cfg(target_os = "macos")]
    return crate::mac::applinks::handler(url).map(|h| Handler { name: clean(&h.name, 60), ..h });
    #[cfg(not(target_os = "macos"))]
    {
        let _ = url;
        None // shortcut: Windows (Phase 2c) needs its own lookup and hand-off
    }
}

/// Text for the question: no control or direction characters, at most `max` characters.
fn clean(s: &str, max: usize) -> String {
    let bidi = |c: char| matches!(c, '\u{200e}' | '\u{200f}' | '\u{061c}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    s.chars().filter(|&c| !c.is_control() && !bidi(c)).take(max).collect::<String>().trim().to_string()
}

/// Ask Ali on tab `id`'s window. Some((open, always)); None if the question could not be shown.
fn ask(app: &AppHandle, id: u32, title: &str, text: &str, check: Option<&str>) -> Option<(bool, bool)> {
    #[cfg(feature = "selftest")]
    {
        let _ = app;
        test::ENDED.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
        test::SHOWN.lock().unwrap_or_else(|e| e.into_inner()).push(format!("{title} | {text} | {}", check.unwrap_or("")));
        // Waits like Ali would, unless the question is ended (`end_question`).
        let until = std::time::Instant::now() + Duration::from_millis(test::ASK_DELAY_MS.load(Ordering::SeqCst));
        while std::time::Instant::now() < until {
            if test::ENDED.lock().unwrap_or_else(|e| e.into_inner()).remove(&id) {
                test::ENDS.fetch_add(1, Ordering::SeqCst);
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        return test::ANSWERS.lock().unwrap_or_else(|e| e.into_inner()).pop_front().or(Some((false, false)));
    }
    #[cfg(all(not(feature = "selftest"), target_os = "macos"))]
    return crate::mac::applinks::ask(app, &format!("tab-{id}"), title, text, check);
    #[cfg(all(not(feature = "selftest"), not(target_os = "macos")))]
    {
        let _ = (app, id, title, text, check);
        None
    }
}

/// Tab `id` closed or committed a new page while its question was up: end the question (as Cancel).
pub fn end_question(app: &AppHandle, id: u32) {
    if control("noend") {
        return;
    }
    #[cfg(feature = "selftest")]
    {
        let _ = app;
        if !test::NO_END.load(Ordering::SeqCst) {
            test::ENDED.lock().unwrap_or_else(|e| e.into_inner()).insert(id);
        }
    }
    #[cfg(all(not(feature = "selftest"), target_os = "macos"))]
    crate::mac::applinks::end(app, &format!("tab-{id}"));
    #[cfg(all(not(feature = "selftest"), not(target_os = "macos")))]
    let _ = (app, id);
}

/// On the main thread, in one step: is tab `id` still on that page and still not Claude's or hidden?
/// Then hand `url` to the app at `app_path`. True if handed. A selftest build never opens anything: it
/// records the address and the app.
fn hand_checked(app: &AppHandle, id: u32, commits: u32, url: &Url, app_path: &str) -> bool {
    let (tx, rx) = std::sync::mpsc::channel();
    let (a, u, p) = (app.clone(), url.clone(), app_path.to_string());
    let sent = app.run_on_main_thread(move || {
        let ok = crate::tabs::app_link_still(&a, id, commits) || control("nostill");
        if ok {
            #[cfg(feature = "selftest")]
            for _ in 0..if control("twice") { 2 } else { 1 } {
                test::HANDED.lock().unwrap_or_else(|e| e.into_inner()).push(u.as_str().to_string());
                test::HANDED_APPS.lock().unwrap_or_else(|e| e.into_inner()).push(p.clone());
            }
            #[cfg(all(not(feature = "selftest"), target_os = "macos"))]
            crate::mac::applinks::open_with(&u, &p);
        }
        let _ = (&u, &p);
        let _ = tx.send(ok);
    });
    sent.is_ok() && rx.recv().unwrap_or(false)
}

// ---- The no-click limit, per site, memory only ----

#[derive(Default)]
struct Quota {
    asks: HashMap<String, Vec<(Instant, bool)>>,
    full: HashSet<String>,
}

static QUOTA: Mutex<Option<Quota>> = Mutex::new(None);

/// The site a limit counts for: the registrable domain (a subdomain is the same site).
fn site_of(host: &str) -> String {
    #[cfg(target_os = "macos")]
    return crate::mac::sitedata::site_key(host).unwrap_or_else(|| host.to_string());
    #[cfg(not(target_os = "macos"))]
    host.to_string()
}

fn quota_full(site: &str) -> bool {
    !control("noquota") && QUOTA.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|q| q.full.contains(site))
}

/// A no-click question from `site` was shown (`cancelled`: not opened).
fn quota_count(site: &str, cancelled: bool) {
    let now = Instant::now();
    let mut g = QUOTA.lock().unwrap_or_else(|e| e.into_inner());
    let q = g.get_or_insert_with(Quota::default);
    let list = q.asks.entry(site.to_string()).or_default();
    list.retain(|(at, _)| now.saturating_duration_since(*at) < QUOTA_WINDOW);
    list.push((now, cancelled));
    if over_quota(list) && q.full.insert(site.to_string()) {
        note("a site asked to open apps too often with no click: no more such questions from it until Iron quits");
    }
}

/// Pure: are these questions (inside the window) past the limit?
fn over_quota(list: &[(Instant, bool)]) -> bool {
    list.iter().filter(|(_, c)| *c).count() >= QUOTA_CANCELS
}

// ---- Always allow, per (site, kind), for one app ----

fn row(key: &str, scheme: &str) -> String {
    format!("{PREFIX}{scheme}:{key}")
}

/// (scheme, site origin key) of a row, or None for anything else.
fn parse_row(o: &str) -> Option<(String, String)> {
    let (scheme, key) = o.strip_prefix(PREFIX)?.split_once(':')?;
    let ok = !scheme.is_empty() && scheme.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"+.-".contains(&b));
    let key_ok = Url::parse(key).ok().and_then(|u| crate::grants::origin_key(&u)).is_some_and(|k| k == key);
    (ok && key_ok).then(|| (scheme.to_string(), key.to_string()))
}

/// The bundle id an Always allow for (site, kind) was given to, if any.
fn granted(app: &AppHandle, key: &str, scheme: &str) -> Option<String> {
    if control("noalways") {
        return None;
    }
    let db = app.state::<crate::db::Db>();
    db.run(|c| c.query_row("SELECT decision FROM permissions WHERE origin = ?1 AND kind = ?2", rusqlite::params![row(key, scheme), KIND], |r| r.get::<_, String>(0))).ok()
}

fn save(app: &AppHandle, key: &str, scheme: &str, bundle: &str) {
    let db = app.state::<crate::db::Db>();
    let r = db.run(|c| {
        c.execute(
            "INSERT INTO permissions (origin, kind, decision, updated_ms) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (origin, kind) DO UPDATE SET decision = excluded.decision, updated_ms = excluded.updated_ms",
            rusqlite::params![row(key, scheme), KIND, bundle, crate::db::now_ms()],
        )
    });
    if r.is_err() {
        note("could not save an Always allow");
    }
    #[cfg(target_os = "macos")]
    crate::menu::sync_app_links(app);
}

/// Every Always allow, as (scheme, site origin key), for the menu.
pub fn allowed(app: &AppHandle) -> Vec<(String, String)> {
    let db = app.state::<crate::db::Db>();
    db.run(|c| {
        let mut st = c.prepare("SELECT origin FROM permissions WHERE kind = ?1 ORDER BY origin")?;
        let rows = st.query_map([KIND], |r| r.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<Vec<String>>>()
    })
    .unwrap_or_default()
    .iter()
    .filter_map(|o| parse_row(o))
    .collect()
}

/// The menu's words for a row: "Stop https://example.com opening mailto links".
pub fn shown(scheme: &str, key: &str) -> String {
    let site = Url::parse(key).ok().and_then(|u| crate::grants::display_origin(&u)).unwrap_or_default();
    format!("Stop {site} opening {scheme} links")
}

/// The menu item id for a row.
pub fn menu_id(scheme: &str, key: &str) -> String {
    format!("{}{}", crate::menu::APPLINK_REMOVE, row(key, scheme))
}

/// History > Allowed App Links: a click removes that row (only Ali's click reaches here).
pub fn on_menu(app: &AppHandle, id: &str) {
    let Some(o) = id.strip_prefix(crate::menu::APPLINK_REMOVE) else { return };
    // Only a row still in the table: the id came from the menu, which may be older than the table.
    if let Some((scheme, key)) = parse_row(o).filter(|r| allowed(app).contains(r)) {
        let db = app.state::<crate::db::Db>();
        let _ = db.run(|c| c.execute("DELETE FROM permissions WHERE origin = ?1 AND kind = ?2", rusqlite::params![row(&key, &scheme), KIND]));
        note(&format!("removed an Always allow for {scheme} links"));
    }
    #[cfg(target_os = "macos")]
    crate::menu::sync_app_links(app);
}

/// Selftest negative controls: IRON_APPLINK_CONTROL=<name> turns one check off. Never in a normal build.
#[cfg(feature = "selftest")]
pub(crate) fn control(name: &str) -> bool {
    std::env::var("IRON_APPLINK_CONTROL").is_ok_and(|v| v == name)
}
#[cfg(not(feature = "selftest"))]
pub(crate) fn control(_: &str) -> bool {
    false
}

/// The selftest's seam: fake kinds with a fake app, the questions shown, scripted answers and the
/// hand-offs with the app they went to (a selftest build never opens an app).
#[cfg(feature = "selftest")]
pub mod test {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize};
    use std::sync::Mutex;
    /// A kind on the Always allow list (in selftest builds only).
    pub const SCHEME: &str = "ironselftest-app";
    /// A kind that is not: asks every time.
    pub const OTHER_SCHEME: &str = "ironselftest-other";
    /// A kind whose fake app is Terminal (blocked by bundle id).
    pub const TERM_SCHEME: &str = "ironselftest-term";
    pub const APP: &str = "Iron Test App";
    pub const APP_PATH: &str = "/Applications/Iron Test App.app";
    pub const OTHER_PATH: &str = "/Applications/Other Test App.app";
    /// The fake kinds now open with another app (another bundle id and path).
    pub static OTHER_APP: AtomicBool = AtomicBool::new(false);
    pub static ATTEMPTS: AtomicUsize = AtomicUsize::new(0);
    pub static SHOWN: Mutex<Vec<String>> = Mutex::new(Vec::new());
    /// (open, always) for the next questions; none left means Cancel.
    pub static ANSWERS: Mutex<VecDeque<(bool, bool)>> = Mutex::new(VecDeque::new());
    /// How long a question waits before its answer.
    pub static ASK_DELAY_MS: AtomicU64 = AtomicU64::new(0);
    pub static HANDED: Mutex<Vec<String>> = Mutex::new(Vec::new());
    pub static HANDED_APPS: Mutex<Vec<String>> = Mutex::new(Vec::new());
    /// Tabs whose question was ended (a commit or a close), and how many questions ended that way.
    pub static ENDED: Mutex<std::collections::BTreeSet<u32>> = Mutex::new(std::collections::BTreeSet::new());
    pub static ENDS: AtomicUsize = AtomicUsize::new(0);
    /// Questions are not ended (the line about the last look before the hand-off needs one that stays).
    pub static NO_END: AtomicBool = AtomicBool::new(false);

    pub fn app(scheme: &str) -> super::Handler {
        if scheme == TERM_SCHEME {
            return super::Handler { name: "Terminal".into(), path: "/System/Applications/Utilities/Terminal.app".into(), bundle: Some("com.apple.Terminal".into()) };
        }
        let other = OTHER_APP.load(std::sync::atomic::Ordering::SeqCst);
        let (name, path, bundle) = if other { ("Other Test App", OTHER_PATH, "dev.iron.selftest.other") } else { (APP, APP_PATH, "dev.iron.selftest.app") };
        super::Handler { name: name.into(), path: path.into(), bundle: Some(bundle.into()) }
    }

    /// Forget the no-click limits (each selftest line starts fresh).
    pub fn forget_quota() {
        *super::QUOTA.lock().unwrap_or_else(|e| e.into_inner()) = None;
        super::real_input();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn which_links_are_app_links() {
        for s in ["mailto:a@b.com", "discord://x", "zoommtg://zoom.us/join?confno=1", "tel:+15551234", "x-man-page://ls", "applescript://x"] {
            assert!(is_app_link(&Url::parse(s).unwrap()), "{s}");
        }
        for s in ["https://a.com/", "http://a.com/", "about:blank", "data:text/html,x", "blob:https://a.com/1", "file:///tmp/x", "javascript:void(0)", "tauri://localhost", "ipc://localhost"] {
            assert!(!is_app_link(&Url::parse(s).unwrap()), "{s}");
        }
    }

    #[test]
    fn blocked_kinds_and_the_always_list() {
        for s in ["applescript", "x-man-page", "help", "ssh", "smb", "afp", "vnc", "x-apple.systempreferences", "shortcuts", "search-ms"] {
            assert!(!allowed_scheme(s), "{s}");
        }
        for s in ["mailto", "tel", "facetime", "discord", "slack", "zoommtg", "tg", "msteams", "itms-apps"] {
            assert!(allowed_scheme(s), "{s}");
            assert!(box_scheme(s), "{s}");
        }
        for s in ["vscode", "x-grok", "someapp", "obsidian"] {
            assert!(!box_scheme(s), "{s} asks every time");
        }
    }

    #[test]
    fn rows_round_trip_and_junk_is_ignored() {
        let key = crate::grants::origin_key(&Url::parse("https://example.com/x").unwrap()).unwrap();
        assert_eq!(parse_row(&row(&key, "mailto")), Some(("mailto".into(), key.clone())));
        assert_eq!(parse_row("iron:applink:mailto:https://example.com"), None, "not an origin key (no port)");
        assert_eq!(parse_row("iron:applink:MAILTO:https://example.com:443"), None);
        assert_eq!(parse_row("iron:upload:1:2:/tmp"), None);
        assert_eq!(parse_row("iron:applink::https://example.com:443"), None);
    }

    #[test]
    fn text_is_cleaned_and_links_are_cut() {
        assert_eq!(clean("Discord", 60), "Discord");
        assert_eq!(clean("Ev\u{202e}il\napp", 60), "Evilapp");
        assert_eq!(clean(&"x".repeat(200), 60).len(), 60);
        assert_eq!(clean(" \u{200f} ", 60), "");
        let t = |s: &str| link_text(&Url::parse(s).unwrap(), false);
        assert_eq!(t("discord://invite/abc?code=SECRET"), "discord://invite/abc");
        assert_eq!(t("mailto:a@b.com?subject=x"), "mailto:a@b.com");
        let q = |s: &str| link_text(&Url::parse(s).unwrap(), true);
        assert_eq!(q("vscode://file/x?line=1"), "vscode://file/x?line=1", "off the Always list: the query shows");
        assert_eq!(q("vscode://file/x"), "vscode://file/x");
        let lq = q(&format!("someapp://x?{}", "q".repeat(300)));
        assert_eq!(lq.chars().count(), 120);
        assert!(lq.ends_with('\u{2026}'));
        let long = t(&format!("zoommtg://zoom.us/{}", "j".repeat(100)));
        assert_eq!(long.chars().count(), 60);
        assert!(long.ends_with('\u{2026}'));
        assert!(!t("tg://x/%E2%80%AEevil").contains('\u{202e}'), "stays percent-encoded");
    }

    #[test]
    fn who_asks() {
        let top = Some("https://a.com");
        assert_eq!(asker_text(How::Click, top, None).as_deref(), Some("https://a.com"));
        assert_eq!(asker_text(How::Frame, top, Some("https://ads.b.com")).as_deref(), Some("https://ads.b.com (inside https://a.com)"));
        assert_eq!(asker_text(How::Frame, top, Some("https://a.com")).as_deref(), Some("https://a.com"));
        assert_eq!(asker_text(How::Frame, top, None), None, "a frame with no known site is refused");
        assert_eq!(asker_text(How::Frame, top, Some("")), None);
        assert_eq!(asker_text(How::NoClick, None, None), None, "no web page");
        assert_eq!(asker_text(How::Typed, None, None).as_deref(), Some(""));
    }

    #[test]
    fn the_no_click_limit() {
        let now = Instant::now();
        assert!(!over_quota(&[(now, true)]));
        assert!(over_quota(&[(now, true), (now, true)]), "two Cancels");
        assert!(!over_quota(&[(now, false), (now, true), (now, false), (now, false)]), "Opens do not count");
    }

    #[test]
    fn blocked_apps() {
        for b in ["com.apple.Terminal", "com.apple.terminal", "com.apple.ScriptEditor2", "com.apple.shortcuts", "com.apple.ScreenSharing", "com.apple.NetAuthAgent", "com.apple.systempreferences", "com.googlecode.iterm2"] {
            assert!(never_app(b), "{b}");
        }
        for b in ["com.hnc.Discord", "com.apple.mail", "us.zoom.xos"] {
            assert!(!never_app(b), "{b}");
        }
    }
}
