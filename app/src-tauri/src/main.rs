// Iron: start, window, chrome webview, command wiring.
// Hide the console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod addrmenu;
mod agent;
mod agent_dev;
mod agent_tools;
mod applinks;
mod autoopen;
mod autofill;
mod bmbar;
mod bmhtml;
mod bmtools;
mod calc;
mod bookmarks;
mod borrow;
#[cfg(target_os = "macos")]
mod brave;
mod bucket;
mod claude;
mod cleardata;
mod confirm;
mod cosmetics;
mod crumbs;
// CRX and zip reading for Apple's extension (mac/crx.rs).
mod crxzip;
mod dark;
mod db;
mod downloads;
mod filters;
mod fullscreen;
mod grants;
mod hidden;
mod history;
mod home;
mod ipc_guard;
mod keywords;
mod links;
#[cfg(target_os = "macos")]
mod mac;
mod menu;
mod nav;
// The portable half of passwords (Phase 5 step 2): origin rule, code check, pipe messages.
mod passwords;
mod permissions;
#[cfg(target_os = "macos")]
mod reader;
mod profiles;
mod risk;
mod rulelog;
#[cfg(feature = "selftest")]
mod selftest;
// The selftest's stand-in for Google Chrome (mac/apw.rs's pipe), started under that name.
#[cfg(all(feature = "selftest", target_os = "macos"))]
mod fake_chrome;
mod overlay;
mod plat;
mod shotmask;
#[cfg(windows)]
mod winshot;
#[cfg(windows)]
mod wininput;
#[cfg(windows)]
mod wincap;
#[cfg(windows)]
mod wingif;
#[cfg(windows)]
mod winbrave;
#[cfg(windows)]
mod claudeweb;
#[cfg(windows)]
mod winpw;
mod session;
mod shield;
mod siteinfo;
mod sitezoom;
mod favicon;
mod sleep;
mod suggest;
mod settings;
mod websuggest;
mod sync;
mod sync_app;
mod tabs;
mod upload;
// User scripts and user CSS (Phase 7 item 3).
#[cfg(target_os = "macos")]
mod userscripts;
mod watchdog;
#[cfg(windows)]
mod win;
#[cfg(windows)]
mod winview;
mod wins;

use std::sync::atomic::{AtomicUsize, Ordering};
use tauri::{Manager, Webview, WindowEvent};

/// Held by every process spawn in Iron (claude.rs, brave.rs, mac/cookies.rs, mac/apw.rs, and the
/// selftest's sweep decoys). mac/apw.rs holds it from making its pipe until Chrome has started:
/// macOS has no pipe2, so for a moment that pipe could leak into a child forked by another thread.
static SPAWN: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub fn spawn_lock() -> std::sync::MutexGuard<'static, ()> {
    SPAWN.lock().unwrap_or_else(|e| e.into_inner())
}

// The counters below are read only by the selftest (cargo feature "selftest").
/// Navigations the chrome webview refused.
pub static CHROME_NAV_REFUSED: AtomicUsize = AtomicUsize::new(0);
/// Set once the chrome UI has finished loading.
pub static CHROME_LOADED: AtomicUsize = AtomicUsize::new(0);

// Every command: guard first, then check its own arguments.
// Commands are async so they run off the main thread (add_child waits for it).

#[tauri::command]
async fn list_tabs(webview: Webview) -> Result<tabs::Snapshot, String> {
    ipc_guard::guard(&webview)?;
    // The caller's own window's tabs (each window's chrome lists its own).
    let c = ipc_guard::caller_slot(&webview)?;
    let s = tabs::snapshot_win(webview.app_handle(), c.slot);
    // A window closed and rebuilt in the slot while the list was read: not this caller's list.
    if !ipc_guard::current(c) {
        return Err("no window".into());
    }
    Ok(s)
}

/// The chrome's channel for its own window's events (tab list, bars, picker). Iron sends a chrome's events
/// only there, never on Tauri's event bus, which any webview can listen to under any target. Chrome only.
#[tauri::command]
async fn chrome_events(webview: Webview, channel: tauri::ipc::Channel) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    ipc_guard::set_channel(&webview, channel)
}

#[tauri::command]
async fn new_tab(webview: Webview, url: Option<String>) -> Result<u32, String> {
    ipc_guard::guard(&webview)?;
    let slot = ipc_guard::caller_slot(&webview)?;
    match url {
        Some(s) => {
            applinks::real_input(); // Ali opened it (a tile, a bookmark): it may ask once with no click
            tabs::open_in(webview.app_handle(), keywords::parse(webview.app_handle(), &s)?, slot)
        }
        None => tabs::open_home_in(webview.app_handle(), slot),
    }
}

/// A double-click on empty toolbar or tab-strip space (the chrome checks the target). Does what System
/// Settings says a title-bar double-click does: zoom, minimize or nothing.
#[tauri::command]
async fn title_double_click(webview: Webview) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    let c = ipc_guard::caller_slot(&webview)?;
    #[cfg(target_os = "macos")]
    {
        mac::window::CLICKS.fetch_add(1, Ordering::SeqCst);
        let app = webview.app_handle().clone();
        let a = app.clone();
        // Checked again when it runs: a window closed and rebuilt in the slot meanwhile is not zoomed.
        app.run_on_main_thread(move || {
            if ipc_guard::current(c) {
                mac::window::apply(&a, c.slot, mac::window::read_action());
            }
        })
        .map_err(|e| e.to_string())?;
    }
    // Windows: a double-click on the tab strip maximizes or restores, as on a title bar.
    #[cfg(windows)]
    if ipc_guard::current(c) {
        let w = webview.window();
        let _ = if w.is_maximized().unwrap_or(false) { w.unmaximize() } else { w.maximize() };
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    let _ = c;
    Ok(())
}

/// Windows: the chrome's own window buttons (minimize, maximize, close) and the menu button, which
/// shows Iron's menu bar as one menu at (x, y) in the chrome. Never used on the Mac.
#[tauri::command]
async fn window_button(webview: Webview, action: String, x: f64, y: f64) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    let w = webview.window();
    let r = match action.as_str() {
        "min" => w.minimize(),
        "max" => {
            if w.is_maximized().unwrap_or(false) {
                w.unmaximize()
            } else {
                w.maximize()
            }
        }
        "close" => w.close(),
        "menu" => match webview.app_handle().menu() {
            Some(m) => w.popup_menu_at(&m, tauri::LogicalPosition::new(x, y)),
            None => Ok(()),
        },
        _ => return Err("unknown window button".into()),
    };
    r.map_err(|e| e.to_string())
}

/// Windows: show or hide the caller's window's claude.ai sidebar at its place (claudeweb.rs).
#[tauri::command]
async fn claude_web(webview: Webview, show: bool, x: f64, y: f64, w: f64, h: f64) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    #[cfg(windows)]
    {
        let slot = ipc_guard::caller_slot(&webview)?.slot;
        claudeweb::place(webview.app_handle(), slot, show, x, y, w, h)
    }
    #[cfg(not(windows))]
    {
        let _ = (show, x, y, w, h);
        Err("Not available on this system.".into())
    }
}

#[tauri::command]
async fn reopen_closed_tab(webview: Webview) -> Result<u32, String> {
    ipc_guard::guard(&webview)?;
    tabs::reopen_in(webview.app_handle(), ipc_guard::caller_slot(&webview)?)
}

/// Every chrome command that names a tab: the caller must be a chrome (ipc_guard), the id must not be
/// a hidden page, open or closed (tabs::chrome_tab), and the tab must be in the caller's own window
/// (multi-window: a chrome acts on its own window's tabs only).
fn tab_guard(webview: &Webview, id: u32) -> Result<(), String> {
    ipc_guard::guard(webview)?;
    tabs::chrome_tab(webview.app_handle(), id)?;
    own_tab(webview, id)
}

/// A gate for answers about the front window's tab (key menu, picker pick, save bar Save, pairing code,
/// typed text out): only a chrome (or popover) in the front window may send them. Returns its slot. The
/// cancels (picker Cancel, save bar Not now, pairing Cancel) are not gated: a refused cancel would keep
/// a held login alive, the wrong way to fail.
fn front_caller(webview: &Webview) -> Result<ipc_guard::Caller, String> {
    let c = ipc_guard::caller_slot(webview)?;
    if c.slot != wins::key() {
        return Err("not the front window".into());
    }
    Ok(c)
}

/// Is tab `id` in the caller's window? "no such tab" otherwise (the same answer as an unknown id).
fn own_tab(webview: &Webview, id: u32) -> Result<(), String> {
    let c = ipc_guard::caller_slot(webview)?;
    if tabs::in_win(webview.app_handle(), id, c.slot) && ipc_guard::current(c) {
        Ok(())
    } else {
        Err("no such tab".into())
    }
}

/// The same for commands the popover webview also uses (rule log, site info, QR, the bookmark card): a
/// chrome or the popover, an open tab id, in the caller's own window. Every command that takes a tab id
/// calls this or `tab_guard` (the test `tab_commands_check_their_tab` greps for it).
pub(crate) fn chrome_tab_cmd(webview: &Webview, id: u32) -> Result<(), String> {
    ipc_guard::guard_ui(webview)?;
    tabs::chrome_tab(webview.app_handle(), id)?;
    own_tab(webview, id)
}

#[tauri::command]
async fn close_tab(webview: Webview, id: u32) -> Result<(), String> {
    tab_guard(&webview, id)?;
    tabs::close(webview.app_handle(), id)
}

/// The speaker on a tab: mute it, or unmute it if it is muted (mac/audio.rs; the menu item does the same).
#[tauri::command]
async fn toggle_mute(webview: Webview, id: u32) -> Result<(), String> {
    tab_guard(&webview, id)?;
    tabs::toggle_muted(webview.app_handle(), id)
}

/// Drag a tab to a new place in the strip (the chrome's drop).
#[tauri::command]
async fn move_tab(webview: Webview, id: u32, index: usize) -> Result<(), String> {
    tab_guard(&webview, id)?;
    tabs::move_tab(webview.app_handle(), id, index)
}

/// The picture of a site icon (a data URL), for a host a tab's `fav` named.
#[tauri::command]
async fn favicon(webview: Webview, host: String) -> Result<Option<String>, String> {
    ipc_guard::guard(&webview)?;
    Ok(favicon::data_url(webview.app_handle(), &host))
}

#[tauri::command]
async fn switch_tab(webview: Webview, id: u32) -> Result<(), String> {
    tab_guard(&webview, id)?;
    tabs::switch(webview.app_handle(), id)
}

#[tauri::command]
async fn navigate(webview: Webview, id: u32, input: String, kind: Option<String>) -> Result<(), String> {
    tab_guard(&webview, id)?;
    // Ali's typing is his own input: the page it loads may ask about an app link once with no click.
    applinks::real_input();
    // A typed app link (discord://...) asks Ali and goes to its app, never loads in the tab.
    if let Some(r) = applinks::typed(webview.app_handle(), id, &input) {
        return r;
    }
    // `kind` says how Ali asked ("link" or "bookmark", for history only); none means he typed it.
    tabs::navigate_as(webview.app_handle(), id, keywords::parse(webview.app_handle(), &input)?, kind.as_deref().unwrap_or("typed"))
}

#[tauri::command]
async fn go_back(webview: Webview, id: u32) -> Result<(), String> {
    tab_guard(&webview, id)?;
    tabs::back(webview.app_handle(), id)
}

#[tauri::command]
async fn go_forward(webview: Webview, id: u32) -> Result<(), String> {
    tab_guard(&webview, id)?;
    tabs::forward(webview.app_handle(), id)
}

#[tauri::command]
async fn reload(webview: Webview, id: u32) -> Result<(), String> {
    tab_guard(&webview, id)?;
    tabs::reload(webview.app_handle(), id)
}

#[tauri::command]
async fn stop_load(webview: Webview, id: u32) -> Result<(), String> {
    tab_guard(&webview, id)?;
    tabs::stop(webview.app_handle(), id)
}

#[tauri::command]
async fn reset_zoom(webview: Webview, id: u32) -> Result<(), String> {
    tab_guard(&webview, id)?;
    tabs::zoom_reset(webview.app_handle(), id)
}

#[tauri::command]
async fn toggle_reader(webview: Webview, id: u32) -> Result<(), String> {
    tab_guard(&webview, id)?;
    tabs::reader_toggle(webview.app_handle(), Some(id))
}

// History, bookmarks and suggestions. Text limits are checked here, ids must be positive.

fn check_id(id: i64) -> Result<(), String> {
    if id > 0 {
        Ok(())
    } else {
        Err("bad id".into())
    }
}

fn check_query(query: &str) -> Result<(), String> {
    if query.chars().count() > history::MAX_QUERY {
        Err("search text too long".into())
    } else {
        Ok(())
    }
}

#[tauri::command]
async fn autofill(webview: Webview, typed: String) -> Result<Option<String>, String> {
    ipc_guard::guard(&webview)?;
    check_query(&typed)?;
    suggest::autofill(webview.app_handle(), &typed)
}

#[tauri::command]
async fn suggest(webview: Webview, query: String) -> Result<Vec<suggest::Suggestion>, String> {
    ipc_guard::guard(&webview)?;
    check_query(&query)?;
    suggest::run(webview.app_handle(), &query)
}

/// The calculator row was chosen (B7): work the typed sum out again here (the chrome's answer is never trusted)
/// and put the result on the clipboard. Chrome only.
#[tauri::command]
async fn copy_calc(webview: Webview, query: String) -> Result<String, String> {
    ipc_guard::guard(&webview)?;
    check_query(&query)?;
    let r = calc::answer(&query).ok_or("not a sum")?;
    #[cfg(target_os = "macos")]
    if !mac::pagemenu::pasteboard_set(&r) {
        return Err("could not copy".into());
    }
    Ok(r)
}

/// Search suggestions from the search engine (websuggest.rs). Chrome only. `tab` is the tab the chrome
/// saw when the key was pressed: Rust refuses if it is no longer the tab you look at. The policy
/// (setting, what may be sent) is all in Rust; this just runs it off the main thread.
#[tauri::command]
async fn web_suggest(webview: Webview, query: String, tab: Option<u32>) -> Result<websuggest::Answer, String> {
    ipc_guard::guard(&webview)?;
    if let Some(t) = tab {
        tab_guard(&webview, t)?;
    }
    // A gate: only the front window's chrome may send typed text out (its tab is the one Ali looks at).
    front_caller(&webview)?;
    let app = webview.app_handle().clone();
    // The query is never checked for length here: `answer` refuses what is too long (nothing is sent).
    tauri::async_runtime::spawn_blocking(move || websuggest::answer(&app, tab, &query)).await.map_err(|e| e.to_string())
}

/// The one-time question's answer (Some) or the saved state "ask", "on" or "off" (None). Chrome only.
#[tauri::command]
async fn web_suggest_setting(webview: Webview, choice: Option<bool>) -> Result<&'static str, String> {
    ipc_guard::guard(&webview)?;
    if let Some(on) = choice {
        websuggest::set(webview.app_handle(), on)?;
        #[cfg(target_os = "macos")]
        menu::sync_suggest(webview.app_handle());
    }
    Ok(websuggest::state_name())
}

#[tauri::command]
async fn list_history(webview: Webview, query: Option<String>, site: Option<String>) -> Result<Vec<history::Entry>, String> {
    ipc_guard::guard(&webview)?;
    let query = query.unwrap_or_default();
    check_query(&query)?;
    match site.filter(|s| !s.is_empty()) {
        Some(s) if s.len() > 255 => Err("site too long".into()),
        Some(s) => webview.state::<db::Db>().run(|c| history::list_site(c, &query, &s)),
        None => webview.state::<db::Db>().run(|c| history::list(c, &query)),
    }
}

/// Delete every page last visited on the local day (this Mac's clock) that holds `at_ms`.
#[tauri::command]
async fn delete_history_day(webview: Webview, at_ms: i64) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    check_id(at_ms)?;
    history::delete_day(webview.app_handle(), at_ms)
}

/// One page of visits, newest first (at most 500). `before_ms` and `before_id` are the last visit of
/// the page before: both or neither.
#[tauri::command]
async fn list_visits(webview: Webview, before_ms: Option<i64>, before_id: Option<i64>) -> Result<Vec<history::VisitEntry>, String> {
    ipc_guard::guard(&webview)?;
    let before = match (before_ms, before_id) {
        (None, None) => None,
        (Some(at), Some(id)) if at >= 0 => {
            check_id(id)?;
            Some((at, id))
        }
        _ => return Err("bad range".into()),
    };
    webview.state::<db::Db>().run(|c| history::list_visits(c, before))
}

/// Delete one visit. The id, the page and the time must all still match.
#[tauri::command]
async fn delete_visit(webview: Webview, id: i64, url_id: i64, at_ms: i64) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    check_id(id)?;
    check_id(url_id)?;
    if at_ms < 0 {
        return Err("bad time".into());
    }
    history::delete_visit_job(webview.app_handle(), id, url_id, at_ms)
}

#[tauri::command]
async fn delete_history(webview: Webview, id: i64, url: String) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    check_id(id)?;
    // The address is required: the row must still have it (ids are reused after a delete).
    if url.is_empty() || url.len() > nav::MAX_INPUT {
        return Err("bad address".into());
    }
    history::delete_entry(webview.app_handle(), id, Some(url))
}

#[tauri::command]
async fn clear_history(webview: Webview) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    history::clear_all(webview.app_handle())
}

#[tauri::command]
async fn add_bookmark(webview: Webview, url: String, title: String) -> Result<i64, String> {
    ipc_guard::guard(&webview)?;
    if url.len() > nav::MAX_INPUT || title.chars().count() > bookmarks::MAX_TITLE {
        return Err("address or title too long".into());
    }
    let parsed = tauri::Url::parse(&url).map_err(|_| "not a web address".to_string())?;
    tabs::check_target(webview.app_handle(), &parsed)?;
    // Page titles may hold control or bidi characters: dropped here, so `valid` (the same check sync
    // uses for incoming items) passes for any real page.
    let title = bookmarks::clean_title(if title.trim().is_empty() { &url } else { &title });
    bookmarks::valid(&url, &title)?;
    let id = webview.state::<db::Db>().run(|c| bookmarks::add(c, &url, &title, db::now_ms()))?;
    sync_app::changed(webview.app_handle());
    Ok(id)
}

#[tauri::command]
async fn remove_bookmark(webview: Webview, id: i64, url: String) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    check_id(id)?;
    if url.len() > nav::MAX_INPUT {
        return Err("address too long".into());
    }
    // The screen showed this id with this address; ids can be reused, so both must still match.
    if webview.state::<db::Db>().run(|c| bookmarks::remove_exact(c, id, &url))? == 0 {
        return Err("no such bookmark".into());
    }
    sync_app::changed(webview.app_handle());
    Ok(())
}

/// The bookmark card (popover) of tab `tab`: its bookmark, found by the tab's own address.
fn card_row(app: &tauri::AppHandle, tab: u32) -> Result<bookmarks::Bookmark, String> {
    let url = tabs::url_of(app, tab).ok_or("no such page")?;
    app.state::<db::Db>().run(bookmarks::list)?.into_iter().find(|b| b.url == url).ok_or_else(|| "this page is not bookmarked".to_string())
}

fn card_changed(app: &tauri::AppHandle) {
    sync_app::changed(app);
    ipc_guard::emit_ui(app, "bookmarks-changed", ());
}

/// The card's own bookmark again: refused unless the id the card was opened with still names the
/// bookmark whose address is the tab's address now (the tab moved on, or the bookmark changed).
fn card_same(app: &tauri::AppHandle, tab: u32, id: i64) -> Result<bookmarks::Bookmark, String> {
    check_id(id)?;
    card_row(app, tab).ok().filter(|b| b.id == id).ok_or_else(|| "this page is no longer the bookmarked one".to_string())
}

/// Rename the tab's bookmark (title only; the address, date and schema stay as they are).
fn card_rename(app: &tauri::AppHandle, tab: u32, id: i64, title: &str) -> Result<(), String> {
    let b = card_same(app, tab, id)?;
    let title = bookmarks::clean_title(if title.trim().is_empty() { &b.url } else { title });
    bookmarks::valid(&b.url, &title)?;
    app.state::<db::Db>().run(|c| bookmarks::add(c, &b.url, &title, b.created_ms))?;
    card_changed(app);
    Ok(())
}

fn card_remove(app: &tauri::AppHandle, tab: u32, id: i64) -> Result<(), String> {
    let b = card_same(app, tab, id)?;
    app.state::<db::Db>().run(|c| bookmarks::remove(c, b.id))?;
    card_changed(app);
    Ok(())
}

#[tauri::command]
async fn bookmark_card(webview: Webview, tab: u32) -> Result<bookmarks::Bookmark, String> {
    chrome_tab_cmd(&webview, tab)?;
    card_row(webview.app_handle(), tab)
}

#[tauri::command]
async fn bookmark_card_rename(webview: Webview, tab: u32, id: i64, title: String) -> Result<(), String> {
    chrome_tab_cmd(&webview, tab)?;
    card_rename(webview.app_handle(), tab, id, &title)
}

#[tauri::command]
async fn bookmark_card_remove(webview: Webview, tab: u32, id: i64) -> Result<(), String> {
    chrome_tab_cmd(&webview, tab)?;
    card_remove(webview.app_handle(), tab, id)
}

#[tauri::command]
async fn list_bookmarks(webview: Webview) -> Result<Vec<bookmarks::Bookmark>, String> {
    ipc_guard::guard(&webview)?;
    webview.state::<db::Db>().run(bookmarks::list)
}

/// The bookmark `id` as stored now, or an error if it is gone or is no longer the one the bar showed.
/// Every bar action reads the row again here. Ids can be reused after a delete (no AUTOINCREMENT, and
/// the schema stays), so the bar also sends the address it showed and the row must still have it.
pub(crate) fn bookmark_row(app: &tauri::AppHandle, id: i64, url: &str) -> Result<bookmarks::Bookmark, String> {
    check_id(id)?;
    app.state::<db::Db>().run(bookmarks::list)?.into_iter().find(|b| b.id == id && b.url == url).ok_or_else(|| "no such bookmark".to_string())
}

/// A new tab right after the current one, on bookmark `id`'s stored address (it must be `url`, what the bar showed).
/// `slot`: the window it opens in (the bar's chrome, or the front window for the native menu).
pub(crate) fn open_bookmark(app: &tauri::AppHandle, slot: impl Into<ipc_guard::Caller>, id: i64, url: &str) -> Result<u32, String> {
    let row = bookmark_row(app, id, url)?;
    applinks::real_input();
    tabs::open_after_active(app, tauri::Url::parse(&row.url).map_err(|_| "not a web address".to_string())?, slot)
}

/// Cmd+click or middle click on a bar bookmark: a new tab right after the current one.
#[tauri::command]
async fn open_bookmark_tab(webview: Webview, id: i64, url: String) -> Result<u32, String> {
    ipc_guard::guard(&webview)?;
    open_bookmark(webview.app_handle(), ipc_guard::caller_slot(&webview)?, id, &url)
}

/// Right-click on a bar bookmark: the native menu (Open in New Tab, Edit, Remove).
#[tauri::command]
async fn bookmark_menu(webview: Webview, id: i64, url: String, x: f64, y: f64) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    menu::bookmark_popup(webview.app_handle(), ipc_guard::caller_slot(&webview)?, id, &url, x, y)
}

/// The folders with what is under each and the digest a delete carries back. The popover's bookmark card
/// lists them too (its Folder box).
#[tauri::command]
async fn list_bookmark_folders(webview: Webview) -> Result<Vec<bookmarks::Folder>, String> {
    ipc_guard::guard_ui(&webview)?;
    webview.state::<db::Db>().run(bookmarks::list_folders)
}

fn check_folder_text(s: &str) -> Result<(), String> {
    if s.chars().count() > bookmarks::MAX_FOLDER_NAME {
        return Err("The folder name is too long.".into());
    }
    Ok(())
}

#[tauri::command]
async fn add_bookmark_folder(webview: Webview, parent: Option<i64>, name: String) -> Result<i64, String> {
    ipc_guard::guard(&webview)?;
    parent.map_or(Ok(()), check_id)?;
    check_folder_text(&name)?;
    let id = webview.state::<db::Db>().run(|c| bookmarks::add_folder(c, parent, &name, db::now_ms()))??;
    ipc_guard::emit_ui(webview.app_handle(), "bookmarks-changed", ()); // a folder is not synced until it holds a bookmark
    Ok(id)
}

/// Rename folder `id`, which the screen showed as `old_name`.
#[tauri::command]
async fn rename_bookmark_folder(webview: Webview, id: i64, old_name: String, name: String) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    check_id(id)?;
    check_folder_text(&old_name)?;
    check_folder_text(&name)?;
    webview.state::<db::Db>().run(|c| bookmarks::rename_folder(c, id, &old_name, &name))??;
    card_changed(webview.app_handle());
    Ok(())
}

/// Delete folder `id` with everything in it. `digest` is what the screen showed it holding.
#[tauri::command]
async fn delete_bookmark_folder(webview: Webview, id: i64, name: String, digest: String) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    check_id(id)?;
    check_folder_text(&name)?;
    if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("bad digest".into());
    }
    webview.state::<db::Db>().run(|c| bookmarks::delete_folder(c, id, &name, &digest))??;
    card_changed(webview.app_handle());
    Ok(())
}

/// Move bookmark `id` (the one with address `url`) to a folder, or to the top level with None.
#[tauri::command]
async fn move_bookmark(webview: Webview, id: i64, url: String, folder: Option<i64>) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    folder.map_or(Ok(()), check_id)?;
    let app = webview.app_handle();
    let b = bookmark_row(app, id, &url)?;
    app.state::<db::Db>().run(|c| bookmarks::move_to(c, b.id, &b.url, folder))??;
    card_changed(app);
    Ok(())
}

/// The bar folder's dropdown: a native menu with the folder's bookmarks and subfolders.
#[tauri::command]
async fn bookmark_folder_menu(webview: Webview, id: i64, name: String, x: f64, y: f64) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    check_id(id)?;
    check_folder_text(&name)?;
    menu::folder_popup(webview.app_handle(), ipc_guard::caller_slot(&webview)?, id, &name, x, y)
}

/// Right-click on a bar folder: the native menu with Rename and Delete.
#[tauri::command]
async fn bookmark_folder_ctx(webview: Webview, id: i64, name: String, x: f64, y: f64) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    check_id(id)?;
    check_folder_text(&name)?;
    menu::folder_ctx_popup(webview.app_handle(), ipc_guard::caller_slot(&webview)?, id, &name, x, y)
}

/// The bookmark card's Folder box.
#[tauri::command]
async fn bookmark_card_move(webview: Webview, tab: u32, id: i64, folder: Option<i64>) -> Result<(), String> {
    chrome_tab_cmd(&webview, tab)?;
    folder.map_or(Ok(()), check_id)?;
    let app = webview.app_handle();
    let b = card_same(app, tab, id)?;
    app.state::<db::Db>().run(|c| bookmarks::move_to(c, b.id, &b.url, folder))??;
    card_changed(app);
    Ok(())
}

/// Rename bookmark `id` (title only), from the bar's own Edit box. `url` is the address the box was opened on.
#[tauri::command]
async fn bookmark_rename(webview: Webview, id: i64, url: String, title: String) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    if title.chars().count() > bookmarks::MAX_TITLE {
        return Err("title too long".into());
    }
    let app = webview.app_handle();
    let b = bookmark_row(app, id, &url)?;
    let title = bookmarks::clean_title(if title.trim().is_empty() { &b.url } else { &title });
    bookmarks::valid(&b.url, &title)?;
    app.state::<db::Db>().run(|c| bookmarks::add(c, &b.url, &title, b.created_ms))?;
    card_changed(app);
    Ok(())
}

/// The pages visited most, for the home screen.
#[tauri::command]
async fn most_visited(webview: Webview) -> Result<Vec<history::Entry>, String> {
    ipc_guard::guard(&webview)?;
    webview.state::<db::Db>().run(|c| history::top(c, 8))
}

/// Tabs closed lately (up to 10, newest first), for the home screen.
#[tauri::command]
async fn list_recently_closed(webview: Webview) -> Result<Vec<tabs::Recent>, String> {
    ipc_guard::guard(&webview)?;
    Ok(tabs::recent(webview.app_handle()))
}

/// Reopen one of them as a new active tab, by the id `list_recently_closed` gave.
#[tauri::command]
async fn reopen_recent(webview: Webview, id: u32) -> Result<u32, String> {
    ipc_guard::guard(&webview)?;
    tabs::reopen_recent(webview.app_handle(), id, ipc_guard::caller_slot(&webview)?)
}

/// First name of the signed-in macOS user, for the greeting. None if it cannot be read.
#[tauri::command]
async fn user_first_name(webview: Webview) -> Result<Option<String>, String> {
    ipc_guard::guard(&webview)?;
    Ok(home::user_first_name())
}

#[tauri::command]
async fn get_home_background(webview: Webview) -> Result<home::Background, String> {
    ipc_guard::guard(&webview)?;
    Ok(home::get(&webview.state::<db::DataDir>().0))
}

#[tauri::command]
async fn set_home_background(webview: Webview, mode: String) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    home::set_mode(&webview.state::<db::DataDir>().0, &mode)
}

/// The user's own photo, sent as raw bytes. Rust checks the type and size, then saves it.
#[tauri::command]
async fn set_home_photo(webview: Webview, request: tauri::ipc::Request<'_>) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    let tauri::ipc::InvokeBody::Raw(bytes) = request.body() else { return Err("expected the image bytes".into()) };
    home::save_photo(&webview.state::<db::DataDir>().0, bytes)
}

#[tauri::command]
async fn home_tiles(webview: Webview) -> Result<Vec<home::Tile>, String> {
    ipc_guard::guard(&webview)?;
    Ok(home::tiles(&webview.state::<db::DataDir>().0))
}

#[tauri::command]
async fn add_home_tile(webview: Webview, title: String, address: String) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    if title.chars().count() > 200 {
        return Err("title too long".into());
    }
    home::add_tile(&webview.state::<db::DataDir>().0, &title, &address)
}

#[tauri::command]
async fn remove_home_tile(webview: Webview, url: String) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    if url.len() > nav::MAX_INPUT {
        return Err("address too long".into());
    }
    home::remove_tile(&webview.state::<db::DataDir>().0, &url)
}

#[tauri::command]
async fn restore_home_tiles(webview: Webview) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    home::restore_tiles(&webview.state::<db::DataDir>().0)
}

/// Why history and bookmarks cannot be saved (database failed to open), or nothing.
#[tauri::command]
async fn storage_status(webview: Webview) -> Result<Option<String>, String> {
    ipc_guard::guard(&webview)?;
    Ok(webview.state::<db::Db>().failure())
}

/// How many tabs the "Restore tabs" bar offers (0: no bar).
#[tauri::command]
async fn session_offer(webview: Webview) -> Result<usize, String> {
    ipc_guard::guard(&webview)?;
    Ok(session::offered(webview.app_handle()))
}

#[tauri::command]
async fn restore_session(webview: Webview) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    session::restore_offer(webview.app_handle())
}

#[tauri::command]
async fn dismiss_session(webview: Webview) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    session::dismiss_offer(webview.app_handle());
    Ok(())
}

#[tauri::command]
async fn list_downloads(webview: Webview) -> Result<Vec<downloads::Download>, String> {
    ipc_guard::guard_ui(&webview)?;
    webview.state::<db::Db>().run(downloads::list)
}

/// Show a download in Finder, by its id in our own downloads table (never by a path).
#[tauri::command]
async fn show_download(webview: Webview, id: i64) -> Result<(), String> {
    ipc_guard::guard_ui(&webview)?;
    check_id(id)?;
    downloads::reveal(webview.app_handle(), id)
}

/// Open a finished download with its app, by its id in our own downloads table (never by a path).
#[tauri::command]
async fn open_download(webview: Webview, id: i64) -> Result<(), String> {
    ipc_guard::guard_ui(&webview)?;
    check_id(id)?;
    downloads::open(webview.app_handle(), id)
}

/// Drag a finished download out of the list into Finder or another app, by its id (never by a path).
#[tauri::command]
async fn drag_download(webview: Webview, id: i64) -> Result<(), String> {
    ipc_guard::guard_ui(&webview)?;
    check_id(id)?;
    downloads::drag_out(webview.app_handle(), webview.label(), id)
}

/// Always open files like the finished download `id`: its kind goes on the list if it is a safe one.
#[tauri::command]
async fn add_auto_open(webview: Webview, id: i64) -> Result<String, String> {
    ipc_guard::guard_ui(&webview)?;
    check_id(id)?;
    downloads::auto_open_add(webview.app_handle(), id)
}

/// The kinds Iron opens by itself when a download of that kind ends.
#[tauri::command]
async fn list_auto_open(webview: Webview) -> Result<Vec<String>, String> {
    ipc_guard::guard_ui(&webview)?;
    Ok(autoopen::read(&webview.state::<db::DataDir>().0))
}

/// Take a kind off the list (Settings).
#[tauri::command]
async fn remove_auto_open(webview: Webview, ext: String) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    if ext.len() > 8 {
        return Err("Unknown file kind.".into());
    }
    autoopen::remove(&webview.state::<db::DataDir>().0, &ext)
}

/// Settings: the saved addresses (autofill.rs). The first call reads the Keychain, which may ask
/// Ali (a rebuilt Iron), so it runs off the async pool. Chrome only.
#[tauri::command]
async fn address_list(webview: Webview) -> Result<Vec<autofill::Address>, String> {
    ipc_guard::guard(&webview)?;
    tauri::async_runtime::spawn_blocking(autofill::list).await.map_err(|e| e.to_string())?.map_err(String::from)
}

/// Settings: add an address (`index` null) or replace address `index`, which must still be `was`.
#[tauri::command]
async fn address_save(webview: Webview, index: Option<usize>, was: Option<autofill::Address>, address: autofill::Address) -> Result<Vec<autofill::Address>, String> {
    ipc_guard::guard(&webview)?;
    tauri::async_runtime::spawn_blocking(move || autofill::save(index, was, address)).await.map_err(|e| e.to_string())?.map_err(String::from)
}

/// Settings: delete address `index`, which must still be `was`.
#[tauri::command]
async fn address_delete(webview: Webview, index: usize, was: autofill::Address) -> Result<Vec<autofill::Address>, String> {
    ipc_guard::guard(&webview)?;
    tauri::async_runtime::spawn_blocking(move || autofill::delete(index, &was)).await.map_err(|e| e.to_string())?.map_err(String::from)
}

/// Settings: Reset Saved Addresses. Ali confirms in a native alert (Cancel is the default); then
/// this profile's Keychain item is deleted whatever it holds. Err("") when he cancels.
#[tauri::command]
async fn address_reset(webview: Webview) -> Result<Vec<autofill::Address>, String> {
    ipc_guard::guard(&webview)?;
    let app = webview.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || if autofill::confirm_reset(&app) { autofill::reset().map_err(String::from) } else { Err(String::new()) }).await.map_err(|e| e.to_string())?
}

/// Settings: a draft address from the Contacts "Me" card (P3). Nothing is saved: Ali edits the
/// draft and saves it. May show the macOS Contacts prompt.
#[tauri::command]
async fn address_import_me(webview: Webview) -> Result<autofill::Address, String> {
    ipc_guard::guard(&webview)?;
    tauri::async_runtime::spawn_blocking(autofill::import_me).await.map_err(|e| e.to_string())?.map_err(String::from)
}

/// Cancel a running download, by id.
#[tauri::command]
async fn cancel_download(webview: Webview, id: i64) -> Result<(), String> {
    ipc_guard::guard_ui(&webview)?;
    check_id(id)?;
    downloads::cancel(webview.app_handle(), id)
}

/// Start a failed or cancelled download again, by id (the address comes from the row).
#[tauri::command]
async fn retry_download(webview: Webview, id: i64) -> Result<(), String> {
    ipc_guard::guard_ui(&webview)?;
    check_id(id)?;
    downloads::retry(webview.app_handle(), id)
}

/// Move a finished download's file to the Trash and drop its row, by id.
#[tauri::command]
async fn delete_download(webview: Webview, id: i64) -> Result<(), String> {
    ipc_guard::guard_ui(&webview)?;
    check_id(id)?;
    downloads::trash(webview.app_handle(), id)
}

/// Clear the downloads list (rows of finished or failed downloads only; no file is touched).
#[tauri::command]
async fn clear_downloads(webview: Webview) -> Result<(), String> {
    ipc_guard::guard_ui(&webview)?;
    downloads::clear(webview.app_handle()).map(|_| ())
}

/// A site's shield mode (off, light or full) for the shield button. Site names are checked
/// in filters.rs; anything that is not a plain host name is refused.
#[tauri::command]
async fn get_site_mode(webview: Webview, host: String) -> Result<String, String> {
    ipc_guard::guard(&webview)?;
    shield::get_site_mode(webview.app_handle(), &host)
}

/// Save a site's mode. The lists are rebuilt in the background, then tabs on that site reload.
#[tauri::command]
async fn set_site_mode(webview: Webview, host: String, mode: String) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    shield::set_site_mode(webview.app_handle(), &host, &mode)
}

/// What Iron did on a tab's page, as logged by Rust (see rulelog.rs).
#[tauri::command]
async fn rule_log(webview: Webview, tab: u32) -> Result<Vec<rulelog::Entry>, String> {
    chrome_tab_cmd(&webview, tab)?;
    Ok(rulelog::list(tab))
}

/// "Allow on this site" for one log entry: switch the tab's top site to shield mode Off (the same
/// state the shield menu shows, so it can be undone there). The site is Rust's own record of the
/// tab's committed page, never anything the caller sends.
#[tauri::command]
async fn allow_rule(webview: Webview, tab: u32, entry: u64) -> Result<(), String> {
    chrome_tab_cmd(&webview, tab)?;
    if !rulelog::can_allow(tab, entry) {
        return Err("that entry is gone".into());
    }
    let app = webview.app_handle();
    let host = shield::top_host(app, &format!("tab-{tab}")).ok_or("that page has no site")?;
    shield::set_site_mode(app, &host, "off")
}

/// The "Video stuck?" bar's button: reload the tab once with the shield off for that load. Rust
/// checks there is a pending stall for this tab and its video (see watchdog.rs); the page cannot ask.
#[tauri::command]
async fn watchdog_reload(webview: Webview, tab: u32) -> Result<(), String> {
    tab_guard(&webview, tab)?;
    watchdog::reload(webview.app_handle(), tab)
}

/// The bar's dismiss: hide it for this video.
#[tauri::command]
async fn watchdog_dismiss(webview: Webview, tab: u32) -> Result<(), String> {
    tab_guard(&webview, tab)?;
    watchdog::dismiss(webview.app_handle(), tab)
}

/// Ask Claude about the page in tab `tab` (it must be the active tab). This call is the user's click
/// in the sidebar: only here is the page text read. With `act` ("Let Claude act") Claude gets Iron's
/// agent tools instead of the page text, and the tab is shared with it. The answer streams on
/// `on_event` as text pieces, then one done or error (see claude.rs). Returns the job's id.
/// `history`: the chat's earlier turns as the pane shows them (claude.rs `earlier` caps and escapes
/// them); empty for a new chat. `project`: a name from `claude_projects` (agent mode only); Rust
/// checks it again and builds the path itself, the chrome never sends one.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn claude_ask(webview: Webview, tab: u32, question: String, act: bool, history: Option<Vec<claude::Turn>>, project: Option<String>, on_event: tauri::ipc::Channel<claude::Event>) -> Result<u64, String> {
    tab_guard(&webview, tab)?;
    let app = webview.app_handle().clone();
    // ask() waits for the page text (or the share) and the spawn, so it runs on a blocking thread.
    tauri::async_runtime::spawn_blocking(move || {
        claude::ask_job(&app, tab, &question, act, &history.unwrap_or_default(), project.as_deref(), move |e| {
            let _ = on_event.send(e);
        })
    })
    .await
    .map_err(|_| claude::FAILED.to_string())?
}

/// The sidebar's project picker: names of the ~/DevVault/Projects folders with a memory/MEMORY.md
/// (claude.rs `projects`). Names only, never paths.
#[tauri::command]
async fn claude_projects(webview: Webview) -> Result<Vec<String>, String> {
    ipc_guard::guard(&webview)?;
    Ok(claude::projects_root().map(|r| claude::projects(&r)).unwrap_or_default())
}

/// Is an answer running: which job, whether it is an agent job, and its tab (id, title, address,
/// document). The chrome reads this to show a job it did not start (after a reload).
#[tauri::command]
async fn claude_status(webview: Webview) -> Result<claude::Status, String> {
    ipc_guard::guard(&webview)?;
    let st = claude::status(webview.app_handle());
    #[cfg(feature = "selftest")]
    claude::test::status_delay().await;
    Ok(st)
}

/// Stop the running answer, if there is one. Its whole process group is killed. With `job` it stops
/// only that job (the Stop button names the job it shows).
#[tauri::command]
async fn claude_cancel(webview: Webview, job: Option<u64>) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    match job {
        Some(id) => claude::cancel_job(id),
        None => claude::cancel(),
    };
    Ok(())
}

/// The agent switch ("Let Claude Control Iron"). It is off at every launch; off is the kill switch.
#[tauri::command]
async fn agent_set(webview: Webview, on: bool) -> Result<agent::Status, String> {
    // Taken first: a Stop after this call came in wins over it.
    let seen = agent::stops();
    ipc_guard::guard(&webview)?;
    agent::set(webview.app_handle(), on, seen)
}

#[tauri::command]
async fn agent_status(webview: Webview) -> Result<agent::Status, String> {
    ipc_guard::guard(&webview)?;
    Ok(agent::status())
}

/// "Stop Claude": shut every agent connection and remove the socket. Never blocks.
#[tauri::command]
async fn agent_stop(webview: Webview) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    agent::kill(webview.app_handle());
    Ok(())
}

/// The confirm bar's Deny. An allow is never a call: it is Ali's real mouse click on the button,
/// which Rust takes from mac.rs's event monitor (see confirm.rs). Allow choices here are refused.
#[tauri::command]
async fn agent_answer(webview: Webview, id: u64, choice: String) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    confirm::answer(ipc_guard::caller_slot(&webview)?, id, &choice)
}

/// Where the confirm bar's buttons are and where its origin row ends, in CSS pixels, each time it
/// shows or moves, with the confirm id and emit number (`seq`) it shows and its own report number
/// (`n`, so an older report arriving late is dropped). Rust keeps only each
/// button's x and width; the row they sit on is Rust's own.
#[tauri::command]
async fn agent_bar(webview: Webview, id: u64, seq: u64, n: u64, buttons: Vec<confirm::Button>, origin: f64, detail: Option<f64>) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    if buttons.len() > 4 {
        return Err("Bad bar size.".into());
    }
    confirm::set_buttons(ipc_guard::caller_slot(&webview)?, id, seq, n, &buttons, origin, detail)
}

/// The agent activity log (memory only), oldest first.
#[tauri::command]
async fn agent_log(webview: Webview) -> Result<Vec<agent_tools::Entry>, String> {
    ipc_guard::guard_ui(&webview)?;
    Ok(agent_tools::entries())
}

/// The sign-ins lent to hidden pages, with time left (memory only, never a cookie). Chrome or popover.
#[tauri::command]
async fn agent_borrows(webview: Webview) -> Result<Vec<hidden::Lent>, String> {
    ipc_guard::guard_ui(&webview)?;
    Ok(hidden::borrows())
}

/// Ali's Revoke for lent sign-in `id`: its pages stop and close and its store is wiped before this
/// returns. Chrome or popover.
#[tauri::command]
async fn agent_revoke(webview: Webview, id: u64) -> Result<(), String> {
    ipc_guard::guard_ui(&webview)?;
    hidden::revoke(webview.app_handle(), id)
}

/// Open the native menu for tab `id` ("Share with Claude") at (x, y) in the window.
#[tauri::command]
async fn tab_menu(webview: Webview, id: u32, x: f64, y: f64) -> Result<(), String> {
    tab_guard(&webview, id)?;
    menu::tab_popup(webview.app_handle(), ipc_guard::caller_slot(&webview)?, id, x, y)
}

/// Open the native shield menu for the active tab's site at (x, y) in the window.
#[tauri::command]
async fn shield_menu(webview: Webview, x: f64, y: f64) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    menu::shield_popup(webview.app_handle(), ipc_guard::caller_slot(&webview)?, x, y)
}

/// Room the chrome needs under the address bar, in pixels (see tabs::set_overlay).
#[tauri::command]
async fn set_overlay(webview: Webview, px: u32, left: u32, top: u32) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    tabs::set_overlay(webview.app_handle(), ipc_guard::caller_slot(&webview)?, px, left, top)
}

/// Open the popover (overlay.rs) over the page. Chrome only: it says what to show and where, and gets
/// back the number of this opening (a close notice for an older one is ignored).
#[tauri::command]
async fn overlay_show(webview: Webview, spec: overlay::Spec) -> Result<u64, String> {
    ipc_guard::guard(&webview)?;
    overlay::show(webview.app_handle(), spec, ipc_guard::caller_slot(&webview)?)
}

/// Put the popover away. Chrome only.
#[tauri::command]
async fn overlay_hide(webview: Webview) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    overlay::hide_for(webview.app_handle(), ipc_guard::caller_slot(&webview)?);
    Ok(())
}

/// What the popover webview should show now (it asks once when it loads). Popover only.
#[tauri::command]
async fn overlay_state(webview: Webview) -> Result<Option<serde_json::Value>, String> {
    ipc_guard::guard_overlay(&webview)?;
    Ok(overlay::state())
}

/// The popover's height in pixels once it has laid out; Rust sizes the view to fit and shows it.
#[tauri::command]
async fn overlay_size(webview: Webview, h: f64) -> Result<(), String> {
    ipc_guard::guard_overlay(&webview)?;
    overlay::size(webview.app_handle(), h)
}

/// The popover closes itself (Escape, a button, a click outside it). `refocus`: the chrome should
/// give the keyboard back to the popover's button. `gen` is the opening it was showing. Popover only.
#[tauri::command]
async fn overlay_close(webview: Webview, refocus: bool, gen: u64) -> Result<(), String> {
    ipc_guard::guard_overlay(&webview)?;
    overlay::close(webview.app_handle(), refocus, gen);
    Ok(())
}

/// The pairing code bar's Connect: the 6 digits Ali typed. Rust checks them (exactly 6 ASCII
/// digits, for the bar that is open and waiting) and overwrites its copy. Chrome or popover. Never logged.
#[tauri::command]
async fn pw_pair_code(webview: Webview, id: u64, mut code: String) -> Result<(), String> {
    let r = ipc_guard::guard_ui(&webview).and_then(|()| front_caller(&webview)).and_then(|_| confirm::pair_code(id, &code));
    passwords::wipe_string(&mut code);
    r
}

/// The pairing code bar's Cancel: the helper stops. Chrome or popover.
#[tauri::command]
async fn pw_pair_cancel(webview: Webview, id: u64) -> Result<(), String> {
    ipc_guard::guard_ui(&webview)?;
    confirm::pair_cancel(id)
}

/// Right-click in the address field: Iron's native menu (Cut, Copy, Paste, Paste and Go, Select All).
#[tauri::command]
async fn addr_menu(webview: Webview, x: f64, y: f64) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    #[cfg(target_os = "macos")]
    return addrmenu::popup(webview.app_handle(), ipc_guard::caller_slot(&webview)?, x, y);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (x, y);
        Err("Not available on Windows yet.".into())
    }
}

/// The key button: Iron's native key menu for the active tab (its ASCII host, Fill Password, Lock
/// Passwords). Opening it runs nothing on the page; only a click on Fill Password starts a fill.
#[tauri::command]
async fn pw_menu(webview: Webview, x: f64, y: f64) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    // A gate: the key menu fills the front window's tab only, so only the front window's chrome opens it.
    let c = front_caller(&webview)?;
    #[cfg(any(target_os = "macos", windows))]
    return menu::pw_popup(webview.app_handle(), c, x, y);
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (x, y, c);
        Err("Not available here.".into())
    }
}

/// The picker's choice (several logins for the site): the index of the username Ali clicked.
/// Chrome or popover. Rust holds the names; the caller only ever sends a number back.
#[tauri::command]
async fn pw_pick(webview: Webview, id: u64, index: u32) -> Result<(), String> {
    ipc_guard::guard_ui(&webview)?;
    let by = front_caller(&webview)?;
    #[cfg(target_os = "macos")]
    return mac::fill::pick_answer_from(by, id, index as usize);
    #[cfg(windows)]
    {
        let _ = by;
        winpw::pick_answer(id, Some(index as usize))
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (id, index, by);
        Err("Not available here.".into())
    }
}

/// The picker's Cancel. Chrome or popover.
#[tauri::command]
async fn pw_pick_cancel(webview: Webview, id: u64) -> Result<(), String> {
    ipc_guard::guard_ui(&webview)?;
    #[cfg(target_os = "macos")]
    return mac::fill::pick_answer(id, None);
    #[cfg(windows)]
    return winpw::pick_answer(id, None);
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = id;
        Err("Not available here.".into())
    }
}

/// The save bar's Save (Phase 6 step 2): send that login to Apple's helper, which asks Ali with its
/// own dialog or Touch ID. Chrome or popover. Rust holds the login; the caller only sends the bar's id.
#[tauri::command]
async fn pw_save(webview: Webview, id: u64) -> Result<(), String> {
    ipc_guard::guard_ui(&webview)?;
    front_caller(&webview)?;
    #[cfg(target_os = "macos")]
    return mac::save::answer(webview.app_handle(), id, true);
    #[cfg(windows)]
    return winpw::answer(webview.app_handle(), id, true);
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = id;
        Err("Not available here.".into())
    }
}

/// The save bar's Not now (or the bar dismissed): the login Iron held is wiped. Chrome or popover.
#[tauri::command]
async fn pw_save_no(webview: Webview, id: u64) -> Result<(), String> {
    ipc_guard::guard_ui(&webview)?;
    #[cfg(target_os = "macos")]
    return mac::save::answer(webview.app_handle(), id, false);
    #[cfg(windows)]
    return winpw::answer(webview.app_handle(), id, false);
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = id;
        Err("Not available here.".into())
    }
}

/// The Settings pane: every switch's state. Chrome only.
#[tauri::command]
async fn get_settings(webview: Webview) -> Result<settings::Settings, String> {
    ipc_guard::guard(&webview)?;
    Ok(settings::get())
}

/// The Settings pane: flip one switch the way its menu item does. Chrome only.
#[tauri::command]
async fn set_setting(webview: Webview, name: String, on: bool) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    settings::set(webview.app_handle(), &name, on)
}

/// Find text in the active page (the find bar). Chrome only. True if there is a match.
#[tauri::command]
async fn find(webview: Webview, text: String, backwards: bool) -> Result<tabs::FindOut, String> {
    ipc_guard::guard(&webview)?;
    // The caller's own window's page.
    tabs::find_counted(webview.app_handle(), ipc_guard::caller_slot(&webview)?, &text, backwards, true)
}

/// Clear Browsing Data: `range` is hour, day, week or all (anything else is refused). Chrome only.
#[tauri::command]
async fn clear_browsing_data(webview: Webview, range: String, history: bool, cookies: bool, cache: bool) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    cleardata::run(webview.app_handle(), &range, history, cookies, cache)
}

/// The find bar closed: clear the highlight and give the keyboard back to the page. Chrome only.
#[tauri::command]
async fn find_close(webview: Webview) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    tabs::find_close(webview.app_handle(), ipc_guard::caller_slot(&webview)?)
}

/// Is a paired helper running (the key button's dot)? Chrome only.
#[tauri::command]
async fn pw_status(webview: Webview) -> Result<bool, String> {
    ipc_guard::guard(&webview)?;
    #[cfg(target_os = "macos")]
    return Ok(mac::apw::is_paired());
    #[cfg(windows)]
    return Ok(winpw::any());
    #[cfg(not(any(target_os = "macos", windows)))]
    Ok(false)
}

/// The Passwords pane (Windows): every saved login's host and username, no password. Chrome only.
#[tauri::command]
async fn pw_list(webview: Webview) -> Result<serde_json::Value, String> {
    ipc_guard::guard(&webview)?;
    #[cfg(windows)]
    return serde_json::to_value(winpw::list()).map_err(|e| e.to_string());
    #[cfg(not(windows))]
    Ok(serde_json::json!([]))
}

/// The Passwords pane's Copy: Windows Hello, then the password goes to the clipboard for 30 s.
#[tauri::command]
async fn pw_copy(webview: Webview, id: u64) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    front_caller(&webview)?;
    #[cfg(windows)]
    {
        let app = webview.app_handle().clone();
        return tauri::async_runtime::spawn_blocking(move || winpw::copy(&app, id)).await.map_err(|e| e.to_string())?;
    }
    #[cfg(not(windows))]
    {
        let _ = id;
        Err("Not available here.".into())
    }
}

/// The Passwords pane's Delete: Windows Hello, then the login goes.
#[tauri::command]
async fn pw_delete(webview: Webview, id: u64) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    front_caller(&webview)?;
    #[cfg(windows)]
    {
        let app = webview.app_handle().clone();
        return tauri::async_runtime::spawn_blocking(move || winpw::delete(&app, id)).await.map_err(|e| e.to_string())?;
    }
    #[cfg(not(windows))]
    {
        let _ = id;
        Err("Not available here.".into())
    }
}

/// The Passwords pane's Import: a CSV file Ali picks. Answers what was imported (empty: cancelled).
#[tauri::command]
async fn pw_import(webview: Webview) -> Result<String, String> {
    ipc_guard::guard(&webview)?;
    front_caller(&webview)?;
    #[cfg(windows)]
    {
        let app = webview.app_handle().clone();
        return tauri::async_runtime::spawn_blocking(move || winpw::import(&app)).await.map_err(|e| e.to_string())?;
    }
    #[cfg(not(windows))]
    Err("Not available here.".into())
}

/// "Lock passwords": stop the helper now (the key menu calls it from step 4). Chrome only.
#[tauri::command]
async fn pw_lock(webview: Webview) -> Result<(), String> {
    ipc_guard::guard(&webview)?;
    // A stop can wait up to 2 s for Chrome to exit, so it runs on a thread of its own.
    #[cfg(target_os = "macos")]
    std::thread::spawn(mac::apw::lock);
    Ok(())
}

/// The file a selftest root carries, so the copies of Iron a selftest starts on it (a second Iron, a profile
/// child) are let in, while any other existing folder is not.
#[cfg_attr(not(feature = "selftest"), allow(dead_code))]
pub const SELFTEST_MARK: &str = ".iron-selftest-root";

/// `--selftest --data-dir <dir>` is allowed only inside `temp`, and only on a folder that is new or empty,
/// or one a selftest already marked (see SELFTEST_MARK). Anything else could be Ali's real data.
#[cfg_attr(not(feature = "selftest"), allow(dead_code))]
fn selftest_root_ok(dir: &std::path::Path, temp: &std::path::Path) -> Result<(), String> {
    let temp = std::fs::canonicalize(temp).map_err(|e| format!("no temp folder: {e}"))?;
    // The folder may not exist yet: resolve its parent, which must.
    let real = match std::fs::canonicalize(dir) {
        Ok(p) => p,
        Err(_) => {
            let name = dir.file_name().ok_or("bad --data-dir")?;
            std::fs::canonicalize(dir.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(std::path::Path::new(".")))
                .map_err(|_| "the --data-dir parent does not exist".to_string())?
                .join(name)
        }
    };
    if !real.starts_with(&temp) || real == temp {
        return Err(format!("{} is not inside the temp folder", dir.display()));
    }
    match std::fs::read_dir(&real) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("cannot read {}: {e}", dir.display())),
        Ok(mut it) => {
            if it.next().is_none() || real.join(SELFTEST_MARK).is_file() {
                Ok(())
            } else {
                Err(format!("{} is not empty and is not a selftest folder", dir.display()))
            }
        }
    }
}

/// The selftest build's start-up check, run in every mode (--selftest, --probe, --crash-probe, --shots,
/// --sync-crash) before the db or anything else opens. Every folder it is given (`--data-dir`, or the two of
/// `--sync-crash`) must pass `selftest_root_ok`. `--crash-probe` and `--shots` make no temp root of their
/// own, so without `--data-dir` they would fall back to the real data folder: refused. Exit code 2.
#[cfg(feature = "selftest")]
fn selftest_startup_guard() {
    let a: Vec<String> = std::env::args().collect();
    let temp = std::env::temp_dir();
    let refuse = |why: String| -> ! {
        eprintln!("selftest: refusing to start: {why}");
        std::process::exit(2)
    };
    let check = |d: Option<&String>| match d {
        Some(d) => selftest_root_ok(std::path::Path::new(d), &temp).unwrap_or_else(|e| refuse(e)),
        None => refuse("a folder argument is missing".into()),
    };
    if a.iter().any(|x| x.starts_with("--data-dir=")) {
        refuse("use --data-dir <folder>".into());
    }
    if let Some(i) = a.iter().position(|x| x == "--sync-crash") {
        check(a.get(i + 2));
        check(a.get(i + 3));
        return;
    }
    let has = |f: &str| a.iter().any(|x| x == f);
    match a.iter().position(|x| x == "--data-dir") {
        Some(i) => check(a.get(i + 1)),
        None if (has("--crash-probe") || has("--shots")) && !has("--selftest") && !has("--probe") => refuse("this mode needs --data-dir (it would use the real data folder)".into()),
        None => {}
    }
}

// The data root: the first profile's folder, which also holds profiles.json and profiles/ (profiles.rs).
// The selftest build can point it elsewhere with --data-dir, and a plain --selftest uses a fresh temp
// folder, so tests never touch real data.
fn data_root(app: &tauri::AppHandle, selftest: bool) -> Result<std::path::PathBuf, Box<dyn std::error::Error>> {
    #[cfg(feature = "selftest")]
    {
        let mut args = std::env::args();
        if let Some(path) = args.by_ref().skip_while(|a| a != "--data-dir").nth(1) {
            return Ok(path.into());
        }
        if selftest {
            return Ok(std::env::temp_dir().join(format!("iron-selftest-{}", std::process::id())));
        }
    }
    let _ = selftest;
    Ok(app.path().app_data_dir()?)
}

// The downloads folder, or None (downloads off). A selftest or probe run uses a folder inside
// its data folder, so tests never write to the real ~/Downloads.
fn downloads_dir(app: &tauri::AppHandle, data: &std::path::Path, hidden: bool) -> Option<std::path::PathBuf> {
    #[cfg(feature = "selftest")]
    if hidden {
        let dir = data.join("downloads");
        return db::make_private_dir(&dir).and_then(|()| dir.canonicalize()).map_err(|e| eprintln!("downloads: {e}")).ok();
    }
    let _ = (data, hidden);
    downloads::resolve_dir(app).map_err(|e| eprintln!("downloads are off: {e}")).ok()
}

fn main() {
    // Windows: Claude Code's MCP bridge to Iron's agent socket (the stand-in for macOS's nc).
    #[cfg(windows)]
    {
        let a: Vec<std::ffi::OsString> = std::env::args_os().collect();
        if a.len() == 3 && a[1] == "--mcp-bridge" {
            std::process::exit(win::mcp_bridge(std::path::Path::new(&a[2])));
        }
        // No socket named (the Claude desktop app's entry, claudeweb.rs): this copy's own socket.
        if a.len() == 2 && a[1] == "--mcp-bridge" {
            std::process::exit(match win::own_socket() {
                Some(p) => win::mcp_bridge(&p),
                None => 1,
            });
        }
    }
    // A selftest build started under the name `claude` is the selftest's stand-in for Claude Code.
    #[cfg(feature = "selftest")]
    if selftest::fake_claude() {
        return;
    }
    #[cfg(all(feature = "selftest", target_os = "macos"))]
    if fake_chrome::run_if_named() {
        return;
    }
    // Every test mode deletes things: check its folders before anything opens (fails closed).
    #[cfg(feature = "selftest")]
    selftest_startup_guard();
    // The sync crash test's child: runs the engine on a data dir and aborts at one boundary.
    #[cfg(all(feature = "selftest", target_os = "macos"))]
    if let Some(code) = selftest::sync_group::crash_child() {
        std::process::exit(code);
    }
    // Only builds with the "selftest" feature know this flag.
    let selftest = cfg!(feature = "selftest") && std::env::args().any(|a| a == "--selftest");
    // --crash-probe: a hidden run that prints its session state (see app/scripts/crash-restore-test.sh).
    let probe = cfg!(feature = "selftest") && std::env::args().any(|a| a == "--crash-probe");
    // --probe <url>: a hidden run that loads one page and prints a report (see selftest::url_probe).
    let urlprobe = cfg!(feature = "selftest") && std::env::args().any(|a| a == "--probe");
    // --shots <folder> --url <page>: a short visible, unfocused run that takes screenshots of the
    // popovers over a page (see selftest::shots). Needs --data-dir. No network, like the hidden runs.
    let shots = cfg!(feature = "selftest") && std::env::args().any(|a| a == "--shots");
    let hidden = selftest || probe || urlprobe || shots;

    #[allow(unused_mut)]
    let app = tauri::Builder::default()
        .manage(tabs::Tabs::default())
        .invoke_handler(tauri::generate_handler![
            list_tabs, window_button, claude_web, chrome_events, new_tab, title_double_click, reopen_closed_tab, close_tab, switch_tab, toggle_mute, move_tab, favicon, navigate, go_back, go_forward, reload, stop_load, reset_zoom, toggle_reader,
            suggest, web_suggest, web_suggest_setting, autofill, list_history, delete_history, clear_history, add_bookmark, remove_bookmark, list_bookmarks, open_bookmark_tab, bookmark_menu, bookmark_rename, list_bookmark_folders, add_bookmark_folder, rename_bookmark_folder, delete_bookmark_folder, move_bookmark, bookmark_folder_menu, bookmark_folder_ctx, bookmark_card_move,
            copy_calc, storage_status, session_offer, restore_session, dismiss_session, set_overlay, list_downloads, show_download, open_download, drag_download, add_auto_open, list_auto_open, remove_auto_open, address_list, address_save, address_delete, address_import_me, address_reset, cancel_download, retry_download, delete_download, clear_downloads, bookmark_card, bookmark_card_rename, bookmark_card_remove, get_site_mode, set_site_mode, shield_menu, rule_log, allow_rule, watchdog_reload, watchdog_dismiss, claude_ask, claude_cancel, claude_status, claude_projects, agent_set, agent_status, agent_stop, agent_answer, agent_bar, agent_log, agent_borrows, agent_revoke, tab_menu,
            most_visited, list_recently_closed, reopen_recent, user_first_name, get_home_background, set_home_background, set_home_photo, home_tiles, add_home_tile, remove_home_tile, restore_home_tiles, delete_history_day, list_visits, delete_visit,
            pw_pair_code, pw_pair_cancel, pw_lock, pw_menu, addr_menu, pw_pick, pw_pick_cancel, pw_save, pw_save_no, pw_status, pw_list, pw_copy, pw_delete, pw_import, find, find_close, clear_browsing_data, get_settings, set_setting,
            overlay_show, overlay_hide, overlay_state, overlay_size, overlay_close, siteinfo::site_perms, siteinfo::site_perm_set, siteinfo::site_perm_reset, siteinfo::site_info, siteinfo::site_data_clear,siteinfo::qr_code, siteinfo::qr_copy, siteinfo::qr_save, sync_app::sync_check, sync_app::sync_check_apply
        ])
        .menu(menu::build);
    // A tab's WebContent process died: the tab shows "This page stopped" with Reload. Windows: the
    // WebView2 ProcessFailed event (tabs.rs) does the same.
    #[cfg(target_os = "macos")]
    let app = app.on_web_content_process_terminate(|w| tabs::crashed(w.app_handle(), w.label()));
    let mut app = app
        .on_menu_event(menu::on_event)
        .on_window_event(|w, e| {
            // Every window event names its slot (wins.rs); a window Iron did not build is ignored.
            let Some(slot) = wins::slot_of_window(w.label()) else { return };
            if matches!(e, WindowEvent::Resized(_)) {
                let _ = tabs::layout_slot(w.app_handle(), slot);
                fullscreen::resized(w.app_handle(), slot);
            }
            // The red button and Cmd+Shift+W. With other windows open this one closes for good with its
            // tabs (wins::close). The last one only hides and Iron keeps running (mac/window.rs).
            if let WindowEvent::CloseRequested { api, .. } = e {
                if ipc_guard::slots().len() > 1 {
                    api.prevent_close();
                    wins::close(w.app_handle(), slot);
                } else {
                    #[cfg(target_os = "macos")]
                    {
                        api.prevent_close();
                        mac::window::close_window(w.app_handle(), slot);
                    }
                }
            }
            // Remember where the window is (memory only; written at a clean quit). Not in test runs.
            #[cfg(target_os = "macos")]
            if matches!(e, WindowEvent::Resized(_) | WindowEvent::Moved(_)) && mac::window::REAL.load(Ordering::SeqCst) && slot == wins::key() {
                mac::window::note(w.app_handle());
            }
            // A window came to the front: it is the key window now (Focused(false) never moves it).
            // Iron became active: a sync run, if sync is on (one flag check if it is off).
            if matches!(e, WindowEvent::Focused(true)) {
                wins::focused(w.app_handle(), w.label());
                sync_app::active(w.app_handle());
            }
        })
        .setup(move |app| {
            let root = data_root(app.handle(), selftest || urlprobe)?;
            db::make_private_dir(&root)?;
            #[cfg(feature = "selftest")]
            if hidden {
                let _ = std::fs::write(root.join(SELFTEST_MARK), b"");
            }
            profiles::NO_RELAUNCH.store(hidden, Ordering::SeqCst);
            // One Iron per data root, whatever the profile: the root lock comes before profiles.json is
            // read, and stays for the life of the process (profiles.rs `lock_root`). Then the profile;
            // `pick` checks its folder and opens the first profile, with a note, if it can't be used.
            // Every per-profile thing below (open.sock, db, downloads, shield, dark, sleep, user scripts,
            // the password helper, the session) keys off `dir`.
            let root_lock = match profiles::lock_root(&root) {
                Ok(l) => l,
                Err(profiles::LockError::Busy) => {
                    // A second Iron: pass its links (command line, or an "Opened" event) to the running
                    // one and exit (links.rs). It makes no window, reads only profiles.json (to find the
                    // running profile's socket) and writes nothing.
                    eprintln!("Iron is already running");
                    #[cfg(target_os = "macos")]
                    app.set_activation_policy(tauri::ActivationPolicy::Prohibited);
                    links::become_secondary(&profiles::forward_dir(&root));
                    links::secondary_run();
                    return Ok(());
                }
                Err(profiles::LockError::Slow) => {
                    // A switch's relaunch, and the Iron it replaces is still closing: say so, never forward.
                    let text = "The Iron window that was closing for the profile switch did not quit within a minute. Quit it (or wait), then open Iron again.";
                    eprintln!("profiles: {text}");
                    #[cfg(target_os = "macos")]
                    if !hidden {
                        let _ = mac::cookies::alert(app.handle(), "Iron could not switch profiles", text, &[]);
                    }
                    std::process::exit(1);
                }
                Err(profiles::LockError::Other(e)) => return Err(format!("Iron's data folder can't be locked: {e}").into()),
            };
            app.manage(profiles::Locks(root_lock));
            let picked = profiles::pick(&root);
            profiles::commit(&picked);
            // At once, so a second Iron started a moment later finds the socket (links.rs).
            links::start(app.handle(), &picked.dir);
            let dir = picked.dir.clone();
            app.manage(db::Db::open_or_failed(&profiles::part_dir("db", &dir)));
            let staging = downloads::staging_dir(&dir).map_err(|e| eprintln!("downloads: no staging folder: {e}")).ok();
            app.manage(downloads::Downloads::new(downloads_dir(app.handle(), &dir, hidden), staging));
            downloads::recover(app.handle());
            // The agent switch is off at every launch, so a socket left by a crash goes.
            agent::remove_stale(&dir);
            // Job folders left by a crash go too (off the main thread: it reads a folder).
            std::thread::spawn(claude::remove_stale);
            // And Brave cookie copies left by an import that died.
            #[cfg(target_os = "macos")]
            std::thread::spawn(brave::remove_stale);
            app.manage(db::DataDir(dir.clone()));
            history::start(app.handle());
            #[cfg(feature = "selftest")]
            if urlprobe {
                selftest::probe_seed_lists(&dir);
            }
            // Before any tab exists, so the first page already has the dark script.
            dark::start(app.handle(), &dir);
            #[cfg(windows)]
            winpw::start(app.handle(), &dir);
            // Tab sleeping: off unless Ali turned it on (View > Sleep Background Tabs).
            #[cfg(target_os = "macos")]
            sleep::start(app.handle(), &dir);
            bmbar::start(&dir);
            #[cfg(target_os = "macos")]
            mac::pinch::start(&dir);
            downloads::ask_start(&dir);
            websuggest::start(&dir);
            // The user scripts and CSS folder (none installed: nothing is added to any tab).
            #[cfg(target_os = "macos")]
            userscripts::start(app.handle(), &dir);
            rulelog::init(app.handle());
            agent_tools::init(app.handle());
            hidden::start(app.handle());
            watchdog::init(app.handle());
            fullscreen::init(app.handle());
            #[cfg(target_os = "macos")]
            reader::init(app.handle());
            // The password helper: sleep and screen lock stop it; a crash's leftover is swept.
            #[cfg(target_os = "macos")]
            mac::apw::init(app.handle());
            // Sign In with Passkey: a Chrome or profile folder a crash left is swept.
            #[cfg(target_os = "macos")]
            mac::passkey::init(app.handle());
            // Lists, rule compile and scriptlets. Hidden test runs never use the network.
            shield::start(app.handle(), &dir, !hidden);
            app.manage(session::Store::new(dir));
            // --selftest runs while Ali uses the Mac: hidden window, never focused.
            // The frame of the last clean quit, fitted to the screens now connected (never in test runs).
            #[cfg(target_os = "macos")]
            let restored = if hidden { None } else { mac::window::restore(app.handle(), &picked.dir) };
            #[cfg(not(target_os = "macos"))]
            let restored: Option<((f64, f64), (f64, f64))> = None;
            #[cfg(target_os = "macos")]
            mac::window::REAL.store(!hidden, Ordering::SeqCst);
            // Window 1 ("main", chrome "chrome"): built and registered like every other window (wins.rs).
            wins::set_test_run(hidden);
            let win = wins::build(app.handle(), 1, !hidden || shots, !hidden, restored)?;
            #[cfg(target_os = "macos")]
            mac::dlctl::guard_redirects(app.handle());
            tabs::layout(app.handle())?;
            #[cfg(target_os = "macos")]
            menu::sync_profiles(app.handle());
            #[cfg(any(target_os = "macos", windows))]
            menu::sync_uploads(app.handle());
            #[cfg(target_os = "macos")]
            menu::sync_always(app.handle());
            // Edit > Spelling and Grammar is native (AppKit), added to the menu bar once it exists.
            #[cfg(target_os = "macos")]
            if !mac::pagetools::install_spelling() {
                eprintln!("Edit > Spelling and Grammar was not added: no menu bar yet");
            }
            #[cfg(target_os = "macos")]
            {
                menu::sync_app_links(app.handle());
                menu::sync_site_perms(app.handle());
            }
            // A switch relaunches from the old Iron (`open -n`, profiles.rs `relaunch`): bring the window forward.
            if picked.switched && !hidden {
                let _ = win.set_focus();
            }
            let handle = app.handle().clone();
            #[cfg(feature = "selftest")]
            if selftest {
                selftest::spawn(handle);
                return Ok(());
            }
            #[cfg(feature = "selftest")]
            if urlprobe {
                std::thread::spawn(move || selftest::url_probe(handle));
                return Ok(());
            }
            #[cfg(all(feature = "selftest", target_os = "macos"))]
            if shots {
                std::thread::spawn(move || selftest::shots(handle));
                return Ok(());
            }
            #[cfg(feature = "selftest")]
            if probe {
                std::thread::spawn(move || selftest::probe(handle));
                return Ok(());
            }
            // One time: old selftest cookies (names iron_selftest_*) go from the default store.
            #[cfg(target_os = "macos")]
            mac::stores::clean_selftest_cookies(&handle, root.join("selftest-cookies-cleaned"));
            // Off the main thread: tab operations wait for it (see tabs.rs).
            std::thread::spawn(move || {
                session::start(&handle, None);
                #[cfg(target_os = "macos")]
                {
                    menu::sync_sleep(&handle);
                    menu::sync_ask(&handle);
                    menu::sync_suggest(&handle);
                }
                menu::sync_bmbar(&handle);
                // Links that came in before this point (a cold launch from Mail) open now, after the restore.
                links::ready(&handle);
                profiles::after_start(&handle);
                // Sync: nothing unless Ali turned it on (File > Sync).
                sync_app::start(&handle);
            });
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building Iron");
    // Prohibited: no Dock icon, no menu bar, and the app can never become active.
    #[cfg(target_os = "macos")]
    if hidden {
        // --shots needs its window on screen: Accessory has no Dock icon and never takes the focus either.
        app.set_activation_policy(if shots { tauri::ActivationPolicy::Accessory } else { tauri::ActivationPolicy::Prohibited });
    }
    app.run(|app, event| {
        // Links from other apps (Mail, Slack): queued only, opened by a worker (links.rs).
        #[cfg(target_os = "macos")]
        if let tauri::RunEvent::Opened { urls } = event {
            links::opened(app, urls);
            return;
        }
        // Dock icon clicked with no visible window (minimized, hidden, or closed: Iron keeps running after
        // the last window closes). tao answers "no" to AppKit's default handling, so nothing else does it.
        #[cfg(target_os = "macos")]
        if let tauri::RunEvent::Reopen { .. } = event {
            mac::window::reopen(app);
            return;
        }
        // A clean quit saves the tabs and removes running.flag (a crash leaves it behind).
        if matches!(event, tauri::RunEvent::Exit) {
            // Sound observers off every view before the views are torn down (quit and profile switch).
            #[cfg(target_os = "macos")]
            mac::audio::detach_all();
            #[cfg(target_os = "macos")]
            mac::apw::quit();
            #[cfg(target_os = "macos")]
            mac::passkey::quit();
            agent::stop();
            claude::cancel();
            history::drain(std::time::Duration::from_secs(2));
            session::on_exit(app);
            #[cfg(target_os = "macos")]
            if mac::window::REAL.load(Ordering::SeqCst) {
                if let Some(d) = app.try_state::<db::DataDir>() {
                    mac::window::save(&d.0);
                }
            }
            // A profile switch: everything is saved; start the next Iron, which waits for this process
            // to exit (`--after-pid`, profiles.rs `on_exit`).
            profiles::on_exit();
        }
    });
}

#[cfg(test)]
mod root_tests {
    use super::{selftest_root_ok, SELFTEST_MARK};

    #[test]
    fn selftest_root_rules() {
        let temp = std::fs::canonicalize(std::env::temp_dir()).unwrap();
        let base = temp.join(format!("iron-root-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir(&base).unwrap();
        let (fresh, full, marked) = (base.join("fresh"), base.join("full"), base.join("marked"));
        assert!(selftest_root_ok(&fresh, &temp).is_ok(), "a new folder");
        std::fs::create_dir(&fresh).unwrap();
        assert!(selftest_root_ok(&fresh, &temp).is_ok(), "an empty folder");
        std::fs::create_dir(&full).unwrap();
        std::fs::write(full.join("browser.db"), b"x").unwrap();
        assert!(selftest_root_ok(&full, &temp).is_err(), "a folder with files");
        std::fs::create_dir(&marked).unwrap();
        std::fs::write(marked.join("browser.db"), b"x").unwrap();
        std::fs::write(marked.join(SELFTEST_MARK), b"").unwrap();
        assert!(selftest_root_ok(&marked, &temp).is_ok(), "a selftest's own folder");
        assert!(selftest_root_ok(&temp, &temp).is_err(), "the temp folder itself");
        assert!(selftest_root_ok(std::path::Path::new("/Users"), &temp).is_err(), "outside temp");
        assert!(selftest_root_ok(&base.join("../.."), &temp).is_err(), "dot-dot out of temp");
        let _ = std::fs::remove_dir_all(&base);
    }
}

// Multi-window fix round 1: every Tauri command that takes a tab id checks it (open, not a hidden page,
// in the caller's own window) through `tab_guard` or `chrome_tab_cmd`. This reads the sources, so a new
// command that skips the helper fails the build's tests.
#[cfg(test)]
mod tab_command_tests {
    /// Commands that take a tab-like id but must not use the helper, each with its reason.
    const ALLOW: &[(&str, &str, &str)] = &[("main.rs", "reopen_recent", "the id is a Recently Closed entry, not an open tab; it opens in the caller's own window")];

    /// (command name, takes a tab id, calls the helper) for every #[tauri::command] in `src`.
    fn commands(src: &str) -> Vec<(String, bool, bool)> {
        let mut out = vec![];
        for part in src.split("#[tauri::command]").skip(1) {
            let Some(f) = part.find("fn ") else { continue };
            let rest = &part[f + 3..];
            let Some(open) = rest.find('(') else { continue };
            let Some(close) = rest[open..].find(')').map(|c| c + open) else { continue };
            let name = rest[..open].trim().to_string();
            let params = &rest[open + 1..close];
            let tab = params.split(',').any(|p| {
                let mut kv = p.splitn(2, ':');
                let (k, v) = (kv.next().unwrap_or("").trim(), kv.next().unwrap_or("").trim());
                matches!(k, "tab" | "id" | "tab_id") && matches!(v, "u32" | "Option<u32>")
            });
            let body_end = rest.find("\n}\n").unwrap_or(rest.len());
            let body = &rest[close..body_end];
            out.push((name, tab, body.contains("tab_guard(") || body.contains("chrome_tab_cmd(")));
        }
        out
    }

    fn sources(dir: &std::path::Path, out: &mut Vec<(String, String)>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                sources(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                let rel = p.strip_prefix(concat!(env!("CARGO_MANIFEST_DIR"), "/src/")).unwrap().display().to_string();
                out.push((rel, std::fs::read_to_string(&p).unwrap()));
            }
        }
    }

    #[test]
    fn tab_commands_check_their_tab() {
        let mut files = vec![];
        sources(std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/src")), &mut files);
        let (mut seen, mut bad) = (0, vec![]);
        for (file, src) in &files {
            for (name, tab, ok) in commands(src) {
                if !tab {
                    continue;
                }
                seen += 1;
                if !ok && !ALLOW.iter().any(|a| a.0 == file && a.1 == name) {
                    bad.push(format!("{file}: {name}"));
                }
            }
        }
        assert!(bad.is_empty(), "tab-id commands without tab_guard/chrome_tab_cmd: {bad:?}");
        assert!(seen >= 25, "only {seen} tab-id commands found: the scan broke");
        // The checker itself catches a command that skips the helper.
        // (Built with format! so this file's own scan does not see a command in the string.)
        let fake = format!("#[tauri::{}]\nasync fn f(webview: Webview, tab: u32) -> Result<(), String> {{\n    ipc_guard::guard_ui(&webview)?;\n    Ok(())\n}}\n", "command");
        assert_eq!(commands(&fake), vec![("f".to_string(), true, false)]);
    }
}
