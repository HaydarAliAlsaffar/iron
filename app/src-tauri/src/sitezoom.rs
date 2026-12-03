// Page zoom remembered per site, across quits. Table `site_zoom` in browser.db (one row per
// registrable site, the same key Clear Data for This Site uses). The whole table is read once
// into memory; a page commit is one map lookup. Writes happen only when Ali changes the zoom.
use std::collections::HashMap;
use std::sync::Mutex;

use rusqlite::{params, Connection};
use tauri::{AppHandle, Manager, Url};

/// Brave's lowest and highest zoom step (tabs.rs ZOOMS).
const MIN: f64 = 0.25;
const MAX: f64 = 3.0;

static MAP: Mutex<Option<HashMap<String, f64>>> = Mutex::new(None);

/// A stored value is untrusted input: not a number means 100%, anything else is held to the steps' range.
fn clamp(z: f64) -> f64 {
    if z.is_finite() { z.clamp(MIN, MAX) } else { 1.0 }
}

/// The site key of a web address, None for anything but http and https (Home, files).
fn key_of(url: &str) -> Option<String> {
    let u = Url::parse(url).ok().filter(|u| matches!(u.scheme(), "http" | "https"))?;
    let host = u.host_str()?;
    #[cfg(target_os = "macos")]
    return crate::mac::sitedata::site_key(host);
    #[cfg(not(target_os = "macos"))]
    return Some(host.to_ascii_lowercase());
}

fn load_all(c: &Connection) -> rusqlite::Result<HashMap<String, f64>> {
    let mut q = c.prepare("SELECT site, zoom FROM site_zoom")?;
    let rows = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?)))?;
    Ok(rows.filter_map(Result::ok).map(|(k, z)| (k, clamp(z))).collect())
}

/// Save a level; 1.0 deletes the row.
fn put(c: &Connection, site: &str, z: f64) -> rusqlite::Result<()> {
    if (z - 1.0).abs() < 0.001 {
        c.execute("DELETE FROM site_zoom WHERE site = ?1", [site])?;
    } else {
        c.execute("INSERT OR REPLACE INTO site_zoom (site, zoom) VALUES (?1, ?2)", params![site, clamp(z)])?;
    }
    Ok(())
}

fn with_map<T>(app: &AppHandle, f: impl FnOnce(&mut HashMap<String, f64>) -> T) -> T {
    let mut g = MAP.lock().unwrap_or_else(|e| e.into_inner());
    let map = g.get_or_insert_with(|| app.state::<crate::db::Db>().run(load_all).unwrap_or_default());
    f(map)
}

/// The level to show for a page: the site's saved one, or 1.0.
pub fn level_for(app: &AppHandle, url: &str) -> f64 {
    key_of(url).map_or(1.0, |k| with_map(app, |m| m.get(&k).copied().unwrap_or(1.0)))
}

/// One writer thread takes every save in the order it was asked, so an older level can never land after a newer
/// one for the same site (a pinch can save several steps in a row). It sleeps on the channel when nothing is
/// asked, and starts at the first save.
fn writer(app: &AppHandle) -> &'static std::sync::mpsc::Sender<(String, f64)> {
    static TX: std::sync::OnceLock<std::sync::mpsc::Sender<(String, f64)>> = std::sync::OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<(String, f64)>();
        let app = app.clone();
        std::thread::spawn(move || {
            for (site, z) in rx {
                let _ = app.state::<crate::db::Db>().run(|c| put(c, &site, z));
            }
        });
        tx
    })
}

/// Remember `z` for the site of `url`. The file write goes to the writer thread (the caller may be the main thread).
pub fn save(app: &AppHandle, url: &str, z: f64) {
    let Some(k) = key_of(url) else { return };
    with_map(app, |m| if (z - 1.0).abs() < 0.001 { m.remove(&k); } else { m.insert(k.clone(), clamp(z)); });
    let _ = writer(app).send((k, z));
}

/// Clear Data for This Site: forget that site's zoom too (`key` is already a site key).
pub fn forget(app: &AppHandle, key: &str) {
    with_map(app, |m| { m.remove(key); });
    let _ = writer(app).send((key.to_string(), 1.0));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_load_clamp_reset() {
        let dir = std::env::temp_dir().join(format!("iron-zoom-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let c = crate::db::open(dir.join("z.db")).unwrap();
        put(&c, "youtube.com", 1.5).unwrap();
        assert_eq!(load_all(&c).unwrap()["youtube.com"], 1.5);
        // a hand-edited file: out of range is clamped on read
        c.execute("INSERT OR REPLACE INTO site_zoom VALUES ('big.com', 99.0), ('small.com', -4.0)", []).unwrap();
        let m = load_all(&c).unwrap();
        assert_eq!((m["big.com"], m["small.com"]), (3.0, 0.25));
        // Actual Size deletes the row
        put(&c, "youtube.com", 1.0).unwrap();
        assert!(!load_all(&c).unwrap().contains_key("youtube.com"));
        assert_eq!(clamp(f64::NAN), 1.0);
        assert_eq!(key_of("file:///a.html"), None);
        assert_eq!(key_of("https://www.youtube.com/x").as_deref(), Some("youtube.com"));
        drop(c);
        let _ = std::fs::remove_dir_all(dir);
    }
}
