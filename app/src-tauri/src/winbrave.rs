// Windows: Import from Brave (menu "Import from Brave..."). Brave's bookmarks and its last 90 days of
// history come into Iron. Its sign-ins (cookies) do not: Brave on Windows locks them to brave.exe
// (app-bound "v20" values), and Iron does not break that lock (docs/SPIKES.md). Only Ali's menu click
// starts it; no command, agent tool or page reaches it.
// - Bookmarks: Brave's "Bookmarks" file (JSON). Everything goes into one new folder "Imported from
//   Brave", with Brave's folders under it, through `bookmarks::add_batch` (which checks every address
//   and title, and skips one already here). The file is untrusted: size, depth and counts are capped.
// - History: a copy of Brave's "History" database (Brave keeps it open while it runs, so a copy is
//   read, never the file itself), then `history::import_visits` (a visit already here is skipped).
use crate::bookmarks::{clean_title, Import, ImportFolder, MAX_FOLDERS, MAX_FOLDER_DEPTH};
use std::path::{Path, PathBuf};
use tauri::{AppHandle, Manager};

pub const MENU_ID: &str = "import_brave_win";
const ROOT: &str = "Imported from Brave";
const MAX_BOOKMARKS_FILE: u64 = 32 * 1024 * 1024;
const MAX_ITEMS: usize = 50_000;
const MAX_VISITS: i64 = 100_000;
const DAYS: i64 = 90;
/// Microseconds from 1601-01-01 (Chromium's clock) to 1970-01-01.
const EPOCH_1601_US: i64 = 11_644_473_600_000_000;
const BUDGET: std::time::Duration = std::time::Duration::from_secs(60);

fn say(app: &AppHandle, text: String) {
    crate::ipc_guard::emit_key(app, "note", text);
}

/// Brave's profile folder: "Default", else the first "Profile N" that has a Bookmarks or History file.
fn profile() -> Option<PathBuf> {
    let base = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("BraveSoftware").join("Brave-Browser").join("User Data");
    let has = |p: &Path| p.join("Bookmarks").is_file() || p.join("History").is_file();
    let d = base.join("Default");
    if has(&d) {
        return Some(d);
    }
    let mut others: Vec<PathBuf> = std::fs::read_dir(&base).ok()?.flatten().map(|e| e.path()).filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("Profile ")) && has(p)).collect();
    others.sort();
    others.into_iter().next()
}

fn ms_of(chromium_us: i64) -> i64 {
    if chromium_us <= EPOCH_1601_US {
        crate::db::now_ms()
    } else {
        (chromium_us - EPOCH_1601_US) / 1000
    }
}

/// Brave's Bookmarks JSON to Iron's import lists. The bar, "Other bookmarks" and "Mobile bookmarks"
/// each become a folder.
pub fn parse_bookmarks(json: &serde_json::Value) -> (Vec<Import>, Vec<ImportFolder>) {
    fn walk(n: &serde_json::Value, parent: Option<usize>, depth: usize, items: &mut Vec<Import>, folders: &mut Vec<ImportFolder>) {
        let Some(kids) = n.get("children").and_then(|c| c.as_array()) else { return };
        for k in kids {
            if items.len() >= MAX_ITEMS {
                return;
            }
            let name = k.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let at = k.get("date_added").and_then(|v| v.as_str()).and_then(|v| v.parse::<i64>().ok()).map(ms_of).unwrap_or_else(crate::db::now_ms);
            match k.get("type").and_then(|v| v.as_str()) {
                Some("url") => {
                    let url = k.get("url").and_then(|v| v.as_str()).unwrap_or("");
                    let title = clean_title(if name.trim().is_empty() { url } else { name });
                    items.push((url.to_string(), title, at, parent));
                }
                Some("folder") if depth < MAX_FOLDER_DEPTH && (folders.len() as i64) < MAX_FOLDERS => {
                    folders.push(ImportFolder { parent, name: crate::bookmarks::import_name(name), keep: false });
                    let me = folders.len() - 1;
                    walk(k, Some(me), depth + 1, items, folders);
                }
                // Too deep or too many folders: its bookmarks go into the nearest kept folder.
                Some("folder") => walk(k, parent, depth, items, folders),
                _ => {}
            }
        }
    }
    let (mut items, mut folders) = (Vec::new(), Vec::new());
    if let Some(roots) = json.get("roots") {
        for (key, label) in [("bookmark_bar", "Bookmarks bar"), ("other", "Other bookmarks"), ("synced", "Mobile bookmarks")] {
            let Some(r) = roots.get(key) else { continue };
            if r.get("children").and_then(|c| c.as_array()).is_none_or(|c| c.is_empty()) {
                continue;
            }
            folders.push(ImportFolder { parent: None, name: label.to_string(), keep: false });
            let me = folders.len() - 1;
            walk(r, Some(me), 1, &mut items, &mut folders);
        }
    }
    (items, folders)
}

fn bookmarks(app: &AppHandle, dir: &Path) -> Result<(usize, usize), String> {
    use std::io::Read;
    let p = dir.join("Bookmarks");
    if !p.is_file() {
        return Ok((0, 0));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(&p).and_then(|f| f.take(MAX_BOOKMARKS_FILE + 1).read_to_end(&mut bytes)).map_err(|_| "Brave's bookmarks could not be read.".to_string())?;
    if bytes.len() as u64 > MAX_BOOKMARKS_FILE {
        return Err("Brave's bookmarks file is too big.".into());
    }
    let json: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| "Brave's bookmarks file is not readable.".to_string())?;
    let (items, folders) = parse_bookmarks(&json);
    let deadline = std::time::Instant::now() + BUDGET;
    let r = app.state::<crate::db::Db>().run(|c| crate::bookmarks::add_batch(c, &items, &folders, ROOT, deadline))?;
    if r.0 > 0 {
        crate::sync_app::changed(app);
    }
    Ok(r)
}

/// Brave's visits of the last 90 days (newest 100,000 at most), oldest first.
fn read_history(copy: &Path) -> rusqlite::Result<Vec<(String, String, i64)>> {
    let c = rusqlite::Connection::open_with_flags(copy, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let cutoff = (crate::db::now_ms() - DAYS * 86_400_000) * 1000 + EPOCH_1601_US;
    let mut st = c.prepare("SELECT u.url, u.title, v.visit_time FROM visits v JOIN urls u ON u.id = v.url WHERE v.visit_time > ?1 ORDER BY v.visit_time DESC LIMIT ?2")?;
    let mut rows: Vec<(String, String, i64)> = st.query_map(rusqlite::params![cutoff, MAX_VISITS], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1).unwrap_or_default(), ms_of(r.get(2)?))))?.collect::<rusqlite::Result<_>>()?;
    rows.reverse();
    Ok(rows)
}

fn history(app: &AppHandle, dir: &Path) -> Result<(usize, usize), String> {
    let p = dir.join("History");
    if !p.is_file() {
        return Ok((0, 0));
    }
    let tmp = std::env::temp_dir().join(format!("iron-brave-history-{}.db", crate::sync::new_id()));
    struct Gone(PathBuf);
    impl Drop for Gone {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    std::fs::copy(&p, &tmp).map_err(|_| "Brave's history is in use. Close Brave, then choose Import from Brave again.".to_string())?;
    let _gone = Gone(tmp.clone());
    let rows = read_history(&tmp).map_err(|_| "Brave's history could not be read. Close Brave, then try again.".to_string())?;
    let deadline = std::time::Instant::now() + BUDGET;
    app.state::<crate::db::Db>().run(|c| crate::history::import_visits(c, &rows, deadline))
}

/// The menu click: the work runs on its own thread, then one note.
pub fn start(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || {
        let Some(dir) = profile() else {
            return say(&app, "Brave was not found on this PC.".into());
        };
        say(&app, "Importing from Brave\u{2026}".into());
        let b = bookmarks(&app, &dir);
        let h = history(&app, &dir);
        let mut parts = Vec::new();
        match b {
            Ok((a, _)) => parts.push(format!("{a} bookmark{}", if a == 1 { "" } else { "s" })),
            Err(e) => parts.push(e),
        }
        match h {
            Ok((a, _)) => parts.push(format!("{a} history visit{}", if a == 1 { "" } else { "s" })),
            Err(e) => parts.push(e),
        }
        crate::crumbs::note("brave", "import done");
        say(&app, format!("Imported from Brave: {}. Sign-ins stay in Brave: sign in once in Iron.", parts.join(", ")));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brave_bookmarks_keep_their_folders() {
        let j = serde_json::json!({"roots": {
            "bookmark_bar": {"children": [
                {"type": "url", "name": "A", "url": "https://a.example/", "date_added": "13300000000000000"},
                {"type": "folder", "name": "Work", "children": [{"type": "url", "name": "", "url": "https://b.example/"}]}
            ]},
            "other": {"children": []},
            "synced": {"children": [{"type": "url", "name": "C", "url": "https://c.example/"}]}
        }});
        let (items, folders) = parse_bookmarks(&j);
        assert_eq!(items.len(), 3);
        assert_eq!(folders.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["Bookmarks bar", "Work", "Mobile bookmarks"]);
        assert_eq!(items[0].3, Some(0));
        assert_eq!(items[1].3, Some(1));
        assert_eq!(folders[1].parent, Some(0));
        assert_eq!(items[1].1, "https://b.example/");
        assert_eq!(items[2].3, Some(2));
        assert!(items[0].2 > 1_600_000_000_000);
    }
}
