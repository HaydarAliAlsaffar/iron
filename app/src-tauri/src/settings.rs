// The Settings pane (Cmd+,). It lists the View menu switches and calls the same setters the menu
// calls, then moves the menu's check mark, so the menu and the pane always agree. The Agent switches
// are not here: only a click on the native menu may turn those on.
use serde::Serialize;
use tauri::AppHandle;

#[derive(Serialize)]
pub struct Settings {
    pub dark: bool,
    // The three below are Mac only: off the Mac they are left out and the pane hides the row.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sleep: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ask: Option<bool>,
    /// "ask", "on" or "off" (websuggest::state_name).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggest: Option<&'static str>,
    pub bmbar: bool,
    /// Pinch to zoom pages (Mac only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pinch: Option<bool>,
    /// Let Claude Act Without Asking, shown only: the Agent menu and Touch ID set it, never `set`.
    pub free: bool,
}

#[cfg(target_os = "macos")]
fn pinch_on() -> bool {
    crate::mac::pinch::is_on()
}
#[cfg(not(target_os = "macos"))]
fn pinch_on() -> bool {
    false
}

pub fn get() -> Settings {
    let mac = cfg!(target_os = "macos");
    Settings {
        dark: crate::dark::is_on(),
        sleep: mac.then(crate::sleep::is_on),
        ask: mac.then(crate::downloads::ask_on),
        suggest: mac.then(crate::websuggest::state_name),
        bmbar: crate::bmbar::is_on(),
        pinch: mac.then(pinch_on),
        free: crate::grants::full(),
    }
}

/// `name` is dark, sleep, ask, suggest or bmbar. Anything else is refused.
pub fn set(app: &AppHandle, name: &str, on: bool) -> Result<(), String> {
    match name {
        "bmbar" => {
            crate::bmbar::set(app, on)?;
            crate::menu::sync_bmbar(app);
            Ok(())
        }
        #[cfg(target_os = "macos")]
        "pinch" => crate::mac::pinch::set(app, on),
        "dark" => {
            crate::dark::set_enabled(app, on)?;
            crate::menu::sync_dark(app);
            Ok(())
        }
        #[cfg(target_os = "macos")]
        "sleep" => {
            crate::sleep::set(app, on)?;
            crate::menu::sync_sleep(app);
            Ok(())
        }
        #[cfg(target_os = "macos")]
        "ask" => {
            crate::downloads::ask_set(app, on)?;
            crate::menu::sync_ask(app);
            Ok(())
        }
        #[cfg(target_os = "macos")]
        "suggest" => {
            crate::websuggest::set(app, on)?;
            crate::menu::sync_suggest(app);
            Ok(())
        }
        _ => Err("Unknown setting.".into()),
    }
}
