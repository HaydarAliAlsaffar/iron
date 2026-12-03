// Clear Browsing Data (Cmd+Shift+Delete): a time range and three kinds of data. History goes through the
// history worker (history.rs `clear_since`); cookies and cached files go through WebKit's own removal on
// the running profile's store (mac/sitedata.rs `clear_since`). Passwords, bookmarks, the downloads list
// and site permissions live elsewhere and are never touched here.

/// The first moment (ms) a range reaches back to. Anything but the four known names is refused.
pub fn since_ms(range: &str, now_ms: i64) -> Result<i64, &'static str> {
    let back = match range {
        "hour" => 3_600_000,
        "day" => 86_400_000,
        "week" => 604_800_000,
        "all" => return Ok(0),
        _ => return Err("unknown time range"),
    };
    Ok((now_ms - back).max(0))
}

/// The WebKit cache types: "Cached files".
const CACHE: [&str; 4] = ["WKWebsiteDataTypeDiskCache", "WKWebsiteDataTypeMemoryCache", "WKWebsiteDataTypeOfflineWebApplicationCache", "WKWebsiteDataTypeFetchCache"];
/// The WebKit site data types: "Cookies and site data".
const SITE: [&str; 7] = [
    "WKWebsiteDataTypeCookies",
    "WKWebsiteDataTypeLocalStorage",
    "WKWebsiteDataTypeSessionStorage",
    "WKWebsiteDataTypeIndexedDBDatabases",
    "WKWebsiteDataTypeWebSQLDatabases",
    "WKWebsiteDataTypeServiceWorkerRegistrations",
    "WKWebsiteDataTypeFileSystem",
];

/// Which of WebKit's data type names to remove: the cache list for `cache`, the site data list for
/// `cookies`. A type in neither list is never removed (fail safe).
pub fn pick_types(all: &[String], cookies: bool, cache: bool) -> Vec<String> {
    all.iter().filter(|t| (cache && CACHE.contains(&t.as_str())) || (cookies && SITE.contains(&t.as_str()))).cloned().collect()
}

/// The names WebKit reports that are in neither list (left alone; the caller logs the count).
pub fn unknown_types(all: &[String]) -> Vec<String> {
    all.iter().filter(|t| !CACHE.contains(&t.as_str()) && !SITE.contains(&t.as_str())).cloned().collect()
}

/// Clear what was asked, on the running profile's store. Off the main thread. Nothing ticked is an error.
#[cfg(target_os = "macos")]
pub fn run(app: &tauri::AppHandle, range: &str, history: bool, cookies: bool, cache: bool) -> Result<(), String> {
    use crate::crumbs::note;
    if !(history || cookies || cache) {
        return Err("Pick something to clear.".into());
    }
    let since = since_ms(range, crate::db::now_ms())?;
    // Every ticked part runs, even if an earlier one failed; the errors come back together.
    let mut steps: Vec<Step<'_>> = vec![];
    if history {
        steps.push(Box::new(|| crate::history::clear_since(app, since)));
    }
    if cookies || cache {
        steps.push(Box::new(|| crate::mac::sitedata::clear_since(app, since, cookies, cache).map_err(|e| format!("Could not clear site data: {e}"))));
    }
    let r = run_all(steps);
    if r.is_ok() {
        note("cleardata", "cleared");
    }
    r
}

type Step<'a> = Box<dyn FnOnce() -> Result<(), String> + 'a>;

/// Run every step in order, whatever the earlier ones did. All the errors, joined, or Ok.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn run_all(steps: Vec<Step<'_>>) -> Result<(), String> {
    let errors: Vec<String> = steps.into_iter().filter_map(|s| s().err()).collect();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join(" "))
    }
}

#[cfg(not(target_os = "macos"))]
pub fn run(_: &tauri::AppHandle, _: &str, _: bool, _: bool, _: bool) -> Result<(), String> {
    Err("Not available on Windows yet.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_part_runs_after_an_error() {
        use std::cell::Cell;
        let ran = Cell::new(0);
        let steps: Vec<Step<'_>> = vec![
            Box::new(|| {
                ran.set(ran.get() + 1);
                Err("History failed.".into())
            }),
            Box::new(|| {
                ran.set(ran.get() + 1);
                Ok(())
            }),
            Box::new(|| {
                ran.set(ran.get() + 1);
                Err("Site data failed.".into())
            }),
        ];
        assert_eq!(run_all(steps), Err("History failed. Site data failed.".to_string()));
        assert_eq!(ran.get(), 3);
        assert_eq!(run_all(vec![]), Ok(()));
    }

    #[test]
    fn ranges() {
        let now = 1_000_000_000_000;
        assert_eq!(since_ms("hour", now), Ok(now - 3_600_000));
        assert_eq!(since_ms("day", now), Ok(now - 86_400_000));
        assert_eq!(since_ms("week", now), Ok(now - 604_800_000));
        assert_eq!(since_ms("all", now), Ok(0));
        assert_eq!(since_ms("hour", 100), Ok(0), "never negative");
        for bad in ["", "Hour", "hour ", "year", "0", "all;"] {
            assert!(since_ms(bad, now).is_err(), "{bad}");
        }
    }

    #[test]
    fn types() {
        let all: Vec<String> = ["Cookies", "DiskCache", "MemoryCache", "OfflineWebApplicationCache", "FetchCache", "LocalStorage", "IndexedDBDatabases", "ServiceWorkerRegistrations", "SearchFieldRecentSearches", "MediaKeys"]
            .map(|n| format!("WKWebsiteDataType{n}"))
            .to_vec();
        let cache = pick_types(&all, false, true);
        assert_eq!(cache.len(), 4);
        assert!(cache.iter().all(|t| t.ends_with("Cache")), "FetchCache is a cache");
        let site = pick_types(&all, true, false);
        assert_eq!(site.len(), 4);
        assert!(site.iter().all(|t| !t.ends_with("Cache")));
        assert_eq!(pick_types(&all, true, true).len(), 8, "unlisted types are never picked");
        assert!(pick_types(&all, false, false).is_empty());
        assert_eq!(unknown_types(&all), ["WKWebsiteDataTypeSearchFieldRecentSearches", "WKWebsiteDataTypeMediaKeys"]);
    }
}
