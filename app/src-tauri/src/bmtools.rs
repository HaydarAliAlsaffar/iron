// Bookmark All Tabs, Export Bookmarks and Import Bookmarks from HTML (G4). Menu items only: they act on
// Ali's own click, and no command, agent tool or page can reach them. The work reuses the folder tables
// and `bookmarks::add_batch` (which checks every address and title). The file format is in bmhtml.rs.
use tauri::{AppHandle, Manager};

use crate::bookmarks::{clean_title, Import};

pub const IMPORT_FOLDER: &str = "Imported bookmarks";
const BUDGET: std::time::Duration = std::time::Duration::from_secs(20);

/// A short line for the chrome's note strip.
fn say(app: &AppHandle, text: String) {
    let _ = tauri::Emitter::emit_to(app, crate::ipc_guard::CHROME, "note", text);
}

/// Every open web tab goes into ONE new top-level folder named with today's date (a taken name gets " (2)").
/// A tab whose address is already a bookmark stays where it is: Iron keeps one row per address. Returns
/// (added, skipped).
pub fn all_tabs(app: &AppHandle) -> Result<(usize, usize), String> {
    let now = crate::db::now_ms();
    let items: Vec<Import> = crate::tabs::snapshot(app)
        .tabs
        .into_iter()
        .filter(|t| !t.url.is_empty() && !t.agent)
        .map(|t| (t.url.clone(), clean_title(if t.title.trim().is_empty() { &t.url } else { &t.title }), now, None))
        .collect();
    let name = format!("Tabs {}", crate::sync::today());
    let deadline = std::time::Instant::now() + BUDGET;
    let (added, skipped) = app.state::<crate::db::Db>().run(|c| crate::bookmarks::add_batch(c, &items, &[], &name, deadline))?;
    if added > 0 {
        crate::sync_app::changed(app);
    }
    Ok((added, skipped))
}

/// Presses of Bookmark All Tabs that have finished (the selftest waits on it).
#[cfg(feature = "selftest")]
pub static ALL_DONE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Bookmark All Tabs (Cmd+Shift+D). The menu click is on the main thread, so the database work goes to a worker
/// (a busy database must not freeze the window).
pub fn bookmark_all(app: &AppHandle) -> Result<(), String> {
    let app = app.clone();
    std::thread::spawn(move || {
        say(&app, match all_tabs(&app) {
            Ok((0, 0)) => "No tabs to bookmark.".into(),
            Ok((0, s)) => format!("Nothing new: {s} tab{} already bookmarked or not a web page.", if s == 1 { " is" } else { "s are" }),
            Ok((a, 0)) => format!("Bookmarked {a} tab{}.", if a == 1 { "" } else { "s" }),
            Ok((a, s)) => format!("Bookmarked {a} tab{}. Skipped {s} (already bookmarked or not a web page).", if a == 1 { "" } else { "s" }),
            Err(e) => format!("Could not bookmark the tabs: {e}"),
        });
        #[cfg(feature = "selftest")]
        ALL_DONE.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    });
    Ok(())
}

/// The whole bookmark set as a Netscape bookmarks file.
pub fn export_html(app: &AppHandle) -> Result<String, String> {
    let (folders, marks) = app.state::<crate::db::Db>().run(|c| Ok((crate::bookmarks::list_folders(c)?, crate::bookmarks::list(c)?)))?;
    Ok(crate::bmhtml::export(&folders, &marks))
}

/// Export Bookmarks...: the Save sheet, then the file. Ali's own data, so no web safety mark on it.
pub fn export(app: &AppHandle) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let app = app.clone();
        std::thread::spawn(move || match export_html(&app) {
            Ok(html) => crate::mac::pagetools::save_bookmarks(&app, html),
            Err(e) => say(&app, format!("Could not export the bookmarks: {e}")),
        });
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = app;
        Err("Not available on Windows yet.".into())
    }
}

/// Read a bookmarks file Ali picked (a regular file, at most `bmhtml::MAX_BYTES`) and import it as Chrome does:
/// one new folder, the file's folders under it. Returns (added, skipped, cut short).
pub fn import_file(app: &AppHandle, path: &std::path::Path) -> Result<(usize, usize, bool), String> {
    use std::io::Read;
    let mut f = {
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // O_NONBLOCK: a named pipe must not hang the open.
            std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(path)
        }
        #[cfg(not(unix))]
        std::fs::File::open(path)
    }
    .map_err(|_| "The file could not be opened.".to_string())?;
    if !f.metadata().is_ok_and(|m| m.is_file()) {
        return Err("That is not a file.".into());
    }
    let mut bytes = vec![];
    f.by_ref().take(crate::bmhtml::MAX_BYTES + 1).read_to_end(&mut bytes).map_err(|_| "The file could not be read.".to_string())?;
    if bytes.len() as u64 > crate::bmhtml::MAX_BYTES {
        return Err("The file is too big (over 16 MB).".into());
    }
    let crate::bmhtml::Parsed { items, folders, dropped, cut } = crate::bmhtml::parse(&String::from_utf8_lossy(&bytes), crate::db::now_ms());
    let deadline = std::time::Instant::now() + BUDGET;
    let (added, skipped) = app.state::<crate::db::Db>().run(|c| crate::bookmarks::add_batch(c, &items, &folders, IMPORT_FOLDER, deadline))?;
    if added > 0 {
        crate::sync_app::changed(app);
    }
    Ok((added, skipped + dropped, cut))
}

/// Import Bookmarks from HTML...: the Open panel (worker thread), then `import_file`, then a note.
pub fn import(app: &AppHandle) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let app = app.clone();
        std::thread::spawn(move || {
            let Some(path) = crate::mac::pagetools::choose_page(&app) else { return };
            say(&app, match import_file(&app, &path) {
                Ok((a, s, cut)) => format!("Imported {a} bookmark{}. Skipped {s} (already here, not a web page or nested too deep).{}", if a == 1 { "" } else { "s" }, if cut { " The file was cut at the size limit." } else { "" }),
                Err(e) => format!("Import failed: {e}"),
            });
        });
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = app;
        Err("Not available on Windows yet.".into())
    }
}
