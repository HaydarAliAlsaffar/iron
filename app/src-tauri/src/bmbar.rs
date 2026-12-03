// The bookmarks bar switch (View > Always Show Bookmarks Bar, Settings). Off by default: a marker file in
// the data folder says "on". No timer, no thread: the chrome draws the bar, Rust only keeps the choice.
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::{AppHandle, Manager};

const MARKER: &str = "bookmarks-bar";
static ON: AtomicBool = AtomicBool::new(false);

pub fn is_on() -> bool {
    ON.load(Ordering::SeqCst)
}

/// Read the saved choice. Call once at start, after the data folder is known.
pub fn start(dir: &std::path::Path) {
    ON.store(dir.join(MARKER).is_file(), Ordering::SeqCst);
}

/// The menu click or the Settings box. The marker is written first and the switch follows only if that worked.
pub fn set(app: &AppHandle, on: bool) -> Result<(), String> {
    let marker = app.state::<crate::db::DataDir>().0.join(MARKER);
    if on {
        std::fs::write(&marker, b"on").map_err(|e| e.to_string())?;
    } else if marker.exists() {
        std::fs::remove_file(&marker).map_err(|e| e.to_string())?;
    }
    ON.store(on, Ordering::SeqCst);
    Ok(())
}
