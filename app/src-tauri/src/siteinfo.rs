// The commands behind the site info panel (what a site may use, E4) and the QR code popover (E11).
// Chrome or popover webview only (guard_ui). Every address comes from Rust's own tab list, never from
// the caller; a site key from the caller is checked by permissions::valid_site.
use serde::Serialize;
use tauri::{AppHandle, Manager, Url, Webview};

use crate::ipc_guard;

#[derive(Serialize)]
pub struct SitePerms {
    /// The tab's https site, or None (a page that cannot hold choices).
    pub site: Option<String>,
    /// Every stored choice (the panel shows this site's, the list shows all).
    all: Vec<crate::permissions::Entry>,
}

#[tauri::command]
pub async fn site_perms(webview: Webview, tab: Option<u32>) -> Result<SitePerms, String> {
    ipc_guard::guard_ui(&webview)?;
    if let Some(t) = tab {
        crate::chrome_tab_cmd(&webview, t)?;
    }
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

#[derive(Serialize)]
pub struct SiteInfo {
    /// "Connection is secure" and the like. None for a page that is not http or https.
    pub connection: Option<&'static str>,
    /// Who issued the certificate, if WebKit's trust gives it.
    pub issuer: Option<String>,
    /// The site the cookies are counted and deleted by (its registrable domain).
    pub site: Option<String>,
    pub cookies: Option<usize>,
    /// Binds Delete site data to this page: the command refuses it once the tab is on another page. None: nothing may be deleted here.
    pub token: Option<String>,
}

/// The connection line for the COMMITTED page `scheme`. `sec` is WebKit's (hasOnlySecureContent, a server trust exists);
/// None when the view could not say. "Secure" needs both: a load that has not been validated yet has no trust.
fn connection_line(scheme: &str, sec: Option<(bool, bool)>) -> Option<&'static str> {
    match (scheme, sec) {
        ("http", _) => Some("Not secure"),
        ("https", Some((true, true))) => Some("Connection is secure"),
        ("https", Some((false, true))) => Some("Some parts of this page are not secure"),
        ("https", Some((_, false))) => Some("Checking connection"),
        _ => None,
    }
}

/// Selftest: runs right after the cookie count, so a test can move the tab during the wait.
#[cfg(feature = "selftest")]
pub static AFTER_COUNT: std::sync::Mutex<Option<std::sync::Arc<dyn Fn() + Send + Sync>>> = std::sync::Mutex::new(None);

/// What the panel shows about the tab's connection and its site's cookies. Read when the panel opens and when its tab commits or finishes loading.
#[tauri::command]
pub async fn site_info(webview: Webview, tab: u32) -> Result<SiteInfo, String> {
    crate::chrome_tab_cmd(&webview, tab)?;
    Ok(info_for(webview.app_handle(), tab))
}

pub fn info_for(app: &AppHandle, tab: u32) -> SiteInfo {
    // The committed address (the tab list's), not the view's, which can already be the next load.
    let scheme = crate::tabs::snapshot(app).tabs.into_iter().find(|t| t.id == tab).and_then(|t| Url::parse(&t.url).ok()).map(|u| u.scheme().to_string()).unwrap_or_default();
    let sec = crate::tabs::security_of(app, tab);
    // The site and its token come from one read of the tab. The cookie wait below can overlap a navigation,
    // so the token is kept only if a second read, after the wait, is the same page.
    #[cfg(target_os = "macos")]
    let first = crate::mac::sitedata::site_and_token(app, tab);
    #[cfg(not(target_os = "macos"))]
    let first: Option<(String, Option<String>)> = None;
    let site = first.as_ref().map(|f| f.0.clone());
    #[cfg(target_os = "macos")]
    let cookies = site.clone().and_then(|k| crate::mac::cookies::count_site(app, k).ok());
    #[cfg(not(target_os = "macos"))]
    let cookies = None;
    #[cfg(feature = "selftest")]
    if let Some(hook) = AFTER_COUNT.lock().ok().and_then(|h| h.clone()) {
        hook();
    }
    let issuer = if scheme == "https" { sec.as_ref().and_then(|s| s.2.clone()) } else { None };
    #[cfg(target_os = "macos")]
    let token = first.and_then(|f| f.1).filter(|t| crate::mac::sitedata::token_of(app, tab).as_ref() == Some(t));
    #[cfg(not(target_os = "macos"))]
    let token = None;
    SiteInfo { connection: connection_line(&scheme, sec.map(|s| (s.0, s.1))), issuer, site, cookies, token }
}

/// Delete this tab's site's cookies and website data (nothing of any other site), then reload the tab.
/// Returns how many records went.
#[tauri::command]
pub async fn site_data_clear(webview: Webview, tab: u32, token: String) -> Result<usize, String> {
    crate::chrome_tab_cmd(&webview, tab)?;
    #[cfg(target_os = "macos")]
    return crate::mac::sitedata::clear_tab(webview.app_handle(), tab, &token);
    #[cfg(not(target_os = "macos"))]
    Err(format!("Not on this system yet ({tab}, {}).", token.len()))
}

#[cfg(test)]
mod tests {
    use super::connection_line;

    #[test]
    fn the_connection_line() {
        assert_eq!(connection_line("https", Some((true, true))), Some("Connection is secure"));
        assert_eq!(connection_line("https", Some((false, true))), Some("Some parts of this page are not secure"));
        assert_eq!(connection_line("https", Some((true, false))), Some("Checking connection"), "no trust yet: never secure");
        assert_eq!(connection_line("https", Some((false, false))), Some("Checking connection"));
        assert_eq!(connection_line("https", None), None);
        assert_eq!(connection_line("http", Some((true, true))), Some("Not secure"));
        assert_eq!(connection_line("http", None), Some("Not secure"));
        for s in ["file", "tauri", "about", "javascript", ""] {
            assert_eq!(connection_line(s, Some((true, true))), None, "{s}");
        }
    }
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
    crate::chrome_tab_cmd(&webview, tab)?;
    qr_png(webview.app_handle(), tab)
}

#[tauri::command]
pub async fn qr_copy(webview: Webview, tab: u32) -> Result<(), String> {
    crate::chrome_tab_cmd(&webview, tab)?;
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
    crate::chrome_tab_cmd(&webview, tab)?;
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
