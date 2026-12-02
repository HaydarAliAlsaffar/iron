// History > Clear Data for This Site. Removes the WebKit website data records (cookies, storage,
// IndexedDB, caches, service workers: all types WebKit lists) of the tab's registrable domain, and so
// of its subdomains (WebKit groups them in one record), from the running profile's store, then reloads
// the tab. Fail closed: a record goes only when its display name EQUALS the site key; Iron's public
// suffix list is never applied to a record, since WebKit's own list may differ. WebKit work runs on
// the main thread, through completion handlers.
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::MainThreadMarker;
use objc2_foundation::{NSArray, NSDate, NSSet, NSString};
use objc2_web_kit::{WKWebsiteDataRecord, WKWebsiteDataStore};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::sync::Arc;
use std::time::Duration;
use tauri::AppHandle;

/// A host or record name in the one plain form it is compared in: ASCII, lower case, no brackets,
/// no trailing dot. None for anything else (empty, too long, a space, a slash, non-ASCII).
fn plain(name: &str) -> Option<String> {
    let h = name.trim().trim_start_matches('[').trim_end_matches(']').trim_end_matches('.').to_ascii_lowercase();
    (!h.is_empty() && h.len() <= 253 && h.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._:".contains(&b))).then_some(h)
}

/// What a tab's host is cleared by: its registrable domain (psl), or the whole name for an IP address,
/// `localhost` and bare suffixes. None for anything that is not a plain ASCII host name.
pub fn site_key(host: &str) -> Option<String> {
    let h = plain(host)?;
    if h.parse::<std::net::IpAddr>().is_ok() {
        return Some(h);
    }
    Some(psl::domain_str(&h).unwrap_or(&h).to_string())
}

/// Hosts whose subdomains belong to different customers although the list files only deeper names (so the parent
/// itself looks like a normal site). shortcut: one known case (the list files s3.amazonaws.com and the like), extend when another is found.
const SHARED_PARENTS: [&str; 1] = ["amazonaws.com"];

/// May all of site `key`'s data go in one removal? False when WebKit's record for it could cover
/// independent tenants: the key is itself a public or private suffix (`co.uk`, `github.io`), a wildcard
/// rule makes every child a suffix, or it is a known shared parent. WebKit's own list (CFNetwork) can
/// differ from this crate's, and a record is named by WebKit's list, so when unsure nothing goes.
/// IPs and names no list knows (`localhost`) are single owners.
pub fn deletable(key: &str) -> bool {
    if key.parse::<std::net::IpAddr>().is_ok() {
        return true;
    }
    let s = psl::suffix(key.as_bytes());
    if s.is_some_and(|s| s.is_known() && s.as_bytes() == key.as_bytes()) {
        return false;
    }
    // A wildcard rule (`*.key`) makes "x.key" a suffix of its own.
    let probe = format!("x.{key}");
    if psl::suffix(probe.as_bytes()).is_some_and(|s| s.is_known() && s.as_bytes() == probe.as_bytes()) {
        return false;
    }
    !SHARED_PARENTS.contains(&key)
}

/// Does a record named `record` go for site `key`? Only an exact match (after `plain`). (selftest:
/// IRON_CLEARSITE_CONTROL=all matches everything.)
fn matches(record: &str, key: &str) -> bool {
    #[cfg(feature = "selftest")]
    if std::env::var("IRON_CLEARSITE_CONTROL").is_ok_and(|v| v == "all") {
        return true;
    }
    plain(record).is_some_and(|r| r == key)
}

/// Selftest: skip the alerts (it counts as Clear).
#[cfg(feature = "selftest")]
pub static NO_ASK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Remove the records of site `key` from the profile's store. Ok(number removed; 0 means there was
/// nothing). `still` is asked on the main thread right before the removal starts: false (the tab moved
/// on) or a timeout cancels it. Err says which. Off the main thread.
fn clear_key(app: &AppHandle, key: String, still: impl Fn() -> bool + Send + 'static) -> Result<usize, &'static str> {
    if !deletable(&key) {
        return Err("a shared site name, nothing removed");
    }
    let (tx, rx) = channel::<Result<usize, &'static str>>();
    let keep_tx = tx.clone(); // so a block WebKit drops unanswered reads as a timeout, not a closed channel
    let cancelled = Arc::new(AtomicBool::new(false));
    let cancel = cancelled.clone();
    app.run_on_main_thread(move || {
        let Some(mtm) = MainThreadMarker::new() else {
            let _ = tx.send(Err("not on the main thread"));
            return;
        };
        let Some(store) = super::stores::profile_store(mtm) else {
            let _ = tx.send(Err("no store"));
            return;
        };
        // SAFETY: main thread; plain getter.
        let types = unsafe { WKWebsiteDataStore::allWebsiteDataTypes(mtm) };
        let (store2, types2) = (store.clone(), types.clone());
        let fetched = RcBlock::new(move |all: NonNull<NSArray<WKWebsiteDataRecord>>| {
            if cancel.load(Ordering::SeqCst) {
                let _ = tx.send(Err("timed out, nothing removed"));
                return;
            }
            if !still() {
                let _ = tx.send(Err("the tab changed, nothing removed"));
                return;
            }
            // SAFETY: WebKit passes a valid array for the duration of the call.
            let all = unsafe { all.as_ref() };
            // SAFETY: a plain getter on a record WebKit gave us.
            let hit: Vec<Retained<WKWebsiteDataRecord>> = all.iter().filter(|r| matches(&unsafe { r.displayName() }.to_string(), &key)).collect();
            let n = hit.len();
            if n == 0 {
                let _ = tx.send(Ok(0));
                return;
            }
            let (keep, tx) = (store2.clone(), tx.clone());
            let done = RcBlock::new(move || {
                let _ = &keep;
                let _ = tx.send(Ok(n));
            });
            // SAFETY: main thread (WebKit answers there); the arguments are valid for the call and WebKit copies the block.
            unsafe { store2.removeDataOfTypes_forDataRecords_completionHandler(&types2, &NSArray::from_retained_slice(&hit), &done) };
        });
        // SAFETY: main thread; the set is valid for the call and WebKit copies the block.
        unsafe { store.fetchDataRecordsOfTypes_completionHandler(&types, &fetched) };
    })
    .map_err(|_| "no main thread")?;
    let r = rx.recv_timeout(Duration::from_secs(30)).unwrap_or_else(|_| {
        cancelled.store(true, Ordering::SeqCst); // a late fetch answer now removes nothing
        Err("timed out")
    });
    drop(keep_tx);
    r
}

/// Clear Browsing Data: remove the cookie and site data and the cached files (as `cookies` and `cache`
/// say) changed since `since_ms` (0 is all time) from the running profile's store. Off the main thread.
/// The type names come from WebKit's own list, so a name WebKit does not know is never asked for.
pub fn clear_since(app: &AppHandle, since_ms: i64, cookies: bool, cache: bool) -> Result<(), &'static str> {
    let (tx, rx) = channel::<Result<(), &'static str>>();
    let keep_tx = tx.clone(); // a block WebKit drops unanswered reads as a timeout, not a closed channel
    app.run_on_main_thread(move || {
        let Some(mtm) = MainThreadMarker::new() else {
            let _ = tx.send(Err("not on the main thread"));
            return;
        };
        let Some(store) = super::stores::profile_store(mtm) else {
            let _ = tx.send(Err("no store"));
            return;
        };
        // SAFETY: main thread; plain getter.
        let all = unsafe { WKWebsiteDataStore::allWebsiteDataTypes(mtm) }.to_vec();
        let names: Vec<String> = all.iter().map(|t| t.to_string()).collect();
        let want = crate::cleardata::pick_types(&names, cookies, cache);
        let left = crate::cleardata::unknown_types(&names).len();
        if left > 0 {
            crate::crumbs::note("cleardata", &format!("{left} WebKit data types are in neither list and were left alone"));
        }
        let chosen: Vec<Retained<NSString>> = all.into_iter().filter(|t| want.contains(&t.to_string())).collect();
        if chosen.is_empty() {
            let _ = tx.send(Ok(()));
            return;
        }
        let (keep, tx2) = (store.clone(), tx.clone());
        let done = RcBlock::new(move || {
            let _ = &keep;
            let _ = tx2.send(Ok(()));
        });
        let since = NSDate::dateWithTimeIntervalSince1970(since_ms as f64 / 1000.0);
        // SAFETY: main thread; the arguments are valid for the call and WebKit copies the block.
        unsafe { store.removeDataOfTypes_modifiedSince_completionHandler(&NSSet::from_retained_slice(&chosen), &since, &done) };
    })
    .map_err(|_| "no main thread")?;
    let r = rx.recv_timeout(Duration::from_secs(60)).unwrap_or(Err("timed out"));
    drop(keep_tx);
    r
}

/// The tab's (host, pages committed), for a web page; a changed pair means it moved on.
fn tab_stamp(app: &AppHandle, id: u32) -> Option<(String, u32)> {
    let t = crate::tabs::snapshot(app).tabs.into_iter().find(|t| t.id == id)?;
    let u = tauri::Url::parse(&t.url).ok().filter(|u| matches!(u.scheme(), "http" | "https"))?;
    Some((u.host_str()?.to_ascii_lowercase(), t.commits))
}


/// What the panel's confirmation is bound to: the tab, its page count, host and site key.
fn token(id: u32, stamp: &(String, u32), key: &str) -> String {
    format!("{id}:{}:{}:{key}", stamp.1, stamp.0)
}

/// The site key of tab `id`'s page (what the panel counts and deletes by) and its token, both from ONE read of the
/// tab, so they always describe the same page. The token is None for a shared site name (nothing may be deleted).
/// None: not a web page.
pub fn site_and_token(app: &AppHandle, id: u32) -> Option<(String, Option<String>)> {
    let stamp = tab_stamp(app, id)?;
    let key = site_key(&stamp.0)?;
    let t = deletable(&key).then(|| token(id, &stamp, &key));
    Some((key, t))
}

/// The token for tab `id`'s page now (None as in `site_and_token`).
pub fn token_of(app: &AppHandle, id: u32) -> Option<String> {
    site_and_token(app, id)?.1
}

/// The site info panel's Delete site data (the panel asked Ali already): the same removal as the menu item,
/// for tab `id`'s site only, then reload that tab. `asked` is the token the panel showed; if the tab is on
/// another page by now, nothing is removed. Ok(records removed). Off the main thread.
pub fn clear_tab(app: &AppHandle, id: u32, asked: &str) -> Result<usize, String> {
    let stamp = tab_stamp(app, id).ok_or("This page has no site data.")?;
    let key = site_key(&stamp.0).ok_or("This page has no site data.")?;
    if token(id, &stamp, &key) != asked {
        return Err("The page changed. Open the panel again.".into());
    }
    let (app2, stamp2) = (app.clone(), stamp.clone());
    let n = clear_key(app, key.clone(), move || tab_stamp(&app2, id).as_ref() == Some(&stamp2)).map_err(|e| format!("Could not delete site data: {e}"))?;
    crate::sitezoom::forget(app, &key);
    if tab_stamp(app, id).as_ref() == Some(&stamp) {
        let _ = crate::tabs::reload(app, id);
    }
    crate::crumbs::note("sitedata", "site data deleted from the panel");
    Ok(n)
}

/// The menu item: ask, clear, reload. Off the main thread. Every outcome leaves a fixed-text crumb.
pub fn ask_and_clear(app: &AppHandle) {
    use crate::crumbs::note;
    let Some(stamp) = crate::menu::active_site_stamp(app) else {
        note("sitedata", "no web tab to clear");
        return;
    };
    let Some(key) = site_key(&stamp.1) else {
        note("sitedata", "bad host, nothing cleared");
        return;
    };
    #[cfg(feature = "selftest")]
    let ask = !NO_ASK.load(Ordering::SeqCst);
    #[cfg(not(feature = "selftest"))]
    let ask = true;
    if !deletable(&key) {
        note("sitedata", "shared site name, nothing cleared");
        if ask {
            let _ = super::cookies::alert(app, "Clear Data for This Site", "This site's data is shared with other sites and can't be cleared here.", &[]);
        }
        return;
    }
    if ask {
        let text = format!("Clear cookies and site data for {key} and its subdomains? You will be signed out of these sites.");
        match super::cookies::alert(app, "Clear Data for This Site", &text, &["Clear"]) {
            Ok(Some(0)) => {}
            Ok(_) => return,
            Err(()) => {
                note("sitedata", "the question did not show, nothing cleared");
                return;
            }
        }
    }
    // The tab moved on (another tab, site or page, even one that came back) while the question was open.
    if crate::menu::active_site_stamp(app).as_ref() != Some(&stamp) {
        note("sitedata", "the tab changed, nothing cleared");
        return;
    }
    let (app2, stamp2) = (app.clone(), stamp.clone());
    match clear_key(app, key.clone(), move || crate::menu::active_site_stamp(&app2).as_ref() == Some(&stamp2)) {
        Ok(0) => {
            crate::sitezoom::forget(app, &key);
            note("sitedata", "nothing to clear");
            if ask {
                let _ = super::cookies::alert(app, "Nothing to Clear", &format!("Iron has no data stored for {key}."), &[]);
            }
        }
        Ok(_) => {
            crate::sitezoom::forget(app, &key);
            // Removal is done. Reload only the page that was asked about.
            if crate::menu::active_site_stamp(app).as_ref() != Some(&stamp) {
                note("sitedata", "site data cleared, the tab changed, no reload");
                return;
            }
            note("sitedata", "site data cleared");
            if crate::tabs::reload(app, stamp.0).is_err() {
                note("sitedata", "cleared, reload failed");
            }
        }
        Err(e) => note("sitedata", &format!("clear failed: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::{matches, site_key};

    #[test]
    fn the_key_is_the_registrable_domain() {
        assert_eq!(site_key("sub.example.co.uk").as_deref(), Some("example.co.uk"));
        assert_eq!(site_key("www.utsa.edu").as_deref(), Some("utsa.edu"));
        assert_eq!(site_key("A.B.Example.com.").as_deref(), Some("example.com"));
        assert_eq!(site_key("[::1]").as_deref(), Some("::1"));
    }

    #[test]
    fn only_an_equal_record_name_matches() {
        let key = site_key("sub.example.co.uk").unwrap();
        for yes in ["example.co.uk", "EXAMPLE.co.uk", "example.co.uk."] {
            assert!(matches(yes, &key), "{yes}");
        }
        // No psl match on the record side: a sibling-looking name stays, even one that shares the domain.
        for no in ["sub.example.co.uk", "www.example.co.uk", "other.co.uk", "co.uk", "notexample.co.uk", "example.com", "example.co.uk.evil.com", "", "exa mple.co.uk", "ex\u{e9}mple.co.uk"] {
            assert!(!matches(no, &key), "{no}");
        }
    }

    #[test]
    fn ips_and_localhost_are_exact() {
        let ip = site_key("127.0.0.1").unwrap();
        for host in ["127.0.0.1", "localhost", "[::1]"] {
            assert!(matches(host, &site_key(host).unwrap()));
        }
        for no in ["localhost", "0.0.1", "1.1", "127.0.0.2"] {
            assert!(!matches(no, &ip), "{no}");
        }
        assert!(!matches("a.localhost", &site_key("localhost").unwrap()));
    }

    #[test]
    fn shared_names_are_never_deletable() {
        for no in ["co.uk", "com", "github.io", "blogspot.com", "appspot.com", "amazonaws.com", "s3.amazonaws.com"] {
            assert!(!super::deletable(no), "{no}");
        }
        for yes in ["example.com", "example.co.uk", "utsa.edu", "127.0.0.1", "::1", "localhost", "a.localhost", "user.github.io"] {
            assert!(super::deletable(yes), "{yes}");
        }
    }

    #[test]
    fn bad_hosts_have_no_key() {
        for bad in ["", " ", "a b", "a/b", "ex\u{e9}.com", "a\0b", &"a".repeat(300)] {
            assert_eq!(site_key(bad), None, "{bad:?}");
        }
    }
}
