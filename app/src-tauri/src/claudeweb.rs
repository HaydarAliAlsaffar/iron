// Windows: the Claude sidebar is regular Claude (claude.ai), Ali's own account, chats and projects
// (Ali, 15/12/26: "I want regular claude, not claude code"). One claude.ai view per window, docked in
// the sidebar's place. It is a plain web page, not a tab: no agent tool, no chrome command and no
// page can reach it, and it has no IPC. Ali signs in himself; the sign-in stays in WebView2's own
// cookie store like any site. Claude acting on Iron's pages goes through the Claude desktop app and
// Iron's MCP (claude.rs `desktop_config`), not through this view.
// - It loads only Claude's and the sign-in providers' https pages. Any other address (a link in a chat,
//   a new window) opens as a normal Iron tab next to the active one.
// - Camera, microphone and other permissions: denied (shortcut: voice mode needs a per-site choice).
use tauri::webview::{NewWindowResponse, PermissionResponse};
use tauri::{AppHandle, LogicalPosition, LogicalSize, Manager, Url, WebviewBuilder, WebviewUrl};

const START: &str = "https://claude.ai/new";

fn label(slot: u8) -> String {
    format!("claudeweb-{slot}")
}

/// Hosts the panel itself may show (Claude and its sign-in pages).
fn own(u: &Url) -> bool {
    if u.scheme() == "about" {
        return true;
    }
    let Some(h) = u.host_str().filter(|_| u.scheme() == "https") else { return false };
    let under = |d: &str| h == d || h.ends_with(&format!(".{d}"));
    under("claude.ai") || under("claude.com") || under("anthropic.com") || h == "accounts.google.com" || h == "appleid.apple.com" || h == "challenges.cloudflare.com"
}

/// Show the panel of window `slot` at (x, y, w, h) in logical pixels, or hide it. Off the main thread
/// (add_child waits for it).
pub fn place(app: &AppHandle, slot: u8, show: bool, x: f64, y: f64, w: f64, h: f64) -> Result<(), String> {
    let l = label(slot);
    if let Some(v) = app.get_webview(&l) {
        if !show {
            return v.hide().map_err(|e| e.to_string());
        }
        v.set_position(LogicalPosition::new(x, y)).map_err(|e| e.to_string())?;
        v.set_size(LogicalSize::new(w.max(1.0), h.max(1.0))).map_err(|e| e.to_string())?;
        return v.show().map_err(|e| e.to_string());
    }
    if !show {
        return Ok(());
    }
    let win = crate::wins::window(app, slot).ok_or("no window")?;
    let (nav_app, new_app) = (app.clone(), app.clone());
    let start = Url::parse(START).map_err(|e| e.to_string())?;
    let b = WebviewBuilder::new(&l, WebviewUrl::External(start))
        .disable_drag_drop_handler()
        .on_navigation(move |u| {
            if own(u) {
                return true;
            }
            // A link out of a chat: a normal Iron tab in this window.
            if matches!(u.scheme(), "http" | "https") {
                let (app, u) = (nav_app.clone(), u.clone());
                std::thread::spawn(move || drop(crate::tabs::open_after_active(&app, u, slot)));
            }
            false
        })
        .on_new_window(move |u, _| {
            if matches!(u.scheme(), "http" | "https") {
                let app = new_app.clone();
                std::thread::spawn(move || drop(crate::tabs::open_after_active(&app, u, slot)));
            }
            NewWindowResponse::Deny
        })
        .on_permission_request(|_, _| PermissionResponse::Deny);
    win.add_child(b, LogicalPosition::new(x, y), LogicalSize::new(w.max(1.0), h.max(1.0))).map_err(|e| e.to_string())?;
    Ok(())
}

pub const DESKTOP_MENU: &str = "claude_desktop_connect";

/// Agent > Connect Claude Desktop App (only Ali's click reaches it): adds Iron to the Claude desktop
/// app's MCP servers (%APPDATA%\Claude\claude_desktop_config.json, every other entry kept), as
/// `Iron.exe --mcp-bridge`. Then regular Claude in the desktop app can act in Iron while
/// Agent > Let Claude Control Iron is on, with the same questions and limits as always.
pub fn connect_desktop(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || {
        let text = match write_desktop() {
            Ok(()) => "Iron is added to the Claude desktop app. Quit and reopen the Claude app, then turn on Agent > Let Claude Control Iron.".to_string(),
            Err(e) => format!("Could not add Iron to the Claude desktop app: {e}"),
        };
        crate::ipc_guard::emit_key(&app, "note", text);
    });
}

fn write_desktop() -> Result<(), String> {
    use std::io::Read;
    let dir = std::path::PathBuf::from(std::env::var_os("APPDATA").ok_or("no APPDATA")?).join("Claude");
    if !dir.is_dir() {
        return Err("the Claude desktop app is not set up on this PC".into());
    }
    let file = dir.join("claude_desktop_config.json");
    let mut cfg = serde_json::json!({});
    if file.is_file() {
        let mut bytes = Vec::new();
        std::fs::File::open(&file).and_then(|f| f.take(1 << 20).read_to_end(&mut bytes)).map_err(|_| "its settings file could not be read".to_string())?;
        cfg = serde_json::from_slice(&bytes).map_err(|_| "its settings file is not valid JSON, so Iron left it alone".to_string())?;
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let obj = cfg.as_object_mut().ok_or("its settings file is not a JSON object")?;
    let servers = obj.entry("mcpServers").or_insert_with(|| serde_json::json!({}));
    let servers = servers.as_object_mut().ok_or("its mcpServers entry is not an object")?;
    servers.insert("iron".into(), serde_json::json!({ "command": exe.to_string_lossy(), "args": ["--mcp-bridge"] }));
    let tmp = dir.join("claude_desktop_config.json.iron-tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(&cfg).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &file).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_claude_and_sign_in_pages_stay_in_the_panel() {
        let ok = |s: &str| own(&Url::parse(s).unwrap());
        assert!(ok("https://claude.ai/new"));
        assert!(ok("https://www.anthropic.com/legal"));
        assert!(ok("https://accounts.google.com/o/oauth2"));
        assert!(!ok("http://claude.ai/"));
        assert!(!ok("https://evilclaude.ai/"));
        assert!(!ok("https://example.com/"));
    }
}
