// The commands behind the site info panel (what a site may use, E4) and the QR code popover (E11).
// Chrome or popover webview only (guard_ui). Every address comes from Rust's own tab list, never from
// the caller; a site key from the caller is checked by permissions::valid_site.
use serde::Serialize;
use tauri::{AppHandle, Manager, Url, Webview};

use crate::ipc_guard;

#[derive(Serialize)]
pub struct SitePerms {
    /// The tab's https site, or None (a page that cannot hold choices).
    site: Option<String>,
    /// Every stored choice (the panel shows this site's, the list shows all).
    all: Vec<crate::permissions::Entry>,
}

#[tauri::command]
pub async fn site_perms(webview: Webview, tab: Option<u32>) -> Result<SitePerms, String> {
    ipc_guard::guard_ui(&webview)?;
    let app = webview.app_handle();
    let site = tab.and_then(|id| crate::tabs::url_of(app, id)).and_then(|u| Url::parse(&u).ok()).and_then(|u| crate::permissions::site_of(&u));
    Ok(SitePerms { site, all: crate::permissions::list(app) })
}

/// `perm` is camera or microphone; `decision` is allow, block or ask.
#[tauri::command]
pub async fn site_perm_set(webview: Webview, site: String, perm: String, decision: String) -> Result<(), String> {
    ipc_guard::guard_ui(&webview)?;
    crate::permissions::set(webview.app_handle(), &site, &perm, &decision)?;
    crate::menu::sync_site_perms(webview.app_handle());
    Ok(())
}

#[tauri::command]
pub async fn site_perm_reset(webview: Webview, site: String) -> Result<(), String> {
    ipc_guard::guard_ui(&webview)?;
    crate::permissions::reset(webview.app_handle(), &site)?;
    crate::menu::sync_site_perms(webview.app_handle());
    Ok(())
}

/// The PNG of the code for the tab's address. Only web pages.
pub fn qr_png(app: &AppHandle, tab: u32) -> Result<Vec<u8>, String> {
    let url = crate::tabs::url_of(app, tab).ok_or("No such tab.")?;
    #[cfg(target_os = "macos")]
    return crate::mac::qr::png(&url);
    #[cfg(not(target_os = "macos"))]
    Err(format!("No QR code on this system yet ({} bytes).", url.len()))
}

#[tauri::command]
pub async fn qr_code(webview: Webview, tab: u32) -> Result<Vec<u8>, String> {
    ipc_guard::guard_ui(&webview)?;
    qr_png(webview.app_handle(), tab)
}

#[tauri::command]
pub async fn qr_copy(webview: Webview, tab: u32) -> Result<(), String> {
    ipc_guard::guard_ui(&webview)?;
    let png = qr_png(webview.app_handle(), tab)?;
    #[cfg(target_os = "macos")]
    return crate::mac::qr::copy(&png);
    #[cfg(not(target_os = "macos"))]
    Err(format!("Not on this system yet ({}).", png.len()))
}

/// Save into the Downloads folder as `iron-qr-<host>.png` (a number is added if the name is taken).
/// No save panel: one click, and the panel says where it went. Returns the file name.
#[tauri::command]
pub async fn qr_save(webview: Webview, tab: u32) -> Result<String, String> {
    ipc_guard::guard_ui(&webview)?;
    let app = webview.app_handle();
    let png = qr_png(app, tab)?;
    let host = crate::tabs::url_of(app, tab).and_then(|u| Url::parse(&u).ok()).and_then(|u| u.host_str().map(str::to_string)).unwrap_or_default();
    let host: String = host.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '-').take(60).collect();
    let dir = app.path().download_dir().map_err(|_| "No Downloads folder.".to_string())?;
    for n in 0..100 {
        let name = if n == 0 { format!("iron-qr-{host}.png") } else { format!("iron-qr-{host}-{n}.png") };
        // create_new: never overwrite a file that is there.
        match std::fs::OpenOptions::new().write(true).create_new(true).open(dir.join(&name)) {
            Ok(mut f) => {
                use std::io::Write;
                f.write_all(&png).map_err(|_| "Could not save the picture.".to_string())?;
                return Ok(name);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return Err("Could not save the picture.".into()),
        }
    }
    Err("Could not save the picture.".into())
}
