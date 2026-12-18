// The native menu bar. Menu shortcuts work while a tab has focus, which page-level JS
// in the chrome cannot do. Every shortcut lives in one table (SHORTCUTS) that builds the
// menu; the selftest checks that table against a second list written from STUDY.md.
// On Windows CmdOrCtrl means Ctrl.
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use tauri::menu::{CheckMenuItem, ContextMenu, IsMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tauri::{AppHandle, LogicalPosition, Manager, Url, Wry};

use crate::ipc_guard::{emit_chromes, Caller};

/// (id, menu text, accelerator, enabled)
pub type Shortcut = (&'static str, &'static str, &'static str, bool);

pub const SHORTCUTS: &[Shortcut] = &[
    ("new_tab", "New Tab", "CmdOrCtrl+T", true),
    ("reopen_tab", "Reopen Closed Tab", "CmdOrCtrl+Shift+T", true),
    ("new_window", "New Window", "CmdOrCtrl+N", true),
    ("close_tab", "Close Tab", "CmdOrCtrl+W", true),
    // Window item: the standard Mac shortcut for closing the window. Cmd+W stays "close the tab".
    ("close_window", "Close Window", "CmdOrCtrl+Shift+W", true),
    ("focus_address", "Open Location", "CmdOrCtrl+L", true),
    // Chrome's second key for the address bar (QoL 2). A menu item holds one key, so it is a second item.
    ("focus_address_k", "Open Location", "CmdOrCtrl+K", true),
    ("open_file", "Open File\u{2026}", "CmdOrCtrl+O", true),
    ("reload", "Reload", "CmdOrCtrl+R", true),
    ("zoom_in", "Zoom In", "CmdOrCtrl+=", true),
    ("zoom_out", "Zoom Out", "CmdOrCtrl+-", true),
    ("zoom_reset", "Actual Size", "CmdOrCtrl+0", true),
    ("back", "Back", "CmdOrCtrl+Left", true),
    ("forward", "Forward", "CmdOrCtrl+Right", true),
    ("back_alt", "Back", "CmdOrCtrl+[", true),
    ("forward_alt", "Forward", "CmdOrCtrl+]", true),
    ("reload_hard", "Reload Without Cache", "CmdOrCtrl+Shift+R", true),
    ("stop", "Stop Loading", "CmdOrCtrl+.", true),
    ("next_tab_tab", "Next Tab", "Ctrl+Tab", true),
    ("prev_tab_tab", "Previous Tab", "Ctrl+Shift+Tab", true),
    ("next_tab", "Next Tab", "CmdOrCtrl+Shift+]", true),
    ("prev_tab", "Previous Tab", "CmdOrCtrl+Shift+[", true),
    ("next_tab_alt", "Next Tab", "CmdOrCtrl+Alt+Right", true),
    ("prev_tab_alt", "Previous Tab", "CmdOrCtrl+Alt+Left", true),
    ("next_tab_ctrl", "Next Tab", "Ctrl+PageDown", true),
    ("prev_tab_ctrl", "Previous Tab", "Ctrl+PageUp", true),
    ("move_tab_left", "Move Tab Left", "CmdOrCtrl+Shift+PageUp", true),
    ("move_tab_right", "Move Tab Right", "CmdOrCtrl+Shift+PageDown", true),
    ("tab_search", "Search Tabs\u{2026}", "CmdOrCtrl+Shift+A", true),
    ("tab_1", "Tab 1", "CmdOrCtrl+1", true),
    ("tab_2", "Tab 2", "CmdOrCtrl+2", true),
    ("tab_3", "Tab 3", "CmdOrCtrl+3", true),
    ("tab_4", "Tab 4", "CmdOrCtrl+4", true),
    ("tab_5", "Tab 5", "CmdOrCtrl+5", true),
    ("tab_6", "Tab 6", "CmdOrCtrl+6", true),
    ("tab_7", "Tab 7", "CmdOrCtrl+7", true),
    ("tab_8", "Tab 8", "CmdOrCtrl+8", true),
    ("tab_last", "Last Tab", "CmdOrCtrl+9", true),
    ("downloads", "Downloads", "CmdOrCtrl+Alt+L", true),
    // Chrome's own key for Downloads (QoL 2); Cmd+Alt+L stays.
    ("downloads_alt", "Downloads", "CmdOrCtrl+Shift+J", true),
    // Phase 7 item 2.
    ("find", "Find\u{2026}", "CmdOrCtrl+F", true),
    ("find_next", "Find Next", "CmdOrCtrl+G", true),
    ("find_prev", "Find Previous", "CmdOrCtrl+Shift+G", true),
    ("use_selection", "Use Selection for Find", "CmdOrCtrl+E", true),
    ("clear_data", "Clear Browsing Data\u{2026}", "CmdOrCtrl+Shift+Backspace", true),
    ("print", "Print\u{2026}", "CmdOrCtrl+P", true),
    ("save_page", "Save Page As\u{2026}", "CmdOrCtrl+S", true),
    ("bookmark", "Bookmark This Page", "CmdOrCtrl+D", true),
    // G4: every open tab into a new dated folder (bmtools.rs).
    ("bookmark_all", "Bookmark All Tabs\u{2026}", "CmdOrCtrl+Shift+D", true),
    ("history", "Show History", "CmdOrCtrl+Y", true),
    ("sidebar", "Toggle Sidebar", "CmdOrCtrl+Shift+L", true),
    // QoL 3: Cmd+Alt+I tells Ali how to open Safari's Web Inspector (mac/devtools.rs). Cmd+Alt+U shows the page's source.
    ("inspect", "Inspect", "CmdOrCtrl+Alt+I", true),
    ("view_source", "View Page Source", "CmdOrCtrl+Alt+U", true),
    // Reader mode (reader.rs). Cmd+Shift+R is Reload Without Cache, so the Reader takes Cmd+Alt+R.
    ("reader", "Reader", "CmdOrCtrl+Alt+R", true),
];

pub const DARK_PAGES: &str = "dark_pages";
/// File > Export Bookmarks and Import Bookmarks from HTML (bmtools.rs). No shortcut: only Ali's click reaches them.
#[cfg(target_os = "macos")]
pub const BM_EXPORT: &str = "bm_export";
#[cfg(target_os = "macos")]
pub const BM_IMPORT: &str = "bm_import";
/// View > Always Show Bookmarks Bar (bmbar.rs). Off by default.
pub const BMBAR: &str = "bmbar";
/// View > Developer Tools: lets Safari's Develop menu attach to every tab (mac/devtools.rs). Off at every start.
#[cfg(target_os = "macos")]
pub const DEV_TOOLS: &str = "dev_tools";
/// View > Picture in Picture: the shown page's playing (or largest) video.
#[cfg(target_os = "macos")]
pub const PIP_PAGE: &str = "pip_page";
/// History > Clear Data for This Site (mac/sitedata.rs). Enabled only while a web tab is shown.
#[cfg(target_os = "macos")]
const CLEAR_SITE: &str = "clear_site";
/// View > Sleep Background Tabs (sleep.rs). Off by default.
pub const SLEEP_TABS: &str = "sleep_tabs";
/// View > Ask Where to Save Each File (downloads.rs). On by default.
pub const ASK_SAVE: &str = "ask_save";
/// View > Search Suggestions (websuggest.rs). On by default.
pub const WEB_SUGGEST: &str = "web_suggest";
/// The Edit menu's password items.
const PW_FILL: &str = "pw_fill";
/// Edit > AutoFill Address... (mac/autofill.rs). No key: the plan kept Cmd+Shift+F only if a Claude key
/// provably cannot press it; a native item with no key cannot be pressed by any Claude event at all.
const AF_FILL: &str = "af_fill";
const PW_LOCK: &str = "pw_lock_all";
/// File > Share and File > Take Screenshot (mac/pagetools.rs). No shortcut. Share is enabled only while a web page is shown.
#[cfg(target_os = "macos")]
pub const SHARE_PAGE: &str = "share_page";
#[cfg(target_os = "macos")]
const SHOT_PAGE: &str = "page_screenshot";
/// File > Create QR Code (a web page only; the chrome shows the popover).
const QR_PAGE: &str = "qr_page";
/// View > Translate Page: asks the chrome to open the Claude sidebar and send the fixed translate question for this tab.
pub const TRANSLATE_PAGE: &str = "translate_page";
/// History > Site Permissions (permissions.rs): one item per site with a stored camera or microphone choice. Filled by `sync_site_perms`.
const SITEPERM_MENU: &str = "siteperm_menu";
pub const SITEPERM_REMOVE: &str = "siteperm_rm:";
/// The File menu's user script items (userscripts.rs).
#[cfg(target_os = "macos")]
const USER_RELOAD: &str = "user_reload";
#[cfg(target_os = "macos")]
const USER_FOLDER: &str = "user_folder";
/// File > Profile (profiles.rs). The submenu is filled after the pick (`sync_profiles`).
const PROFILE_MENU: &str = "profile_menu";
pub const PROFILE_USE: &str = "profile_use:";
pub const PROFILE_NEW: &str = "profile_new";
pub const PROFILE_DELETE: &str = "profile_del:";
pub const UPLOAD_MENU: &str = "upload_menu";
/// Agent > Always Allowed Sites (grants.rs). Filled by `sync_always`.
const ALWAYS_MENU: &str = "agent_always_menu";
pub const UPLOAD_ADD: &str = "upload_add";
pub const UPLOAD_REMOVE: &str = "upload_rm:";
/// Agent > Upload Folders > Upload Without Asking > <folder> (a check item; Ali's click flips it).
pub const UPLOAD_AUTO: &str = "upload_auto:";
/// History > Allowed App Links (applinks.rs). Filled by `sync_app_links`.
#[cfg(target_os = "macos")]
const APPLINK_MENU: &str = "applink_menu";
pub const APPLINK_REMOVE: &str = "applink_rm:";
/// File > Sync (sync_app.rs). Filled by `fill_sync` whenever the status changes.
const SYNC_MENU: &str = "sync_menu";

fn item(app: &AppHandle, id: &str) -> tauri::Result<MenuItem<Wry>> {
    let (id, text, accel, enabled) = *SHORTCUTS.iter().find(|s| s.0 == id).expect("id is in SHORTCUTS");
    MenuItem::with_id(app, id, text, enabled, Some(accel))
}

fn submenu(app: &AppHandle, title: &str, ids: &[&str]) -> tauri::Result<Submenu<Wry>> {
    let items = ids.iter().map(|id| item(app, id)).collect::<tauri::Result<Vec<_>>>()?;
    let refs: Vec<&dyn IsMenuItem<Wry>> = items.iter().map(|i| i as &dyn IsMenuItem<Wry>).collect();
    Submenu::with_items(app, title, true, &refs)
}

pub fn build(app: &AppHandle) -> tauri::Result<Menu<Wry>> {
    let sep = || PredefinedMenuItem::separator(app);
    let app_menu = Submenu::with_items(
        app,
        "Iron",
        true,
        &[
            &PredefinedMenuItem::about(app, None, None)?,
            &sep()?,
            &MenuItem::with_id(app, "settings", "Settings\u{2026}", true, Some("CmdOrCtrl+,"))?,
            &sep()?,
            &PredefinedMenuItem::hide(app, None)?,
            &PredefinedMenuItem::hide_others(app, None)?,
            &PredefinedMenuItem::show_all(app, None)?,
            &sep()?,
            &PredefinedMenuItem::quit(app, None)?,
        ],
    )?;
    // Cut, copy, paste and the rest go to whatever has focus: a tab or the address bar.
    let edit = Submenu::with_items(
        app,
        "Edit",
        true,
        &[
            &PredefinedMenuItem::undo(app, None)?,
            &PredefinedMenuItem::redo(app, None)?,
            &sep()?,
            &PredefinedMenuItem::cut(app, None)?,
            &PredefinedMenuItem::copy(app, None)?,
            &PredefinedMenuItem::paste(app, None)?,
            &PredefinedMenuItem::select_all(app, None)?,
        ],
    )?;
    // Passwords (Phase 5 step 4). No shortcut, and no page, chrome script or Claude event can press
    // a native menu item. Other Mac apps can (App Shortcuts, Accessibility tools), so the menu is
    // only where a fill starts: Touch ID is the real gate. Fill acts on the active tab.
    #[cfg(target_os = "macos")]
    {
        edit.append(&sep()?)?;
        edit.append(&MenuItem::with_id(app, PW_FILL, "Fill Password", true, None::<&str>)?)?;
        edit.append(&MenuItem::with_id(app, PW_LOCK, "Lock Passwords", true, None::<&str>)?)?;
        edit.append(&MenuItem::with_id(app, AF_FILL, "AutoFill Address\u{2026}", true, None::<&str>)?)?;
    }
    edit.append(&sep()?)?;
    for id in ["find", "find_next", "find_prev", "use_selection"] {
        edit.append(&item(app, id)?)?;
    }
    let view = submenu(app, "View", &["reload", "reload_hard", "stop", "zoom_in", "zoom_out", "zoom_reset", "sidebar", "downloads", "downloads_alt", "view_source", "inspect", "reader"])?;
    view.append(&CheckMenuItem::with_id(app, BMBAR, "Always Show Bookmarks Bar", true, crate::bmbar::is_on(), Some("CmdOrCtrl+Shift+B"))?)?;
    {
        view.append(&sep()?)?;
        // toggleFullScreen: with Ctrl+Cmd+F (muda's own key for it). Zoom and full screen stay two things.
        #[cfg(target_os = "macos")]
        view.append(&PredefinedMenuItem::fullscreen(app, Some("Enter Full Screen"))?)?;
        // Disabled until a web page is shown (`sync_clear_site` turns it on and off).
        view.append(&MenuItem::with_id(app, TRANSLATE_PAGE, "Translate Page with Claude", false, None::<&str>)?)?;
        #[cfg(target_os = "macos")]
        view.append(&MenuItem::with_id(app, PIP_PAGE, "Picture in Picture", true, None::<&str>)?)?;
        #[cfg(target_os = "macos")]
        view.append(&CheckMenuItem::with_id(app, DEV_TOOLS, "Developer Tools", true, crate::mac::devtools::inspector_on(), None::<&str>)?)?;
        view.append(&sep()?)?;
        view.append(&CheckMenuItem::with_id(app, DARK_PAGES, "Dark Pages", true, crate::dark::is_on(), None::<&str>)?)?;
        view.append(&CheckMenuItem::with_id(app, SLEEP_TABS, "Sleep Background Tabs", true, crate::sleep::is_on(), None::<&str>)?)?;
        view.append(&CheckMenuItem::with_id(app, ASK_SAVE, "Ask Where to Save Each File", true, crate::downloads::ask_on(), None::<&str>)?)?;
        view.append(&CheckMenuItem::with_id(app, WEB_SUGGEST, "Search Suggestions", true, crate::websuggest::is_on(), None::<&str>)?)?;
    }
    // Off at every launch. "Stop Claude" is the kill switch.
    let agent = Submenu::with_items(
        app,
        "Agent",
        true,
        &[
            &CheckMenuItem::with_id(app, crate::agent::MENU_ON, "Let Claude Control Iron", true, crate::agent::is_on(), None::<&str>)?,
            // Saved. No shortcut, so only Ali's click reaches it (no command or tool can).
            &CheckMenuItem::with_id(app, crate::grants::ANYSITE_MENU, "Let Claude Visit Any Site", !crate::grants::full(), crate::grants::anysite(), None::<&str>)?,
            // Never saved (off at every launch), no shortcut. Turning it on needs Touch ID too (`full_click`).
            &CheckMenuItem::with_id(app, crate::grants::FULL_MENU, "Let Claude Act Without Asking", true, crate::grants::full(), None::<&str>)?,
            &MenuItem::with_id(app, crate::agent::MENU_STOP, "Stop Claude", true, None::<&str>)?,
        ],
    )?;
    // Windows: regular Claude (the desktop app) acts in Iron through Iron's MCP. Only Ali's click.
    #[cfg(windows)]
    {
        agent.append(&sep()?)?;
        agent.append(&MenuItem::with_id(app, crate::claudeweb::DESKTOP_MENU, "Connect Claude Desktop App", true, None::<&str>)?)?;
    }
    #[cfg(target_os = "macos")]
    {
        agent.append(&sep()?)?;
        agent.append(&Submenu::with_id(app, UPLOAD_MENU, "Upload Folders", true)?)?;
        agent.append(&Submenu::with_id(app, ALWAYS_MENU, "Always Allowed Sites", true)?)?;
    }
    #[cfg(windows)]
    agent.append(&Submenu::with_id(app, UPLOAD_MENU, "Upload Folders", true)?)?;
    // The WINDOW_SUBMENU_ID makes Tauri tell AppKit this is the Window menu, so macOS adds Fill, Center,
    // Move & Resize, Tile and the list of open windows by itself. Zoom is performZoom: (same as the green button).
    let window = Submenu::with_id_and_items(
        app,
        tauri::menu::WINDOW_SUBMENU_ID,
        "Window",
        true,
        &[
            &PredefinedMenuItem::minimize(app, None)?,
            &PredefinedMenuItem::maximize(app, Some("Zoom"))?,
            &sep()?,
            &PredefinedMenuItem::bring_all_to_front(app, None)?,
        ],
    )?;
    let file = submenu(app, "File", &["new_window", "new_tab", "open_file", "reopen_tab", "close_tab", "close_window", "focus_address", "focus_address_k", "bookmark", "bookmark_all", "print", "save_page"])?;
    #[cfg(target_os = "macos")]
    {
        file.append(&MenuItem::with_id(app, SHOT_PAGE, "Take Screenshot\u{2026}", true, None::<&str>)?)?;
        // Disabled until a web page is shown (`sync_clear_site` turns it on and off).
        file.append(&MenuItem::with_id(app, SHARE_PAGE, "Share\u{2026}", false, None::<&str>)?)?;
        file.append(&MenuItem::with_id(app, QR_PAGE, "Create QR Code", false, None::<&str>)?)?;
    }
    // Windows: bookmarks and history from Brave (winbrave.rs). Only Ali's click reaches it.
    #[cfg(windows)]
    {
        file.append(&sep()?)?;
        file.append(&MenuItem::with_id(app, crate::winbrave::MENU_ID, "Import from Brave\u{2026}", true, None::<&str>)?)?;
    }
    // Only Ali's own click reaches this item: no command or agent tool can start an import.
    #[cfg(target_os = "macos")]
    {
        file.append(&sep()?)?;
        file.append(&MenuItem::with_id(app, crate::brave::MENU_ID, "Import from Brave\u{2026}", true, None::<&str>)?)?;
        file.append(&MenuItem::with_id(app, BM_EXPORT, "Export Bookmarks\u{2026}", true, None::<&str>)?)?;
        file.append(&MenuItem::with_id(app, BM_IMPORT, "Import Bookmarks from HTML\u{2026}", true, None::<&str>)?)?;
        // Only Ali's click reaches it (no shortcut, no command, no agent tool, no page).
        file.append(&MenuItem::with_id(app, crate::mac::passkey::MENU_ID, "Sign In with Passkey\u{2026}", true, None::<&str>)?)?;
        // Only Ali's click reaches these two (no shortcut, no command, no agent tool).
        file.append(&MenuItem::with_id(app, USER_RELOAD, "Reload User Scripts", true, None::<&str>)?)?;
        file.append(&MenuItem::with_id(app, USER_FOLDER, "Open User Scripts Folder", true, None::<&str>)?)?;
        // Only Ali's click reaches these (no shortcut, no command, no agent tool).
        file.append(&sep()?)?;
        file.append(&Submenu::with_id(app, PROFILE_MENU, "Profile", true)?)?;
        file.append(&Submenu::with_id(app, SYNC_MENU, "Sync", true)?)?;
    }
    let history = submenu(app, "History", &["back", "forward", "back_alt", "forward_alt", "history", "clear_data"])?;
    #[cfg(target_os = "macos")]
    {
        history.append(&sep()?)?;
        history.append(&MenuItem::with_id(app, CLEAR_SITE, "Clear Data for This Site\u{2026}", false, None::<&str>)?)?;
        // Filled by `sync_history`: Recently Closed, then the last pages visited below it.
        history.append(&sep()?)?;
        history.append(&Submenu::with_id(app, HIST_CLOSED, "Recently Closed", false)?)?;
        history.append(&sep()?)?;
        history.append(&Submenu::with_id(app, APPLINK_MENU, "Allowed App Links", true)?)?;
        history.append(&Submenu::with_id(app, SITEPERM_MENU, "Site Permissions", true)?)?;
    }
    Menu::with_items(
        app,
        &[
            &app_menu,
            &file,
            &edit,
            &view,
            &history,
            &{
                let tabs_menu = submenu(
                    app,
                    "Tabs",
                    &[
                        "next_tab", "prev_tab", "next_tab_alt", "prev_tab_alt", "next_tab_ctrl", "prev_tab_ctrl", "next_tab_tab", "prev_tab_tab", "move_tab_left", "move_tab_right", "tab_search", "tab_1", "tab_2", "tab_3", "tab_4", "tab_5",
                        "tab_6", "tab_7", "tab_8", "tab_last",
                    ],
                )?;
                // Multi-window P2a: no shortcut (Chrome has none), so it is not in SHORTCUTS.
                tabs_menu.insert(&MenuItem::with_id(app, MOVE_TAB_WINDOW, "Move Tab to New Window", true, None::<&str>)?, 10)?;
                tabs_menu
            },
            &agent,
            &window,
        ],
    )
}

/// Put the Agent switches' check marks in step: Let Claude Visit Any Site (checked and greyed out
/// while Let Claude Act Without Asking is on, which includes it) and Act Without Asking. Marks only:
/// it also runs at start-up on the main thread, so it never emits.
pub fn sync_anysite(app: &AppHandle) {
    if let Some(c) = check_item(app, crate::grants::ANYSITE_MENU) {
        let _ = c.set_checked(crate::grants::anysite());
        let _ = c.set_enabled(!crate::grants::full());
    }
    if let Some(c) = check_item(app, crate::grants::FULL_MENU) {
        let _ = c.set_checked(crate::grants::full());
    }
}

/// Clicks on Let Claude Act Without Asking. A Touch ID yes turns it on only if no later click came;
/// the count and every change of the switch are under this one lock.
static FULL_CLICKS: Mutex<u64> = Mutex::new(0);

/// A click on Let Claude Act Without Asking, asking for `want` (its mark has already flipped). The
/// mark goes back to the real state at once. On needs Touch ID first, on a thread of its own (the
/// sheet can wait 90 s); off needs none. A missing or failed Touch ID leaves it off (fail closed).
pub fn full_click(app: &AppHandle, want: bool) -> std::thread::JoinHandle<()> {
    // Off goes here, before anything else (on the main thread for a menu click), so it cannot land
    // between an action's last look and its send. The count also voids a Touch ID still open.
    let (n, was) = {
        let mut g = FULL_CLICKS.lock().unwrap_or_else(|e| e.into_inner());
        *g += 1;
        let was = crate::grants::full();
        if !want {
            crate::grants::set_full(false);
        }
        (*g, was)
    };
    if let Some(c) = check_item(app, crate::grants::FULL_MENU) {
        let _ = c.set_checked(crate::grants::full());
    }
    let app = app.clone();
    std::thread::spawn(move || {
        // Off while already off (Stop with the switch off): nothing to tell or log.
        if !want && !was {
            return;
        }
        let yes = !want || full_touch_id();
        let r = {
            let g = FULL_CLICKS.lock().unwrap_or_else(|e| e.into_inner());
            match (want, yes, *g == n) {
                (false, ..) => Ok(()),
                (true, true, true) => {
                    crate::grants::set_full(true);
                    Ok(())
                }
                (true, false, _) => Err("Touch ID did not confirm.".into()),
                (true, true, false) => Err("a later click came first.".into()),
            }
        };
        sync_anysite(&app);
        // The pill, the sidebar line and the Settings row (this thread is never the main one).
        emit_chromes(&app, "free-changed", crate::grants::full());
        changed(&app);
        let what = match (&r, crate::grants::full()) {
            (Ok(()), true) => "turned on Let Claude Act Without Asking",
            (Ok(()), false) => "turned off Let Claude Act Without Asking",
            (Err(_), _) => "did not turn on Let Claude Act Without Asking",
        };
        crate::agent_tools::note(what, "", r.as_ref().err().map_or("", String::as_str));
    })
}

#[cfg(target_os = "macos")]
fn full_touch_id() -> bool {
    crate::mac::auth::touch_id_full().is_ok()
}
#[cfg(not(target_os = "macos"))]
fn full_touch_id() -> bool {
    false // shortcut: no Touch ID off the Mac, so the switch cannot turn on there
}

/// Tabs > Move Tab to New Window (multi-window P2a).
pub const MOVE_TAB_WINDOW: &str = "move_tab_window";
const HIST_CLOSED: &str = "hist_closed_menu";
const HIST_OPEN: &str = "hist_open:";
const HIST_REOPEN: &str = "hist_reopen:";
const HIST_ITEMS: i64 = 10;
const HIST_LABEL: usize = 50;
/// What the History menu shows now: (sequence, visited (url, label), closed (tab id, label)). Item ids carry
/// the sequence, so a click queued from an older list never opens a different page.
type HistShown = (u64, Vec<(String, String)>, Vec<(u32, String)>);
static HIST: Mutex<HistShown> = Mutex::new((0, Vec::new(), Vec::new()));

/// Menu text for a page: its title (else the address), page text made safe, cut to HIST_LABEL characters.
fn hist_label(title: &str, url: &str) -> String {
    let t = crate::bookmarks::clean_title(if title.trim().is_empty() { url } else { title });
    let t = t.trim();
    match t.char_indices().nth(HIST_LABEL) {
        Some((i, _)) => format!("{}\u{2026}", &t[..i]),
        None if t.is_empty() => "Untitled".into(),
        None => t.to_string(),
    }
}

/// "<seq>:<n>" (the rest of a hist id) when seq is the list on show.
fn hist_choice(rest: &str, latest: u64) -> Option<u32> {
    let (seq, n) = rest.split_once(':')?;
    (seq.parse::<u64>().ok()? == latest).then(|| n.parse().ok())?
}

/// Open a History menu item (a "hist_open:" or "hist_reopen:" id): a visited page in a new tab, or a
/// closed tab again. Anything not from the list on show does nothing.
fn hist_click(app: &AppHandle, id: &str) -> Result<(), String> {
    let (latest, visited) = {
        let st = HIST.lock().unwrap_or_else(|e| e.into_inner());
        (st.0, st.1.clone())
    };
    #[cfg(target_os = "macos")]
    show_or_skip(app)?;
    if let Some(n) = id.strip_prefix(HIST_OPEN).and_then(|r| hist_choice(r, latest)) {
        let url = visited.get(n as usize).map(|v| v.0.clone()).ok_or("not in the list")?;
        if !crate::history::recordable(&url) {
            return Err("not a web address".into());
        }
        return crate::tabs::open(app, Url::parse(&url).map_err(|e| e.to_string())?).map(|_| ());
    }
    if let Some(n) = id.strip_prefix(HIST_REOPEN).and_then(|r| hist_choice(r, latest)) {
        return crate::tabs::reopen_recent(app, n, crate::wins::key()).map(|_| ());
    }
    Ok(())
}

/// Refill History > Recently Closed and the last pages visited. Called with the tab list changes (no
/// timer): two small reads, and the menu is only touched when what it shows has changed.
#[cfg(target_os = "macos")]
pub fn sync_history(app: &AppHandle) {
    let visited: Vec<(String, String)> = app.state::<crate::db::Db>().run(|c| crate::history::latest(c, HIST_ITEMS)).unwrap_or_default().into_iter().map(|e| (hist_label(&e.title, &e.url), e.url)).map(|(label, url)| (url, label)).collect();
    let closed: Vec<(u32, String)> = crate::tabs::recent(app).into_iter().take(HIST_ITEMS as usize).map(|r| (r.id, hist_label(&r.title, &r.url))).collect();
    let mut st = HIST.lock().unwrap_or_else(|e| e.into_inner());
    if st.1 == visited && st.2 == closed {
        return;
    }
    let Some(hist) = app.menu().and_then(|m| m.items().ok()).and_then(|items| items.iter().find_map(|k| k.as_submenu().filter(|s| s.get(CLEAR_SITE).is_some()).cloned())) else { return };
    let Some(sub) = hist.get(HIST_CLOSED).and_then(|k| k.as_submenu().cloned()) else { return };
    let seq = st.0 + 1;
    let fill = || -> tauri::Result<()> {
        for old in sub.items()? {
            sub.remove(&old)?;
        }
        for (id, label) in &closed {
            sub.append(&MenuItem::with_id(app, format!("{HIST_REOPEN}{seq}:{id}"), label, true, None::<&str>)?)?;
        }
        sub.set_enabled(!closed.is_empty())?;
        for old in hist.items()? {
            if old.id().as_ref().starts_with(HIST_OPEN) {
                hist.remove(&old)?;
            }
        }
        for (n, (_, label)) in visited.iter().enumerate() {
            hist.append(&MenuItem::with_id(app, format!("{HIST_OPEN}{seq}:{n}"), label, true, None::<&str>)?)?;
        }
        Ok(())
    };
    match fill() {
        Ok(()) => *st = (seq, visited, closed),
        Err(e) => eprintln!("menu: history: {e}"),
    }
}

/// (text, id) of the page items in History, then of Recently Closed (selftest).
#[cfg(all(feature = "selftest", target_os = "macos"))]
pub fn history_items(app: &AppHandle) -> (Vec<(String, String)>, Vec<(String, String)>) {
    let pairs = |s: &Submenu<Wry>, prefix: &str| s.items().unwrap_or_default().iter().filter_map(|k| k.as_menuitem().filter(|m| m.id().as_ref().starts_with(prefix)).and_then(|m| Some((m.text().ok()?, m.id().as_ref().to_string())))).collect::<Vec<_>>();
    let Some(hist) = app.menu().and_then(|m| m.items().ok()).and_then(|items| items.iter().find_map(|k| k.as_submenu().filter(|s| s.get(CLEAR_SITE).is_some()).cloned())) else { return Default::default() };
    let closed = hist.get(HIST_CLOSED).and_then(|k| k.as_submenu().cloned()).map(|s| pairs(&s, HIST_REOPEN)).unwrap_or_default();
    (pairs(&hist, HIST_OPEN), closed)
}

/// Enable History > Clear Data for This Site only while the shown tab is a web page. Called whenever the tab list changes; the item is only touched when the answer changes.
#[cfg(target_os = "macos")]
pub fn sync_clear_site(app: &AppHandle, snap: &crate::tabs::Snapshot) {
    sync_history(app);
    static LAST: AtomicBool = AtomicBool::new(false);
    let on = site_in(snap).is_some();
    if LAST.swap(on, Ordering::SeqCst) == on {
        return;
    }
    if let Some(i) = app.menu().and_then(|m| m.items().ok()).and_then(|items| items.iter().find_map(|k| k.as_submenu()?.get(CLEAR_SITE)?.as_menuitem().cloned())) {
        let _ = i.set_enabled(on);
    }
    for id in [SHARE_PAGE, QR_PAGE, TRANSLATE_PAGE] {
        if let Some(i) = app.menu().and_then(|m| m.items().ok()).and_then(|items| items.iter().find_map(|k| k.as_submenu()?.get(id)?.as_menuitem().cloned())) {
            let _ = i.set_enabled(on);
        }
    }
}

/// Fill History > Site Permissions: one item per site with stored choices; a click resets that site.
pub fn sync_site_perms(app: &AppHandle) {
    let Some(sub) = app.menu().and_then(|m| m.items().ok()).and_then(|items| items.iter().find_map(|k| k.as_submenu()?.get(SITEPERM_MENU)?.as_submenu().cloned())) else { return };
    let fill = || -> tauri::Result<()> {
        for old in sub.items()? {
            sub.remove(&old)?;
        }
        let list = crate::permissions::list(app);
        if list.is_empty() {
            sub.append(&MenuItem::new(app, "None yet", false, None::<&str>)?)?;
        }
        let mut sites: Vec<&str> = list.iter().map(|e| e.site.as_str()).collect();
        sites.dedup();
        for site in sites {
            let what: Vec<String> = list.iter().filter(|e| e.site == site).map(|e| format!("{} {}", e.perm, if e.decision == "allow" { "allowed" } else { "blocked" })).collect();
            sub.append(&MenuItem::with_id(app, format!("{SITEPERM_REMOVE}{site}"), format!("Reset {site} ({})", what.join(", ")), true, None::<&str>)?)?;
        }
        Ok(())
    };
    if let Err(e) = fill() {
        eprintln!("menu: site permissions: {e}");
    }
}

/// Tell the Settings pane (if open) to re-read.
pub fn changed(app: &AppHandle) {
    emit_chromes(app, "settings-changed", ());
}

/// Put the bookmarks bar check mark in step with the saved choice, tell the Settings pane, and tell the
/// chrome to show or hide the bar.
pub fn sync_bmbar(app: &AppHandle) {
    if let Some(c) = check_item(app, BMBAR) {
        let _ = c.set_checked(crate::bmbar::is_on());
    }
    emit_chromes(app, "bmbar-changed", crate::bmbar::is_on());
    changed(app);
}

/// Put the Dark Pages check mark in step with the real state.
pub fn sync_dark(app: &AppHandle) {
    if let Some(c) = check_item(app, DARK_PAGES) {
        let _ = c.set_checked(crate::dark::is_on());
    }
    changed(app);
}

/// Put the Ask Where to Save check mark in step with the saved choice.
pub fn sync_ask(app: &AppHandle) {
    if let Some(c) = check_item(app, ASK_SAVE) {
        let _ = c.set_checked(crate::downloads::ask_on());
    }
    changed(app);
}

/// Put the Search Suggestions check mark in step with the saved choice.
pub fn sync_suggest(app: &AppHandle) {
    if let Some(c) = check_item(app, WEB_SUGGEST) {
        let _ = c.set_checked(crate::websuggest::is_on());
    }
    changed(app);
}

/// Put the Sleep Background Tabs check mark in step with the saved choice (read after the menu was built).
pub fn sync_sleep(app: &AppHandle) {
    if let Some(c) = check_item(app, SLEEP_TABS) {
        let _ = c.set_checked(crate::sleep::is_on());
    }
    changed(app);
}

/// Fill File > Profile from profiles.json: a check item per profile (the running one checked), New
/// Profile, and Delete Profile with every profile but the first and the running one.
#[cfg(target_os = "macos")]
pub fn sync_profiles(app: &AppHandle) {
    let Some(sub) = app.menu().and_then(|m| m.items().ok()).and_then(|items| items.iter().find_map(|k| k.as_submenu()?.get(PROFILE_MENU)?.as_submenu().cloned())) else { return };
    let fill = || -> tauri::Result<()> {
        for old in sub.items()? {
            sub.remove(&old)?;
        }
        let list = crate::profiles::menu_list();
        for (id, name, on) in &list {
            sub.append(&CheckMenuItem::with_id(app, format!("{PROFILE_USE}{id}"), name, true, *on, None::<&str>)?)?;
        }
        sub.append(&PredefinedMenuItem::separator(app)?)?;
        sub.append(&MenuItem::with_id(app, PROFILE_NEW, "New Profile\u{2026}", true, None::<&str>)?)?;
        let del: Vec<MenuItem<Wry>> = list
            .iter()
            .filter(|(id, _, on)| !on && id != crate::profiles::FIRST)
            .map(|(id, name, _)| MenuItem::with_id(app, format!("{PROFILE_DELETE}{id}"), format!("{name}\u{2026}"), true, None::<&str>))
            .collect::<tauri::Result<_>>()?;
        let refs: Vec<&dyn IsMenuItem<Wry>> = del.iter().map(|i| i as &dyn IsMenuItem<Wry>).collect();
        sub.append(&Submenu::with_items(app, "Delete Profile", !del.is_empty(), &refs)?)?;
        Ok(())
    };
    if let Err(e) = fill() {
        eprintln!("menu: profiles: {e}");
    }
}

/// Fill Agent > Upload Folders: the approved folders (shown only), Add Upload Folder, Upload Without
/// Asking with a check item per folder (off for a new folder), and Remove Upload Folder with one item
/// per folder.
#[cfg(any(target_os = "macos", windows))]
pub fn sync_uploads(app: &AppHandle) {
    let Some(sub) = app.menu().and_then(|m| m.items().ok()).and_then(|items| items.iter().find_map(|k| k.as_submenu()?.get(UPLOAD_MENU)?.as_submenu().cloned())) else { return };
    let fill = || -> tauri::Result<()> {
        for old in sub.items()? {
            sub.remove(&old)?;
        }
        let saved = crate::upload::saved(app);
        let list: Vec<std::path::PathBuf> = saved.iter().map(|s| s.dir.clone()).collect();
        if list.is_empty() {
            sub.append(&MenuItem::new(app, "No folders yet", false, None::<&str>)?)?;
        }
        for dir in &list {
            sub.append(&MenuItem::new(app, crate::upload::shown(dir), false, None::<&str>)?)?;
        }
        sub.append(&PredefinedMenuItem::separator(app)?)?;
        sub.append(&MenuItem::with_id(app, UPLOAD_ADD, "Add Upload Folder\u{2026}", true, None::<&str>)?)?;
        let auto: Vec<CheckMenuItem<Wry>> = saved
            .iter()
            .map(|s| CheckMenuItem::with_id(app, format!("{UPLOAD_AUTO}{}", s.dir.to_string_lossy()), crate::upload::shown(&s.dir), true, s.auto, None::<&str>))
            .collect::<tauri::Result<_>>()?;
        let refs: Vec<&dyn IsMenuItem<Wry>> = auto.iter().map(|i| i as &dyn IsMenuItem<Wry>).collect();
        sub.append(&Submenu::with_items(app, "Upload Without Asking", !auto.is_empty(), &refs)?)?;
        let rm: Vec<MenuItem<Wry>> = list
            .iter()
            .map(|dir| MenuItem::with_id(app, format!("{UPLOAD_REMOVE}{}", dir.to_string_lossy()), crate::upload::shown(dir), true, None::<&str>))
            .collect::<tauri::Result<_>>()?;
        let refs: Vec<&dyn IsMenuItem<Wry>> = rm.iter().map(|i| i as &dyn IsMenuItem<Wry>).collect();
        sub.append(&Submenu::with_items(app, "Remove Upload Folder", !rm.is_empty(), &refs)?)?;
        Ok(())
    };
    if let Err(e) = fill() {
        eprintln!("menu: upload folders: {e}");
    }
}

/// Fill Agent > Always Allowed Sites: one item per Always allow; a click removes it (grants.rs).
#[cfg(target_os = "macos")]
pub fn sync_always(app: &AppHandle) {
    let Some(sub) = app.menu().and_then(|m| m.items().ok()).and_then(|items| items.iter().find_map(|k| k.as_submenu()?.get(ALWAYS_MENU)?.as_submenu().cloned())) else { return };
    let fill = || -> tauri::Result<()> {
        for old in sub.items()? {
            sub.remove(&old)?;
        }
        let list = app.state::<crate::db::Db>().run(crate::grants::always_list).unwrap_or_default();
        if list.is_empty() {
            sub.append(&MenuItem::new(app, "None yet", false, None::<&str>)?)?;
        } else {
            sub.append(&MenuItem::new(app, "Click a site to remove it", false, None::<&str>)?)?;
        }
        for key in &list {
            sub.append(&MenuItem::with_id(app, format!("{}{key}", crate::grants::ALWAYS_REMOVE), crate::grants::display_key(key), true, None::<&str>)?)?;
        }
        Ok(())
    };
    if let Err(e) = fill() {
        eprintln!("menu: always allowed sites: {e}");
    }
}

/// Fill History > Allowed App Links: one item per Always allow; a click removes it (applinks.rs).
#[cfg(target_os = "macos")]
pub fn sync_app_links(app: &AppHandle) {
    let Some(sub) = app.menu().and_then(|m| m.items().ok()).and_then(|items| items.iter().find_map(|k| k.as_submenu()?.get(APPLINK_MENU)?.as_submenu().cloned())) else { return };
    let fill = || -> tauri::Result<()> {
        for old in sub.items()? {
            sub.remove(&old)?;
        }
        let list = crate::applinks::allowed(app);
        if list.is_empty() {
            sub.append(&MenuItem::new(app, "None yet", false, None::<&str>)?)?;
        }
        for (scheme, key) in &list {
            sub.append(&MenuItem::with_id(app, crate::applinks::menu_id(scheme, key), crate::applinks::shown(scheme, key), true, None::<&str>)?)?;
        }
        Ok(())
    };
    if let Err(e) = fill() {
        eprintln!("menu: app links: {e}");
    }
}

/// Fill File > Sync: the status line, the state code (when on), then the actions.
#[cfg(target_os = "macos")]
pub fn fill_sync(app: &AppHandle, status: &str, code: Option<&str>, on: bool, checking: bool) {
    use crate::sync_app::{MENU_CHECK, MENU_COMPACT, MENU_NOW, MENU_OFF, MENU_ON};
    let Some(sub) = app.menu().and_then(|m| m.items().ok()).and_then(|items| items.iter().find_map(|k| k.as_submenu()?.get(SYNC_MENU)?.as_submenu().cloned())) else { return };
    let fill = || -> tauri::Result<()> {
        for old in sub.items()? {
            sub.remove(&old)?;
        }
        sub.append(&MenuItem::with_id(app, "sync_status", status, false, None::<&str>)?)?;
        if let Some(c) = code {
            sub.append(&MenuItem::with_id(app, "sync_code", format!("State code: {c}"), false, None::<&str>)?)?;
        }
        sub.append(&PredefinedMenuItem::separator(app)?)?;
        sub.append(&MenuItem::with_id(app, MENU_NOW, "Sync Now", on && !checking, None::<&str>)?)?;
        sub.append(&MenuItem::with_id(app, MENU_CHECK, "Sync Needs a Check\u{2026}", on && checking, None::<&str>)?)?;
        sub.append(&MenuItem::with_id(app, MENU_COMPACT, "Compact Sync Folder\u{2026}", on && !checking, None::<&str>)?)?;
        sub.append(&PredefinedMenuItem::separator(app)?)?;
        if on {
            sub.append(&MenuItem::with_id(app, MENU_OFF, "Turn Off Sync", true, None::<&str>)?)?;
        } else {
            sub.append(&MenuItem::with_id(app, MENU_ON, "Turn On Sync\u{2026}", true, None::<&str>)?)?;
        }
        Ok(())
    };
    if let Err(e) = fill() {
        eprintln!("menu: sync: {e}");
    }
}

/// The texts in File > Sync, in order (selftest).
#[cfg(all(feature = "selftest", target_os = "macos"))]
pub fn sync_items(app: &AppHandle) -> Vec<(String, bool)> {
    let Some(sub) = app.menu().and_then(|m| m.items().ok()).and_then(|items| items.iter().find_map(|k| k.as_submenu()?.get(SYNC_MENU)?.as_submenu().cloned())) else { return vec![] };
    sub.items().unwrap_or_default().iter().filter_map(|k| k.as_menuitem().and_then(|m| Some((m.text().ok()?, m.is_enabled().ok()?)))).collect()
}

/// The names in File > Profile, in order (selftest).
#[cfg(all(feature = "selftest", target_os = "macos"))]
pub fn profile_items(app: &AppHandle) -> Vec<String> {
    let Some(sub) = app.menu().and_then(|m| m.items().ok()).and_then(|items| items.iter().find_map(|k| k.as_submenu()?.get(PROFILE_MENU)?.as_submenu().cloned())) else { return vec![] };
    sub.items().unwrap_or_default().iter().filter_map(|k| k.as_check_menuitem().and_then(|c| Some(format!("{}{}", if c.is_checked().ok()? { "*" } else { "" }, c.text().ok()?)))).collect()
}

/// A check item by id inside one of the bar's menus. (tauri's `Menu::get` looks at the top level only.)
pub fn check_item(app: &AppHandle, id: &str) -> Option<CheckMenuItem<Wry>> {
    let items = app.menu()?.items().ok()?;
    items.iter().find_map(|k| k.as_submenu()?.get(id)?.as_check_menuitem().cloned())
}

static QUEUE: OnceLock<SyncSender<String>> = OnceLock::new();
/// Most menu actions waiting for the worker. Extra presses are dropped.
const QUEUE_MAX: usize = 64;

/// Menu clicks arrive on the main thread, and tab work waits for it. So clicks go to one
/// worker thread through a bounded queue: actions run one at a time, in order, and a
/// held-down key cannot pile up threads.
pub fn on_event(app: &AppHandle, event: MenuEvent) {
    let id = event.id().as_ref();
    if direct(app, id) {
        return;
    }
    // The kill switch runs right here, so a busy queue can never hold it up. It never blocks, and
    // menu calls on the main thread run inline.
    if id == crate::agent::MENU_STOP {
        crate::agent::kill(app);
        return;
    }
    // The agent toggle carries what the click asks for (the native item has already flipped itself)
    // and the Stop count now, so a toggle still queued when a Stop comes can never restart the server.
    let queued = if id == crate::agent::MENU_ON {
        let want = check_item(app, crate::agent::MENU_ON).and_then(|c| c.is_checked().ok()).unwrap_or(false);
        format!("{}:{}:{}", crate::agent::MENU_ON, u8::from(want), crate::agent::stops())
    } else if id == crate::grants::ANYSITE_MENU {
        // The same for Let Claude Visit Any Site: what the click asks for, read from the mark now.
        let want = check_item(app, id).and_then(|c| c.is_checked().ok()).unwrap_or(false);
        format!("{id}:{}", u8::from(want))
    } else {
        id.to_string()
    };
    let tx = QUEUE.get_or_init(|| {
        let (tx, rx) = sync_channel::<String>(QUEUE_MAX);
        let app = app.clone();
        std::thread::spawn(move || {
            for id in rx {
                if let Err(e) = run(&app, &id) {
                    eprintln!("menu {id}: {e}");
                }
            }
        });
        tx
    });
    match tx.try_send(queued) {
        Ok(()) => {}
        Err(std::sync::mpsc::TrySendError::Full(_)) => crate::crumbs::note("menu", &format!("queue full, dropped {id}")),
        Err(std::sync::mpsc::TrySendError::Disconnected(_)) => crate::crumbs::note("menu", &format!("queue gone, dropped {id}")),
    }
}

/// Menu items that run right here instead of through the queue, so a busy or stuck queue can never
/// swallow them. True if `id` was one. (The selftest calls this with the real ids.)
pub fn direct(app: &AppHandle, id: &str) -> bool {
    // Let Claude Act Without Asking: Touch ID waits for Ali, so never on the queue's worker.
    if id == crate::grants::FULL_MENU {
        let want = check_item(app, id).and_then(|c| c.is_checked().ok()).unwrap_or(false);
        drop(full_click(app, want));
        return true;
    }
    #[cfg(windows)]
    if id == crate::claudeweb::DESKTOP_MENU {
        crate::claudeweb::connect_desktop(app);
        return true;
    }
    #[cfg(windows)]
    if id == crate::winbrave::MENU_ID {
        crate::crumbs::note("menu", "import from Brave clicked");
        crate::winbrave::start(app);
        return true;
    }
    // Import from Brave starts its own thread at once and never blocks the main thread.
    #[cfg(target_os = "macos")]
    if id == crate::brave::MENU_ID {
        crate::crumbs::note("menu", "import from Brave clicked");
        crate::brave::start(app);
        return true;
    }
    // AutoFill Address reads the current event here, on the main thread: the queue's worker has none.
    // It starts its own thread.
    #[cfg(target_os = "macos")]
    if id == AF_FILL {
        crate::mac::autofill::start(app);
        return true;
    }
    // Sign In with Passkey waits for Ali: a thread of its own (started inside).
    #[cfg(target_os = "macos")]
    if id == crate::mac::passkey::MENU_ID {
        crate::crumbs::note("menu", "sign in with passkey clicked");
        crate::mac::passkey::start(app);
        return true;
    }
    // Reload reads a few small files: off the main thread. The folder item only opens Finder.
    #[cfg(target_os = "macos")]
    if id == USER_RELOAD || id == USER_FOLDER {
        let (app, reload) = (app.clone(), id == USER_RELOAD);
        std::thread::spawn(move || if reload { crate::userscripts::reload(&app) } else { crate::userscripts::open_folder() });
        return true;
    }
    // The question waits for Ali: a thread of its own.
    #[cfg(target_os = "macos")]
    if id == CLEAR_SITE {
        let app = app.clone();
        std::thread::spawn(move || crate::mac::sitedata::ask_and_clear(&app));
        return true;
    }
    // Profile items show alerts that wait for Ali: a thread of their own.
    #[cfg(target_os = "macos")]
    if id.starts_with(PROFILE_USE) || id == PROFILE_NEW || id.starts_with(PROFILE_DELETE) {
        let (app, id) = (app.clone(), id.to_string());
        std::thread::spawn(move || crate::profiles::on_menu(&app, &id));
        return true;
    }
    // Agent > Upload Folders: an open panel and alerts that wait for Ali, so a thread of its own.
    #[cfg(any(target_os = "macos", windows))]
    if id == UPLOAD_ADD || id.starts_with(UPLOAD_REMOVE) || id.starts_with(UPLOAD_AUTO) {
        let (app, id) = (app.clone(), id.to_string());
        std::thread::spawn(move || crate::upload::on_menu(&app, &id));
        return true;
    }
    // Agent > Always Allowed Sites: a database write, off the main thread.
    #[cfg(target_os = "macos")]
    if id.starts_with(crate::grants::ALWAYS_REMOVE) {
        let (app, id) = (app.clone(), id.to_string());
        std::thread::spawn(move || crate::grants::on_menu(&app, &id));
        return true;
    }
    // History > Allowed App Links: a database write, off the main thread.
    #[cfg(target_os = "macos")]
    if id.starts_with(APPLINK_REMOVE) {
        let (app, id) = (app.clone(), id.to_string());
        std::thread::spawn(move || crate::applinks::on_menu(&app, &id));
        return true;
    }
    // History > Site Permissions: a database write, off the main thread. The site is checked there.
    #[cfg(target_os = "macos")]
    if let Some(site) = id.strip_prefix(SITEPERM_REMOVE) {
        let (app, site) = (app.clone(), site.to_string());
        std::thread::spawn(move || {
            let _ = crate::permissions::reset(&app, &site);
            sync_site_perms(&app);
        });
        return true;
    }
    // File > Sync: alerts and an open panel that wait for Ali, so a thread of its own.
    #[cfg(target_os = "macos")]
    if matches!(id, crate::sync_app::MENU_ON | crate::sync_app::MENU_OFF | crate::sync_app::MENU_NOW | crate::sync_app::MENU_CHECK | crate::sync_app::MENU_COMPACT) {
        let (app, id) = (app.clone(), id.to_string());
        std::thread::spawn(move || crate::sync_app::on_menu(&app, &id));
        return true;
    }
    let _ = (app, id);
    false
}

/// The latest shield popup: (sequence number, tab id, host). Taken from the tab list in Rust
/// when the menu opens, never sent by the chrome. Item ids carry the sequence number, so a
/// click queued from an older popup never applies to a newer one.
static SHIELD_POPUP: Mutex<Option<(u64, u32, String, Caller)>> = Mutex::new(None);
static SHIELD_SEQ: AtomicU64 = AtomicU64::new(0);
const SHIELD_MODES: [(&str, &str); 3] = [
    ("off", "Off (no blocking)"),
    ("light", "Light (ads and trackers)"),
    ("full", "Full (plus hiding and scripts)"),
];

/// The mode in a "shield:<seq>:<mode>" id, if the id is well formed, is for popup `latest` and
/// names a known mode.
fn shield_choice(id: &str, latest: u64) -> Option<&str> {
    let (seq, mode) = id.strip_prefix("shield:")?.split_once(':')?;
    (seq.parse::<u64>().ok()? == latest && SHIELD_MODES.iter().any(|(m, _)| *m == mode)).then_some(mode)
}

/// The choice in a "dark:<seq>:on|off" id (what the click sets), under the same checks as `shield_choice`.
fn dark_choice(id: &str, latest: u64) -> Option<bool> {
    let (seq, to) = id.strip_prefix("dark:")?.split_once(':')?;
    if seq.parse::<u64>().ok()? != latest {
        return None;
    }
    match to {
        "on" => Some(true),
        "off" => Some(false),
        _ => None,
    }
}

/// (wanted state, Stop count at the click) from the rest of an "agent_menu_on:<0|1>:<stops>" id.
fn agent_choice(rest: &str) -> Option<(bool, u64)> {
    let (want, seen) = rest.split_once(':')?;
    let want = match want {
        "1" => true,
        "0" => false,
        _ => return None,
    };
    Some((want, seen.parse().ok()?))
}

/// The latest tab popup: (sequence number, tab id). Like the shield popup: the item id carries the
/// sequence number, so a click queued from an older popup never applies to a newer one.
static TAB_POPUP: Mutex<Option<(u64, u32)>> = Mutex::new(None);
static TAB_SEQ: AtomicU64 = AtomicU64::new(0);

/// (tab, share on or off) in a "share:<seq>:<tab>:<on|off>" id, if it is well formed and is for popup `latest`.
fn share_choice(id: &str, latest: u64) -> Option<(u32, bool)> {
    let mut p = id.strip_prefix("share:")?.split(':');
    let (seq, tab, to) = (p.next()?, p.next()?, p.next()?);
    if p.next().is_some() || seq.parse::<u64>().ok()? != latest {
        return None;
    }
    let on = match to {
        "on" => true,
        "off" => false,
        _ => return None,
    };
    Some((tab.parse().ok()?, on))
}

/// The tab and action in a "tabact:<seq>:<tab>:<action>" id, if it is well formed, for popup `latest`
/// and the action is one of the known ones.
fn tabact_choice(id: &str, latest: u64) -> Option<(u32, &str)> {
    let mut p = id.strip_prefix("tabact:")?.split(':');
    let (seq, tab, action) = (p.next()?, p.next()?, p.next()?);
    if p.next().is_some() || seq.parse::<u64>().ok()? != latest || !matches!(action, "pin" | "unpin" | "mute" | "unmute" | "dup" | "reload_all" | "close_others" | "close_right" | "new_window") {
        return None;
    }
    Some((tab.parse().ok()?, action))
}

/// Pop up the menu of tab `id` at (x, y) logical px in the main window: pin, duplicate, share with Claude,
/// reload all, close others, close to the right. The ids say what each does, made in Rust from the tab
/// list, never taken from the chrome.
pub fn tab_popup(app: &AppHandle, slot: impl Into<crate::ipc_guard::Caller>, id: u32, x: f64, y: f64) -> Result<(), String> {
    if !x.is_finite() || !y.is_finite() {
        return Err("bad position".into());
    }
    let (win, _) = popup_win(app, slot)?;
    let size = win.inner_size().map_err(|e| e.to_string())?.to_logical::<f64>(win.scale_factor().map_err(|e| e.to_string())?);
    let tab = crate::tabs::snapshot(app).tabs.into_iter().find(|t| t.id == id).ok_or("no such tab")?;
    let seq = TAB_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    let (to, text) = if tab.agent { ("off", "Stop Sharing with Claude") } else { ("on", "Share with Claude") };
    let item = MenuItem::with_id(app, format!("share:{seq}:{id}:{to}"), text, !tab.home && !tab.lazy, None::<&str>).map_err(|e| e.to_string())?;
    // The other items name what they do in the id too (`tabact:<seq>:<tab>:<action>`).
    let act = |action: &str, text: &str, on: bool| MenuItem::with_id(app, format!("tabact:{seq}:{id}:{action}"), text, on, None::<&str>).map_err(|e| e.to_string());
    let pin = act(if tab.pinned { "unpin" } else { "pin" }, if tab.pinned { "Unpin Tab" } else { "Pin Tab" }, true)?;
    let dup = act("dup", "Duplicate", !tab.hidden)?;
    // Multi-window P2a: greyed out for a tab Claude uses or one that cannot move (tabs::movable).
    let to_win = act("new_window", "Move Tab to New Window", crate::tabs::can_move(app, id))?;
    // Mute Tab (02/12/26): only if WebKit has the private call (mac/audio.rs), else no item at all.
    #[cfg(target_os = "macos")]
    let mute = if crate::mac::audio::supported() { Some(act(if tab.muted { "unmute" } else { "mute" }, if tab.muted { "Unmute Tab" } else { "Mute Tab" }, !tab.home)?) } else { None };
    #[cfg(not(target_os = "macos"))]
    let mute: Option<MenuItem<Wry>> = None;
    let reload = act("reload_all", "Reload All Tabs", true)?;
    let others = act("close_others", "Close Other Tabs", true)?;
    let right = act("close_right", "Close Tabs to the Right", true)?;
    let sep = PredefinedMenuItem::separator(app).map_err(|e| e.to_string())?;
    let sep2 = PredefinedMenuItem::separator(app).map_err(|e| e.to_string())?;
    let mut items: Vec<&dyn IsMenuItem<Wry>> = vec![&pin];
    items.extend(mute.as_ref().map(|m| m as &dyn IsMenuItem<Wry>));
    items.extend([&dup as &dyn IsMenuItem<Wry>, &to_win, &sep, &item, &sep2, &reload, &others, &right]);
    let menu = Menu::with_items(app, &items).map_err(|e| e.to_string())?;
    *TAB_POPUP.lock().unwrap_or_else(|e| e.into_inner()) = Some((seq, id));
    menu.popup_at(win, LogicalPosition::new(x.clamp(0.0, size.width), y.clamp(0.0, size.height))).map_err(|e| e.to_string())
}

static BM_POPUP: Mutex<Option<(u64, i64, String, Caller)>> = Mutex::new(None);

/// The bookmark and action in a `bmact:<seq>:<bookmark>:<action>` id, if it names the current popup
/// exactly. The popup's state is taken only then (compared under the lock); anything else leaves it.
/// Also the window (that build of it) the popup opened in: its actions go there.
fn bm_take(id: &str) -> Option<(i64, String, &str, Caller)> {
    let mut p = id.strip_prefix("bmact:")?.split(':');
    let (seq, bm, action) = (p.next()?.parse::<u64>().ok()?, p.next()?.parse::<i64>().ok()?, p.next()?);
    if p.next().is_some() || !matches!(action, "open" | "edit" | "remove") {
        return None;
    }
    let mut slot = BM_POPUP.lock().unwrap_or_else(|e| e.into_inner());
    if !slot.as_ref().is_some_and(|s| (s.0, s.1) == (seq, bm)) {
        return None;
    }
    slot.take().map(|s| (bm, s.2, action, s.3))
}

/// Pop up the menu of bar bookmark `id` at (x, y) logical px: Open in New Tab, Edit, Remove. The ids say
/// what each does (`bmact:<seq>:<bookmark>:<action>`), made here, never taken from the chrome.
pub fn bookmark_popup(app: &AppHandle, slot: impl Into<crate::ipc_guard::Caller>, id: i64, url: &str, x: f64, y: f64) -> Result<(), String> {
    if !x.is_finite() || !y.is_finite() {
        return Err("bad position".into());
    }
    crate::bookmark_row(app, id, url)?; // no menu for a bookmark that is not there, or not the one the bar showed
    let (win, c) = popup_win(app, slot)?;
    let size = win.inner_size().map_err(|e| e.to_string())?.to_logical::<f64>(win.scale_factor().map_err(|e| e.to_string())?);
    let seq = TAB_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    let act = |action: &str, text: &str| MenuItem::with_id(app, format!("bmact:{seq}:{id}:{action}"), text, true, None::<&str>).map_err(|e| e.to_string());
    let (open, edit, remove) = (act("open", "Open in New Tab")?, act("edit", "Edit")?, act("remove", "Remove")?);
    let menu = Menu::with_items(app, &[&open, &edit, &remove]).map_err(|e| e.to_string())?;
    *BM_POPUP.lock().unwrap_or_else(|e| e.into_inner()) = Some((seq, id, url.to_string(), c));
    menu.popup_at(win, LogicalPosition::new(x.clamp(0.0, size.width), y.clamp(0.0, size.height))).map_err(|e| e.to_string())
}

/// Selftest: act as if the bookmark menu of bookmark `id` was just opened (the real one waits for a click).
#[cfg(feature = "selftest")]
pub fn arm_bookmark_popup(id: i64, url: &str) -> u64 {
    let seq = TAB_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    *BM_POPUP.lock().unwrap_or_else(|e| e.into_inner()) = Some((seq, id, url.to_string(), Caller::from(1)));
    seq
}

// ---- Bar folders: the dropdown and the right-click menu (native, like the bookmark menu above) ----

/// Most items at one level of a folder dropdown; more become "More in Bookmarks".
const FOLD_LEVEL: usize = 500;
/// The text of one item is cut to this many characters.
const FOLD_TEXT: usize = 60;

/// One entry of a folder dropdown. Pure data, so the selftest can arm the same state without a native menu.
#[derive(Debug, PartialEq)]
enum FoldNode {
    Bm { id: i64, url: String, title: String },
    Dir { name: String, kids: Vec<FoldNode> },
    Empty,
    More,
}

/// The dropdown items of folder `id`: its folders (by name) then its bookmarks (newest first), at most
/// FOLD_LEVEL per level. Read from the database in one go, so the menu is one consistent picture.
fn fold_nodes(app: &AppHandle, id: i64) -> Result<Vec<FoldNode>, String> {
    use std::collections::BTreeMap;
    let (folders, marks) = app.state::<crate::db::Db>().run(|c| Ok((crate::bookmarks::list_folders(c)?, crate::bookmarks::list(c)?)))?;
    let mut kids: BTreeMap<i64, Vec<(String, i64)>> = BTreeMap::new();
    for f in &folders {
        if let Some(p) = f.parent_id {
            kids.entry(p).or_default().push((f.name.to_lowercase(), f.id));
        }
    }
    let names: BTreeMap<i64, &str> = folders.iter().map(|f| (f.id, f.name.as_str())).collect();
    fn level(id: i64, kids: &BTreeMap<i64, Vec<(String, i64)>>, names: &BTreeMap<i64, &str>, marks: &[crate::bookmarks::Bookmark], depth: usize) -> Vec<FoldNode> {
        let mut out = vec![];
        let mut subs = kids.get(&id).cloned().unwrap_or_default();
        subs.sort();
        let items = subs.len() + marks.iter().filter(|m| m.folder_id == Some(id)).count();
        for (_, sub) in subs {
            if out.len() >= FOLD_LEVEL || depth >= crate::bookmarks::MAX_FOLDER_DEPTH {
                break;
            }
            out.push(FoldNode::Dir { name: names.get(&sub).map_or(String::new(), |n| n.to_string()), kids: level(sub, kids, names, marks, depth + 1) });
        }
        for m in marks.iter().filter(|m| m.folder_id == Some(id)) {
            if out.len() >= FOLD_LEVEL {
                break;
            }
            out.push(FoldNode::Bm { id: m.id, url: m.url.clone(), title: m.title.clone() });
        }
        if items > out.len() {
            out.push(FoldNode::More);
        }
        if out.is_empty() {
            out.push(FoldNode::Empty);
        }
        out
    }
    Ok(level(id, &kids, &names, &marks, 0))
}

fn fold_ids(nodes: &[FoldNode], out: &mut std::collections::BTreeMap<i64, String>) {
    for n in nodes {
        match n {
            FoldNode::Bm { id, url, .. } => {
                out.insert(*id, url.clone());
            }
            FoldNode::Dir { kids, .. } => fold_ids(kids, out),
            _ => {}
        }
    }
}

/// The latest folder dropdown: its number and, for each bookmark in it, the address the bar showed.
static FOLD_POPUP: Mutex<Option<(u64, std::collections::BTreeMap<i64, String>, Caller)>> = Mutex::new(None);
/// The latest folder right-click menu: its number, folder id and name.
static FCTX_POPUP: Mutex<Option<(u64, i64, String, Caller)>> = Mutex::new(None);

/// What a `bmfold:<seq>:<bookmark id | more | empty>` id asks for, if it names the current dropdown and
/// one of its own items. The state is taken only then (compared under the lock).
#[derive(Debug, PartialEq)]
enum FoldPick {
    Open(i64, String),
    More,
}

fn fold_take(id: &str) -> Option<(FoldPick, Caller)> {
    let mut p = id.strip_prefix("bmfold:")?.split(':');
    let (seq, what) = (p.next()?.parse::<u64>().ok()?, p.next()?);
    if p.next().is_some() {
        return None;
    }
    let mut slot = FOLD_POPUP.lock().unwrap_or_else(|e| e.into_inner());
    #[cfg(feature = "selftest")]
    let any_seq = crate::bookmarks::control("popup");
    #[cfg(not(feature = "selftest"))]
    let any_seq = false;
    let (s, map, c) = slot.as_ref()?;
    let c = *c;
    if *s != seq && !any_seq {
        return None;
    }
    let pick = if what == "more" {
        FoldPick::More
    } else {
        let bm = what.parse::<i64>().ok()?;
        FoldPick::Open(bm, map.get(&bm)?.clone())
    };
    *slot = None;
    Some((pick, c))
}

/// Check folder `id` is still called `name`, make the items and remember them as the current dropdown.
fn fold_prepare(app: &AppHandle, id: i64, name: &str, c: Caller) -> Result<(u64, Vec<FoldNode>), String> {
    let found = app.state::<crate::db::Db>().run(crate::bookmarks::list_folders)?.into_iter().any(|f| f.id == id && f.name == name);
    if !found {
        return Err(crate::bookmarks::CHANGED.into());
    }
    let nodes = fold_nodes(app, id)?;
    let seq = TAB_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    let mut map = std::collections::BTreeMap::new();
    fold_ids(&nodes, &mut map);
    *FOLD_POPUP.lock().unwrap_or_else(|e| e.into_inner()) = Some((seq, map, c));
    Ok((seq, nodes))
}

fn cut(s: &str) -> String {
    let t: String = s.chars().take(FOLD_TEXT).collect();
    if t.chars().count() < s.chars().count() {
        format!("{t}\u{2026}")
    } else {
        t
    }
}

fn fold_items(app: &AppHandle, seq: u64, nodes: &[FoldNode]) -> Result<Vec<Box<dyn IsMenuItem<Wry>>>, String> {
    let e = |e: tauri::Error| e.to_string();
    let mut out: Vec<Box<dyn IsMenuItem<Wry>>> = vec![];
    for n in nodes {
        out.push(match n {
            FoldNode::Bm { id, title, url } => Box::new(MenuItem::with_id(app, format!("bmfold:{seq}:{id}"), cut(if title.is_empty() { url } else { title }), true, None::<&str>).map_err(e)?),
            FoldNode::Dir { name, kids } => {
                let inner = fold_items(app, seq, kids)?;
                let refs: Vec<&dyn IsMenuItem<Wry>> = inner.iter().map(|k| k.as_ref()).collect();
                Box::new(Submenu::with_items(app, cut(name), true, &refs).map_err(e)?)
            }
            FoldNode::Empty => Box::new(MenuItem::with_id(app, format!("bmfold:{seq}:empty"), "Empty", false, None::<&str>).map_err(e)?),
            FoldNode::More => Box::new(MenuItem::with_id(app, format!("bmfold:{seq}:more"), "More in Bookmarks", true, None::<&str>).map_err(e)?),
        });
    }
    Ok(out)
}

/// The window a popup opens in: the calling chrome's own, still the build that chrome belongs to. Each popup
/// keeps it with its own state, so a pick goes to the window that popup opened in even after another
/// window opened a popup of another kind.
fn popup_win(app: &AppHandle, slot: impl Into<Caller>) -> Result<(tauri::Window, Caller), String> {
    let c = slot.into();
    let win = crate::ipc_guard::current(c).then(|| crate::wins::window(app, c.slot)).flatten().ok_or("no window")?;
    Ok((win, c))
}

/// Send a popup pick to the chrome of the window the popup opened in.
fn to_popup<S: serde::Serialize + Clone>(app: &AppHandle, c: Caller, event: &str, payload: S) -> Result<(), String> {
    crate::ipc_guard::emit_caller(app, c, event, payload);
    Ok(())
}

/// Send a menu-bar item to the front window's chrome.
fn to_key<S: serde::Serialize + Clone>(app: &AppHandle, event: &str, payload: S) -> Result<(), String> {
    crate::ipc_guard::emit_key(app, event, payload);
    Ok(())
}

fn popup_pos(app: &AppHandle, slot: impl Into<Caller>, x: f64, y: f64) -> Result<(tauri::Window, LogicalPosition<f64>, Caller), String> {
    if !x.is_finite() || !y.is_finite() {
        return Err("bad position".into());
    }
    let (win, c) = popup_win(app, slot)?;
    let size = win.inner_size().map_err(|e| e.to_string())?.to_logical::<f64>(win.scale_factor().map_err(|e| e.to_string())?);
    Ok((win, LogicalPosition::new(x.clamp(0.0, size.width), y.clamp(0.0, size.height)), c))
}

/// Pop up the dropdown of bar folder `id` (called `name`) at (x, y): its bookmarks and folders as nested
/// submenus. Item ids are made here (`bmfold:<seq>:<bookmark id>`), never taken from the chrome.
pub fn folder_popup(app: &AppHandle, slot: impl Into<crate::ipc_guard::Caller>, id: i64, name: &str, x: f64, y: f64) -> Result<(), String> {
    let (win, at, c) = popup_pos(app, slot, x, y)?;
    let (seq, nodes) = fold_prepare(app, id, name, c)?;
    let items = fold_items(app, seq, &nodes)?;
    let refs: Vec<&dyn IsMenuItem<Wry>> = items.iter().map(|k| k.as_ref()).collect();
    let menu = Menu::with_items(app, &refs).map_err(|e| e.to_string())?;
    menu.popup_at(win, at).map_err(|e| e.to_string())
}

/// Selftest: act as if the dropdown of folder `id` was just opened. Returns its number.
#[cfg(feature = "selftest")]
pub fn arm_folder_popup(app: &AppHandle, id: i64, name: &str) -> Result<u64, String> {
    fold_prepare(app, id, name, Caller::from(1)).map(|(seq, _)| seq)
}

/// A click in the dropdown: the bookmark is read again (id and address must still match what the
/// dropdown showed), then the chrome opens it in the current tab as a bar click does.
fn fold_click(app: &AppHandle, id: &str) -> Result<(), String> {
    let Some((pick, c)) = fold_take(id) else { return Ok(()) };
    match pick {
        FoldPick::More => to_popup(app, c, "bookmarks-pane", ()),
        FoldPick::Open(bm, url) => {
            let row = crate::bookmark_row(app, bm, &url)?;
            crate::applinks::real_input();
            to_popup(app, c, "bookmark-open", row.url)
        }
    }
}

/// The folder and action in a `bmfctx:<seq>:<folder>:<action>` id, if it names the current menu.
fn fctx_take(id: &str) -> Option<(i64, String, &str, Caller)> {
    let mut p = id.strip_prefix("bmfctx:")?.split(':');
    let (seq, f, action) = (p.next()?.parse::<u64>().ok()?, p.next()?.parse::<i64>().ok()?, p.next()?);
    if p.next().is_some() || !matches!(action, "rename" | "delete") {
        return None;
    }
    let mut slot = FCTX_POPUP.lock().unwrap_or_else(|e| e.into_inner());
    if !slot.as_ref().is_some_and(|s| (s.0, s.1) == (seq, f)) {
        return None;
    }
    slot.take().map(|s| (f, s.2, action, s.3))
}

/// Right-click on a bar folder: Rename and Delete. Each asks the chrome (its inline box and its strip).
pub fn folder_ctx_popup(app: &AppHandle, slot: impl Into<crate::ipc_guard::Caller>, id: i64, name: &str, x: f64, y: f64) -> Result<(), String> {
    let (win, at, c) = popup_pos(app, slot, x, y)?;
    fctx_found(app, id, name)?;
    let seq = TAB_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    let act = |action: &str, text: &str| MenuItem::with_id(app, format!("bmfctx:{seq}:{id}:{action}"), text, true, None::<&str>).map_err(|e| e.to_string());
    let (rename, delete) = (act("rename", "Rename")?, act("delete", "Delete")?);
    let menu = Menu::with_items(app, &[&rename, &delete]).map_err(|e| e.to_string())?;
    *FCTX_POPUP.lock().unwrap_or_else(|e| e.into_inner()) = Some((seq, id, name.to_string(), c));
    menu.popup_at(win, at).map_err(|e| e.to_string())
}

fn fctx_found(app: &AppHandle, id: i64, name: &str) -> Result<(), String> {
    let found = app.state::<crate::db::Db>().run(crate::bookmarks::list_folders)?.into_iter().any(|f| f.id == id && f.name == name);
    if found {
        Ok(())
    } else {
        Err(crate::bookmarks::CHANGED.into())
    }
}

/// Selftest: act as if the right-click menu of folder `id` was just opened. Returns its number.
#[cfg(feature = "selftest")]
pub fn arm_folder_ctx(id: i64, name: &str) -> u64 {
    let seq = TAB_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    *FCTX_POPUP.lock().unwrap_or_else(|e| e.into_inner()) = Some((seq, id, name.to_string(), Caller::from(1)));
    seq
}

fn fctx_click(app: &AppHandle, id: &str) -> Result<(), String> {
    let Some((folder, name, action, c)) = fctx_take(id) else { return Ok(()) };
    fctx_found(app, folder, &name)?; // the folder may be gone or renamed since the menu opened
    to_popup(app, c, "bookmark-folder-act", serde_json::json!({ "id": folder, "action": action }))
}

/// Selftest: act as if the tab menu of tab `id` was just opened (the real one is a native popup that
/// waits for a click). Returns its number, which the item ids carry.
#[cfg(feature = "selftest")]
pub fn arm_tab_popup(id: u32) -> u64 {
    let seq = TAB_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    *TAB_POPUP.lock().unwrap_or_else(|e| e.into_inner()) = Some((seq, id));
    seq
}

/// True for a "rulelog:<seq>" id from popup `latest`.
fn log_choice(id: &str, latest: u64) -> bool {
    id.strip_prefix("rulelog:").and_then(|n| n.parse::<u64>().ok()) == Some(latest)
}

/// The shown web tab, its host and how many pages it has committed (a changed count means it navigated).
pub fn active_site_stamp(app: &AppHandle) -> Option<(u32, String, u32)> {
    let snap = crate::tabs::snapshot(app);
    let (id, host) = site_in(&snap)?;
    Some((id, host, snap.tabs.iter().find(|t| t.id == id)?.commits))
}

/// Window `c`'s shown web tab and its host (the shield menu acts on the window it opened in), while `c`
/// is still the window open in its slot.
fn active_site_in(app: &AppHandle, c: Caller) -> Option<(u32, String)> {
    let s = crate::tabs::snapshot_win(app, c.slot);
    crate::ipc_guard::current(c).then(|| site_in(&s)).flatten()
}

fn site_in(snap: &crate::tabs::Snapshot) -> Option<(u32, String)> {
    let t = snap.tabs.iter().find(|t| Some(t.id) == snap.active)?;
    let u = Url::parse(&t.url).ok().filter(|u| matches!(u.scheme(), "http" | "https"))?;
    Some((t.id, u.host_str()?.to_ascii_lowercase()))
}

/// Pop up the shield menu at (x, y) logical px in the main window. It is a native menu, so it
/// floats over the page. The choice comes back through `on_event` as "shield:<seq>:<mode>".
pub fn shield_popup(app: &AppHandle, slot: impl Into<crate::ipc_guard::Caller>, x: f64, y: f64) -> Result<(), String> {
    if !x.is_finite() || !y.is_finite() {
        return Err("bad position".into());
    }
    let (win, c) = popup_win(app, slot)?;
    let size = win.inner_size().map_err(|e| e.to_string())?.to_logical::<f64>(win.scale_factor().map_err(|e| e.to_string())?);
    let (tab, host) = active_site_in(app, c).ok_or("no site to protect")?;
    let seq = SHIELD_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    let current = crate::shield::get_site_mode(app, &host)?;
    let title = MenuItem::with_id(app, "shield:title", format!("Blocking on {host}"), false, None::<&str>).map_err(|e| e.to_string())?;
    let sep = PredefinedMenuItem::separator(app).map_err(|e| e.to_string())?;
    let items = SHIELD_MODES
        .iter()
        .map(|(m, text)| CheckMenuItem::with_id(app, format!("shield:{seq}:{m}"), text, true, *m == current, None::<&str>))
        .collect::<tauri::Result<Vec<_>>>()
        .map_err(|e| e.to_string())?;
    let mut refs: Vec<&dyn IsMenuItem<Wry>> = vec![&title, &sep];
    refs.extend(items.iter().map(|i| i as &dyn IsMenuItem<Wry>));
    // The id says what a click does: it flips the current state. (Mac only until Phase 2c.)
    let dark_on = !crate::dark::is_off(&host);
    let sep2 = PredefinedMenuItem::separator(app).map_err(|e| e.to_string())?;
    let dark = CheckMenuItem::with_id(app, format!("dark:{seq}:{}", if dark_on { "off" } else { "on" }), "Dark Mode on This Site", true, dark_on, None::<&str>).map_err(|e| e.to_string())?;
    if cfg!(target_os = "macos") {
        refs.extend([&sep2 as &dyn IsMenuItem<Wry>, &dark]);
    }
    let sep3 = PredefinedMenuItem::separator(app).map_err(|e| e.to_string())?;
    let log = MenuItem::with_id(app, format!("rulelog:{seq}"), "What Iron did on this page\u{2026}", true, None::<&str>).map_err(|e| e.to_string())?;
    refs.extend([&sep3 as &dyn IsMenuItem<Wry>, &log]);
    let menu = Menu::with_items(app, &refs).map_err(|e| e.to_string())?;
    *SHIELD_POPUP.lock().unwrap_or_else(|e| e.into_inner()) = Some((seq, tab, host, c));
    menu.popup_at(win, LogicalPosition::new(x.clamp(0.0, size.width), y.clamp(0.0, size.height))).map_err(|e| e.to_string())
}

/// The latest key menu: (sequence number, tab id, origin it showed). Taken from the tab list in Rust
/// when the menu opens, never sent by the chrome. A click from an older menu does nothing.
#[cfg(any(target_os = "macos", windows))]
static PW_POPUP: Mutex<Option<(u64, u32, String)>> = Mutex::new(None);
#[cfg(any(target_os = "macos", windows))]
static PW_SEQ: AtomicU64 = AtomicU64::new(0);

/// "fill" or "lock" in a "pw:<seq>:<what>" id, if it is well formed and is for key menu `latest`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn pw_choice(id: &str, latest: u64) -> Option<&str> {
    let (seq, what) = id.strip_prefix("pw:")?.split_once(':')?;
    (seq.parse::<u64>().ok()? == latest && matches!(what, "fill" | "lock" | "strong")).then_some(what)
}

/// What the key menu is for: the active tab and its exact https origin, remembered as the latest
/// key menu. Err (shown by the chrome) if the page gets no fill. (The selftest calls it too.)
#[cfg(any(target_os = "macos", windows))]
pub fn pw_target(app: &AppHandle) -> Result<(u64, u32, String), String> {
    let snap = crate::tabs::snapshot(app);
    let t = snap.tabs.iter().find(|t| Some(t.id) == snap.active).ok_or(crate::tabs::FILL_NOT_HERE)?;
    let origin = crate::passwords::origin(&t.url)?;
    let seq = PW_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    let got = (seq, t.id, origin.as_str().to_string());
    *PW_POPUP.lock().unwrap_or_else(|e| e.into_inner()) = Some(got.clone());
    Ok(got)
}

/// Pop up the key menu at (x, y) logical px in the main window: the destination in ASCII (punycode)
/// form before anything is fetched, Fill Password, the product limit in plain words, and Lock
/// Passwords. Native, so it floats over the page and only Ali can click it.
#[cfg(target_os = "macos")]
pub fn pw_popup(app: &AppHandle, slot: impl Into<crate::ipc_guard::Caller>, x: f64, y: f64) -> Result<(), String> {
    if !x.is_finite() || !y.is_finite() {
        return Err("bad position".into());
    }
    let (win, _) = popup_win(app, slot)?;
    let size = win.inner_size().map_err(|e| e.to_string())?.to_logical::<f64>(win.scale_factor().map_err(|e| e.to_string())?);
    let (seq, _, origin) = pw_target(app)?;
    let host = origin.split_once("://").map_or("", |(_, h)| h);
    let e = |r: tauri::Result<MenuItem<Wry>>| r.map_err(|e| e.to_string());
    let title = e(MenuItem::with_id(app, "pw:title", format!("Passwords for {host}"), false, None::<&str>))?;
    let fill = e(MenuItem::with_id(app, format!("pw:{seq}:fill"), "Fill Password", true, None::<&str>))?;
    let limit = e(MenuItem::with_id(app, "pw:limit", "The site can read what Iron fills.", false, None::<&str>))?;
    let sep = PredefinedMenuItem::separator(app).map_err(|e| e.to_string())?;
    let lock = e(MenuItem::with_id(app, format!("pw:{seq}:lock"), "Lock Passwords", crate::mac::apw::is_paired(), None::<&str>))?;
    let menu = Menu::with_items(app, &[&title, &fill, &limit, &sep, &lock]).map_err(|e| e.to_string())?;
    menu.popup_at(win, LogicalPosition::new(x.clamp(0.0, size.width), y.clamp(0.0, size.height))).map_err(|e| e.to_string())
}

/// The key menu on Windows (Iron's own vault, winpw.rs): the host, Fill Password, Suggest Strong
/// Password, the product limit, then Passwords… (the list). Off an https page: only Passwords….
#[cfg(windows)]
pub fn pw_popup(app: &AppHandle, slot: impl Into<crate::ipc_guard::Caller>, x: f64, y: f64) -> Result<(), String> {
    if !x.is_finite() || !y.is_finite() {
        return Err("bad position".into());
    }
    let (win, _) = popup_win(app, slot)?;
    let size = win.inner_size().map_err(|e| e.to_string())?.to_logical::<f64>(win.scale_factor().map_err(|e| e.to_string())?);
    let e = |r: tauri::Result<MenuItem<Wry>>| r.map_err(|e| e.to_string());
    let manage = e(MenuItem::with_id(app, PW_MANAGE, "Passwords\u{2026}", true, None::<&str>))?;
    let menu = match pw_target(app) {
        Ok((seq, _, origin)) => {
            let host = origin.split_once("://").map_or("", |(_, h)| h);
            let title = e(MenuItem::with_id(app, "pw:title", format!("Passwords for {host}"), false, None::<&str>))?;
            let fill = e(MenuItem::with_id(app, format!("pw:{seq}:fill"), "Fill Password", true, None::<&str>))?;
            let strong = e(MenuItem::with_id(app, format!("pw:{seq}:strong"), "Suggest Strong Password", true, None::<&str>))?;
            let limit = e(MenuItem::with_id(app, "pw:limit", "The site can read what Iron fills.", false, None::<&str>))?;
            let sep = PredefinedMenuItem::separator(app).map_err(|e| e.to_string())?;
            Menu::with_items(app, &[&title, &fill, &strong, &limit, &sep, &manage]).map_err(|e| e.to_string())?
        }
        Err(_) => Menu::with_items(app, &[&manage]).map_err(|e| e.to_string())?,
    };
    menu.popup_at(win, LogicalPosition::new(x.clamp(0.0, size.width), y.clamp(0.0, size.height))).map_err(|e| e.to_string())
}

/// The key menu's Passwords… item (Windows): opens the Passwords pane.
#[cfg(windows)]
pub const PW_MANAGE: &str = "pw_manage";

/// Inspect (Cmd+Alt+I): Iron has no inspector of its own. With Developer Tools on, say where Safari's is;
/// off, say how to turn it on. A note only: it changes nothing.
fn inspect_note(app: &AppHandle) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let text = if crate::mac::devtools::inspector_on() {
            "In Safari, open the Develop menu, pick this Mac, then Iron. If Safari has no Develop menu, turn on \"Show features for web developers\" in Safari > Settings > Advanced."
        } else {
            "Turn on View > Developer Tools first. It lets Safari's Develop menu attach to Iron's tabs. It is off every time Iron starts."
        };
        let _ = crate::mac::cookies::alert(app, "Inspect with Safari", text, &[]);
    }
    #[cfg(not(target_os = "macos"))]
    let _ = app;
    Ok(())
}

pub fn run(app: &AppHandle, id: &str) -> Result<(), String> {
    use crate::tabs;
    if crate::addrmenu::claims(id) {
        return crate::addrmenu::run(app, id);
    }
    #[cfg(windows)]
    {
        if id == PW_MANAGE {
            crate::ipc_guard::emit_key(app, "show-passwords", ());
            return Ok(());
        }
        if id.starts_with("pw:") {
            // Only the latest key menu, for the tab and origin it showed (winpw.rs checks them again).
            let latest = PW_POPUP.lock().unwrap_or_else(|e| e.into_inner()).take();
            let Some((seq, tab, origin)) = latest else { return Ok(()) };
            match pw_choice(id, seq) {
                Some("fill") => crate::winpw::start_fill(app, tab, origin),
                Some("strong") => crate::winpw::start_strong(app, tab, origin),
                _ => {}
            }
            return Ok(());
        }
    }
    #[cfg(target_os = "macos")]
    {
        if id.starts_with("pw:") {
            // Only the latest key menu, for the tab and origin it showed (fill.rs checks them again).
            let latest = PW_POPUP.lock().unwrap_or_else(|e| e.into_inner()).take();
            let Some((seq, tab, origin)) = latest else { return Ok(()) };
            match pw_choice(id, seq) {
                Some("fill") => crate::mac::fill::start(app, Some(tab), Some(origin)),
                Some(_) => drop(std::thread::spawn(crate::mac::apw::lock)),
                None => {}
            }
            return Ok(());
        }
        if id == PW_FILL {
            // The menu bar fills the front window's tab: not while that window is minimized or hidden.
            match crate::wins::front_ok(app) {
                Ok(tab) => crate::mac::fill::start(app, Some(tab), None),
                Err(e) => crate::ipc_guard::emit_key(app, "pw-note", e),
            }
            return Ok(());
        }
        if id == PW_LOCK {
            // A stop can wait up to 2 s for Chrome to exit.
            drop(std::thread::spawn(crate::mac::apw::lock));
            return Ok(());
        }
    }
    if let Some(rest) = id.strip_prefix(crate::agent::MENU_ON).and_then(|r| r.strip_prefix(':')) {
        let Some((want, seen)) = agent_choice(rest) else { return Ok(()) };
        return crate::agent::set(app, want, seen).map(|_| ());
    }
    if id.starts_with("tabact:") {
        // Only the latest popup, and only for the tab it was opened on.
        let latest = TAB_POPUP.lock().unwrap_or_else(|e| e.into_inner()).take();
        let Some((seq, popup_tab)) = latest else { return Ok(()) };
        return match tabact_choice(id, seq) {
            Some((tab, action)) if tab == popup_tab => match action {
                "pin" | "unpin" => tabs::set_pinned(app, tab, action == "pin"),
                "mute" | "unmute" => tabs::set_muted(app, tab, action == "mute"),
                "dup" => tabs::duplicate(app, tab).map(|_| ()),
                "reload_all" => tabs::reload_all(app),
                "close_others" => tabs::close_many(app, tab, false).map(|_| ()),
                "new_window" => tabs::move_to_new_window(app, tab).map(|_| ()),
                _ => tabs::close_many(app, tab, true).map(|_| ()),
            },
            _ => Ok(()),
        };
    }
    if id.starts_with("share:") {
        // Only the latest popup, and only for the tab it was opened on.
        let latest = TAB_POPUP.lock().unwrap_or_else(|e| e.into_inner()).take();
        let Some((seq, popup_tab)) = latest else { return Ok(()) };
        return match share_choice(id, seq) {
            Some((tab, on)) if tab == popup_tab => {
                let r = tabs::share(app, tab, on);
                if r.is_ok() {
                    crate::agent_tools::note(if on { "shared a tab" } else { "stopped sharing a tab" }, "", &format!("tab {tab}"));
                }
                r
            }
            _ => Ok(()),
        };
    }
    if id.starts_with("shield:") || id.starts_with("dark:") || id.starts_with("rulelog:") {
        // Apply only if this is the latest popup and the user still views the same tab and site.
        let mut slot = SHIELD_POPUP.lock().unwrap_or_else(|e| e.into_inner());
        let Some((seq, tab, host, c)) = slot.clone() else { return Ok(()) };
        let (mode, dark) = (shield_choice(id, seq), dark_choice(id, seq));
        if log_choice(id, seq) && active_site_in(app, c) == Some((tab, host.clone())) {
            *slot = None;
            drop(slot);
            return to_popup(app, c, "show-rulelog", ());
        }
        if (mode.is_none() && dark.is_none()) || active_site_in(app, c) != Some((tab, host.clone())) {
            return Ok(());
        }
        *slot = None;
        drop(slot);
        if let Some(on) = dark {
            crate::dark::set_site(app, &host, on)?;
            crate::shield::reload_site(app, &host);
            return Ok(());
        }
        return crate::shield::set_site_mode(app, &host, mode.unwrap_or("full"));
    }
    if let Some(want) = id.strip_prefix(crate::grants::ANYSITE_MENU).and_then(|r| r.strip_prefix(':')) {
        let on = match want {
            "1" => true,
            "0" => false,
            _ => return Ok(()),
        };
        let r = crate::grants::set_anysite(app, on);
        sync_anysite(app);
        crate::agent_tools::note(if crate::grants::anysite() { "turned on Let Claude Visit Any Site" } else { "turned off Let Claude Visit Any Site" }, "", "");
        return r;
    }
    if id.starts_with(HIST_OPEN) || id.starts_with(HIST_REOPEN) {
        return hist_click(app, id);
    }
    if id.starts_with("bmfold:") {
        return fold_click(app, id);
    }
    if id.starts_with("bmfctx:") {
        return fctx_click(app, id);
    }
    if id.starts_with("bmact:") {
        // Only the latest popup and only its own bookmark: the state is taken only when the id matches it,
        // so a late event of an older popup does not use up the current one.
        let Some((popup_bm, popup_url, action, c)) = bm_take(id) else { return Ok(()) };
        // The row is read again for every action: the bookmark may be gone since the menu opened.
        let row = crate::bookmark_row(app, popup_bm, &popup_url)?;
        return match action {
            "edit" => to_popup(app, c, "bookmark-edit", row.id),
            "open" => crate::open_bookmark(app, c, row.id, &row.url).map(|_| ()),
            "remove" => {
                app.state::<crate::db::Db>().run(|c| crate::bookmarks::remove(c, row.id))?;
                crate::card_changed(app);
                Ok(())
            }
            _ => Ok(()),
        };
    }
    match id {
        BMBAR => {
            let r = crate::bmbar::set(app, !crate::bmbar::is_on());
            // The native item flips itself on click: put it back in step with the real state.
            sync_bmbar(app);
            r
        }
        DARK_PAGES => {
            let r = crate::dark::set_enabled(app, !crate::dark::is_on());
            // The native item flips itself on click: put it back in step with the real state.
            sync_dark(app);
            r
        }
        #[cfg(target_os = "macos")]
        SLEEP_TABS => {
            let r = crate::sleep::set(app, !crate::sleep::is_on());
            // The native item flips itself on click: put it back in step with the real state.
            sync_sleep(app);
            r
        }
        #[cfg(target_os = "macos")]
        WEB_SUGGEST => {
            let r = crate::websuggest::set(app, !crate::websuggest::is_on());
            sync_suggest(app);
            r
        }
        #[cfg(target_os = "macos")]
        ASK_SAVE => {
            let r = crate::downloads::ask_set(app, !crate::downloads::ask_on());
            sync_ask(app);
            r
        }
        // A new window with a Home tab (or the hidden last window comes back). Up to 8 (wins.rs).
        "new_window" => crate::wins::open_new(app).map(|_| ()),
        // The front window's tab; tabs::move_to_new_window refuses a tab Claude uses or a sealed one.
        MOVE_TAB_WINDOW => match tabs::active_id(app) {
            Some(t) => tabs::move_to_new_window(app, t).map(|_| ()),
            None => Ok(()),
        },
        "new_tab" => {
            #[cfg(target_os = "macos")]
            show_or_skip(app)?;
            tabs::open_home(app)?;
            focus_address(app)
        }
        "reopen_tab" => {
            #[cfg(target_os = "macos")]
            show_or_skip(app)?;
            tabs::reopen(app).map(|_| ())
        }
        "close_tab" => tabs::close_active(app),
        // The same as the red button: the window closes, Iron keeps running (mac/window.rs).
        "close_window" => crate::wins::key_window(app).map_or(Ok(()), |w| w.close().map_err(|e| e.to_string())),
        "focus_address" | "focus_address_k" => focus_address(app),
        "open_file" => open_file_panel(app),
        "view_source" => tabs::view_source(app),
        "reader" => tabs::reader_toggle(app, None),
        "bookmark_all" => crate::bmtools::bookmark_all(app),
        #[cfg(target_os = "macos")]
        BM_EXPORT => crate::bmtools::export(app),
        #[cfg(target_os = "macos")]
        BM_IMPORT => crate::bmtools::import(app),
        "inspect" => inspect_note(app),
        #[cfg(target_os = "macos")]
        PIP_PAGE => tabs::picture_in_picture(app, None),
        #[cfg(target_os = "macos")]
        DEV_TOOLS => {
            tabs::set_inspector(app, !crate::mac::devtools::inspector_on());
            // The native item flips itself on click: put it back in step with the real state.
            if let Some(c) = check_item(app, DEV_TOOLS) {
                let _ = c.set_checked(crate::mac::devtools::inspector_on());
            }
            Ok(())
        }
        "downloads" | "downloads_alt" => to_key(app, "show-downloads", ()),
        QR_PAGE => to_key(app, "show-qr", ()),
        // The chrome opens the sidebar and asks through the usual claude_ask, so the page text goes in `<page>`.
        #[cfg(target_os = "macos")]
        TRANSLATE_PAGE => {
            // The page menu item has no enabled state, so the View item's rule (a web page is shown) is checked here.
            if site_in(&tabs::snapshot(app)).is_none() {
                return Ok(());
            }
            to_key(app, "translate-page", crate::claude::translate_question(&preferred_language()))
        }
        // These four are only asks to the chrome, which owns the sidebar, the bookmark star and the find bar.
        "bookmark" => to_key(app, "toggle-bookmark", ()),
        "history" => to_key(app, "show-history", ()),
        "sidebar" => to_key(app, "toggle-sidebar", ()),
        "find" => show_find(app),
        "find_next" | "find_prev" => {
            let last = tabs::last_find();
            if last.is_empty() {
                return show_find(app);
            }
            let out = tabs::find_counted(app, crate::wins::key().into(), &last, id == "find_prev", true).unwrap_or_default();
            to_key(app, "find-result", out)
        }
        // Cmd+E: the page's selected text becomes the find text (the bar searches it as it opens).
        "use_selection" => {
            let text = tabs::selection_text(app).unwrap_or_default();
            if let Some(c) = crate::wins::key_chrome(app) {
                c.set_focus().map_err(|e| e.to_string())?;
            }
            to_key(app, "show-find", text)
        }
        "clear_data" => to_key(app, "show-clear", ()),
        "settings" => to_key(app, "show-settings", ()),
        "print" => tabs::print(app),
        "save_page" => tabs::save_page(app),
        #[cfg(target_os = "macos")]
        SHOT_PAGE => tabs::page_screenshot(app),
        #[cfg(target_os = "macos")]
        SHARE_PAGE => tabs::share_page(app),
        "reload" => tabs::on_active(app, tabs::reload),
        "zoom_in" => tabs::on_active(app, tabs::zoom_in),
        "zoom_out" => tabs::on_active(app, tabs::zoom_out),
        "zoom_reset" => tabs::on_active(app, tabs::zoom_reset),
        "reload_hard" => tabs::on_active(app, tabs::reload_hard),
        "stop" => tabs::on_active(app, tabs::stop),
        "back" | "back_alt" => tabs::on_active(app, tabs::back),
        "forward" | "forward_alt" => tabs::on_active(app, tabs::forward),
        "next_tab" | "next_tab_alt" | "next_tab_ctrl" | "next_tab_tab" => tabs::step(app, 1),
        "prev_tab" | "prev_tab_alt" | "prev_tab_ctrl" | "prev_tab_tab" => tabs::step(app, -1),
        "move_tab_left" => tabs::move_active(app, -1),
        "move_tab_right" => tabs::move_active(app, 1),
        "tab_last" => tabs::nth(app, None),
        "tab_search" => show_tab_search(app),
        _ => match id.strip_prefix("tab_").and_then(|n| n.parse::<usize>().ok()) {
            Some(n) if (1..=8).contains(&n) => tabs::nth(app, Some(n - 1)),
            _ => Ok(()), // ids with no action here
        },
    }
}

/// Show the window before a tab action. If it can not be shown the action is skipped (the test control
/// `showignore` runs it anyway).
#[cfg(target_os = "macos")]
fn show_or_skip(app: &AppHandle) -> Result<(), String> {
    match crate::mac::window::show(app) {
        Err(_) if !crate::mac::window::control("showignore") => Err("the window could not be shown".into()),
        _ => Ok(()),
    }
}

// Give keyboard focus to the chrome, then tell its UI to show the find bar.
fn show_find(app: &AppHandle) -> Result<(), String> {
    if let Some(c) = crate::wins::key_chrome(app) {
        c.set_focus().map_err(|e| e.to_string())?;
    }
    to_key(app, "show-find", String::new())
}

// Give keyboard focus to the chrome, then tell its UI to open the tab search.
fn show_tab_search(app: &AppHandle) -> Result<(), String> {
    if let Some(c) = crate::wins::key_chrome(app) {
        c.set_focus().map_err(|e| e.to_string())?;
    }
    to_key(app, "show-tab-search", ())
}

/// File > Open File (Cmd+O): the Open panel for a local web page, then a new tab through `tabs::open_file`,
/// which checks the file and its folder again (links.rs rules). The panel and the open run off the menu
/// thread: the panel on the main thread, the open on its own, as a link from another app does.
fn open_file_panel(app: &AppHandle) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        show_or_skip(app)?;
        let app = app.clone();
        std::thread::spawn(move || {
            let Some(path) = crate::mac::pagetools::choose_page(&app) else { return };
            let opened = Url::from_file_path(&path).map_err(|_| "not a file path".to_string()).and_then(|u| crate::tabs::open_file(&app, &u));
            if let Err(e) = opened {
                crate::crumbs::note("open_file", &format!("not opened: {e}"));
            }
        });
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = app;
        Err("Not available on Windows yet.".into())
    }
}

// Give keyboard focus to the chrome, then tell its UI to select the address bar.
fn focus_address(app: &AppHandle) -> Result<(), String> {
    if let Some(c) = crate::wins::key_chrome(app) {
        c.set_focus().map_err(|e| e.to_string())?;
    }
    to_key(app, "focus-address", ())
}

/// The Mac's first preferred language as an English name ("French (France)"). NSLocale is called by
/// name (no extra crate feature). Empty when it cannot be read.
#[cfg(target_os = "macos")]
pub fn preferred_language() -> String {
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_foundation::{NSArray, NSString};
    let Some(cls) = AnyClass::get(c"NSLocale") else { return String::new() };
    // SAFETY: +preferredLanguages returns an NSArray of NSString; +localeWithLocaleIdentifier: takes an
    // NSString and returns an NSLocale; -localizedStringForLocaleIdentifier: takes one and returns one or nil.
    unsafe {
        let all: Option<Retained<NSArray<NSString>>> = objc2::msg_send![cls, preferredLanguages];
        let Some(first) = all.and_then(|a| a.firstObject()) else { return String::new() };
        let en: Option<Retained<AnyObject>> = objc2::msg_send![cls, localeWithLocaleIdentifier: &*NSString::from_str("en")];
        let name: Option<Retained<NSString>> = en.and_then(|l| objc2::msg_send![&*l, localizedStringForLocaleIdentifier: &*first]);
        name.map(|n| n.to_string()).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::{agent_choice, bm_take, Caller, BM_POPUP, fctx_take, fold_take, FoldPick, FCTX_POPUP, FOLD_POPUP, dark_choice, hist_choice, hist_label, log_choice, pw_choice, share_choice, shield_choice, tabact_choice, SHORTCUTS};

    #[test]
    fn history_labels_and_ids() {
        assert_eq!(hist_label("Hello", "https://a.test/"), "Hello");
        assert_eq!(hist_label("", "https://a.test/x"), "https://a.test/x");
        assert_eq!(hist_label("a\u{202E}b\n", "https://a.test/"), "ab");
        assert_eq!(hist_label("\n", "\n"), "Untitled");
        let long = hist_label(&"\u{e9}".repeat(80), "https://a.test/");
        assert_eq!(long.chars().count(), 51);
        assert!(long.ends_with('\u{2026}'));
        assert_eq!(hist_choice("3:7", 3), Some(7));
        assert_eq!(hist_choice("2:7", 3), None, "an older list");
        assert_eq!(hist_choice("3:x", 3), None);
        assert_eq!(hist_choice("3", 3), None);
    }

    #[test]
    fn tab_action_ids_are_checked() {
        assert_eq!(tabact_choice("tabact:7:3:dup", 7), Some((3, "dup")));
        assert_eq!(tabact_choice("tabact:7:3:mute", 7), Some((3, "mute")));
        assert_eq!(tabact_choice("tabact:7:3:unmute", 7), Some((3, "unmute")));
        assert_eq!(tabact_choice("tabact:7:3:close_right", 7), Some((3, "close_right")));
        assert_eq!(tabact_choice("tabact:7:3:new_window", 7), Some((3, "new_window")));
        assert_eq!(tabact_choice("tabact:6:3:dup", 7), None); // stale popup
        for bad in ["tabact:7:3", "tabact:7:3:", "tabact:7:3:delete", "tabact:7:x:dup", "tabact:7:3:dup:1", "tabact:x:3:dup", "share:7:3:on", "tab_search", ""] {
            assert_eq!(tabact_choice(bad, 7), None, "{bad}");
        }
    }

    #[test]
    fn pw_ids_are_checked() {
        assert_eq!(pw_choice("pw:7:fill", 7), Some("fill"));
        assert_eq!(pw_choice("pw:7:lock", 7), Some("lock"));
        assert_eq!(pw_choice("pw:6:fill", 7), None); // stale menu
        for bad in ["pw:7:fill:1", "pw:7", "pw:7:", "pw:x:fill", "pw::fill", "pw:title", "pw:limit", "pw:7:submit", "pw_fill", ""] {
            assert_eq!(pw_choice(bad, 7), None, "{bad}");
        }
    }

    #[test]
    fn agent_ids_are_checked() {
        assert_eq!(agent_choice("1:7"), Some((true, 7)));
        assert_eq!(agent_choice("0:0"), Some((false, 0)));
        for bad in ["", "1", "1:", "2:7", "1:x", "1:-1", ":7", "1:7:8"] {
            assert_eq!(agent_choice(bad), None, "{bad}");
        }
    }

    #[test]
    fn dark_ids_are_checked() {
        assert_eq!(dark_choice("dark:7:on", 7), Some(true));
        assert_eq!(dark_choice("dark:7:off", 7), Some(false));
        assert_eq!(dark_choice("dark:6:on", 7), None); // stale popup
        for bad in ["dark:7:maybe", "dark:7", "dark:x:on", "dark::on", "shield:7:on", "dark_pages", ""] {
            assert_eq!(dark_choice(bad, 7), None, "{bad}");
        }
    }

    #[test]
    fn share_ids_are_checked() {
        assert_eq!(share_choice("share:7:3:on", 7), Some((3, true)));
        assert_eq!(share_choice("share:7:3:off", 7), Some((3, false)));
        assert_eq!(share_choice("share:6:3:on", 7), None); // stale popup
        for bad in ["share:7:3", "share:7:3:maybe", "share:7:x:on", "share:7::on", "share:7:3:on:1", "share:x:3:on", "share:7:-1:on", "shield:7:3:on", ""] {
            assert_eq!(share_choice(bad, 7), None, "{bad}");
        }
    }

    #[test]
    fn log_ids_are_checked() {
        assert!(log_choice("rulelog:7", 7));
        for bad in ["rulelog:6", "rulelog:", "rulelog:x", "rulelog:7:on", "shield:7:full", ""] {
            assert!(!log_choice(bad, 7), "{bad}");
        }
    }

    #[test]
    fn shield_ids_are_checked() {
        assert_eq!(shield_choice("shield:7:light", 7), Some("light"));
        assert_eq!(shield_choice("shield:6:light", 7), None); // stale popup
        assert_eq!(shield_choice("shield:7:nuke", 7), None); // unknown mode
        for bad in ["shield:light", "shield:x:off", "shield:7", "shield:7:", "shield:title", "off", ""] {
            assert_eq!(shield_choice(bad, 7), None, "{bad}");
        }
    }

    /// The popup states are globals: the tests that set them take turns.
    static POPUP_TEST: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn bookmark_menu_events_use_only_their_own_popup() {
        let _t = POPUP_TEST.lock().unwrap_or_else(|e| e.into_inner());
        let a = Caller { slot: 1, gen: 4 };
        *BM_POPUP.lock().unwrap() = Some((8, 3, "https://a.test/".to_string(), a));
        // An older popup's event, another bookmark, a bad action and bad shapes leave the state alone.
        for bad in ["bmact:7:3:open", "bmact:8:4:open", "bmact:8:3:nope", "bmact:8:3", "bmact:8:3:open:x", "bmact:x:3:open", "tabact:8:3:open"] {
            assert_eq!(bm_take(bad), None, "{bad}");
            assert!(BM_POPUP.lock().unwrap().is_some(), "{bad} used up the popup");
        }
        assert_eq!(bm_take("bmact:8:3:edit"), Some((3, "https://a.test/".to_string(), "edit", a)));
        assert!(BM_POPUP.lock().unwrap().is_none());
        assert_eq!(bm_take("bmact:8:3:edit"), None, "one choice per popup");
    }

    #[test]
    fn folder_menu_events_use_only_their_own_popup() {
        let _t = POPUP_TEST.lock().unwrap_or_else(|e| e.into_inner());
        let map: std::collections::BTreeMap<i64, String> = [(3, "https://a.test/".to_string())].into_iter().collect();
        let a = Caller { slot: 1, gen: 4 };
        *FOLD_POPUP.lock().unwrap() = Some((8, map, a));
        // An older dropdown, a bookmark that is not in it, and bad shapes leave the state alone.
        for bad in ["bmfold:7:3", "bmfold:8:4", "bmfold:8:x", "bmfold:8", "bmfold:8:3:x", "bmfold:x:3", "bmact:8:3"] {
            assert_eq!(fold_take(bad), None, "{bad}");
            assert!(FOLD_POPUP.lock().unwrap().is_some(), "{bad} used up the dropdown");
        }
        assert_eq!(fold_take("bmfold:8:3"), Some((FoldPick::Open(3, "https://a.test/".to_string()), a)));
        assert_eq!(fold_take("bmfold:8:3"), None, "one choice per dropdown");
        *FOLD_POPUP.lock().unwrap() = Some((9, Default::default(), a));
        assert_eq!(fold_take("bmfold:9:more"), Some((FoldPick::More, a)));
        *FCTX_POPUP.lock().unwrap() = Some((5, 2, "Work".to_string(), a));
        for bad in ["bmfctx:4:2:delete", "bmfctx:5:3:delete", "bmfctx:5:2:nope", "bmfctx:5:2", "bmfctx:5:2:delete:x"] {
            assert_eq!(fctx_take(bad), None, "{bad}");
            assert!(FCTX_POPUP.lock().unwrap().is_some());
        }
        assert_eq!(fctx_take("bmfctx:5:2:rename"), Some((2, "Work".to_string(), "rename", a)));
        assert_eq!(fctx_take("bmfctx:5:2:rename"), None);
    }

    /// Round 3: a bookmark popup in window A, then window B opens a popup of another kind (a folder menu)
    /// before A's pick is handled. A's Open and Edit still go to A: each popup keeps its own window.
    /// Control: B's folder menu pick goes to B, so the two are really told apart.
    #[test]
    fn popup_picks_go_to_their_own_window() {
        let _t = POPUP_TEST.lock().unwrap_or_else(|e| e.into_inner());
        let (a, b) = (Caller { slot: 1, gen: 11 }, Caller { slot: 2, gen: 12 });
        *BM_POPUP.lock().unwrap() = Some((20, 3, "https://a.test/".to_string(), a));
        *FCTX_POPUP.lock().unwrap() = Some((21, 2, "Work".to_string(), b));
        assert_eq!(bm_take("bmact:20:3:open").map(|t| t.3), Some(a));
        assert_eq!(fctx_take("bmfctx:21:2:delete").map(|t| t.3), Some(b));
    }

    #[test]
    fn ids_and_accelerators_are_unique() {
        for (i, a) in SHORTCUTS.iter().enumerate() {
            for b in &SHORTCUTS[i + 1..] {
                assert!(a.0 != b.0 && a.2 != b.2, "{a:?} {b:?}");
            }
        }
    }
}
