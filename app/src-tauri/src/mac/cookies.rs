// WebKit's cookie store and a small native alert, for Import from Brave (brave.rs), and the copy of a
// borrowed sign-in into a hidden page's own store (Phase 4 step 3, `copy_host`).
// Iron's visible tabs use the running profile's store (mac/stores.rs `profile_store`, set in
// mac/blocker.rs `new_config`), and so does every call here, so a cookie set here reaches every visible
// tab of this profile and no other profile's.
// Everything runs on the main thread through run_on_main_thread; callers wait on a channel.
// Cookie values are never logged or sent anywhere. The borrow copy hands WebKit's own cookie objects
// from one store to the other; Sign In with Passkey (`set_checked`) compares values in memory to
// confirm each set landed.
use crate::brave::Cookie;
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::MainThreadMarker;
use objc2_app_kit::NSAlert;
use objc2_foundation::{NSDate, NSDictionary, NSHTTPCookie, NSString};
use objc2_web_kit::{WKHTTPCookieStore, WKWebsiteDataStore};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::mpsc::channel;
use std::time::Duration;
use tauri::AppHandle;

/// Cookies handed to WebKit per main-thread turn, so the UI keeps drawing between batches.
const BATCH: usize = 200;

/// The running profile's cookie store, None if it cannot be had (callers fail closed).
fn store(mtm: MainThreadMarker) -> Option<Retained<WKHTTPCookieStore>> {
    // SAFETY: main thread (mtm); a plain getter.
    super::stores::profile_store(mtm).map(|s| unsafe { s.httpCookieStore() })
}

/// What a batch reports when there is no store at all.
const NO_STORE: usize = usize::MAX;

/// An NSHTTPCookie, or None if Foundation refuses the properties.
fn ns_cookie(c: &Cookie) -> Option<Retained<NSHTTPCookie>> {
    use objc2_foundation::{
        NSHTTPCookieDiscard, NSHTTPCookieDomain, NSHTTPCookieExpires, NSHTTPCookieName, NSHTTPCookiePath, NSHTTPCookieSameSiteLax, NSHTTPCookieSameSitePolicy, NSHTTPCookieSameSiteStrict,
        NSHTTPCookieSecure, NSHTTPCookieValue,
    };
    let s = |v: &str| NSString::from_str(v);
    let (name, value, domain, path) = (s(&c.name), s(&c.value), s(&c.domain), s(&c.path));
    let yes = s("TRUE");
    // SAFETY: Foundation's own key constants.
    let mut keys: Vec<&NSString> = unsafe { vec![NSHTTPCookieName, NSHTTPCookieValue, NSHTTPCookieDomain, NSHTTPCookiePath] };
    let mut vals: Vec<&AnyObject> = vec![&name, &value, &domain, &path];
    let date = c.expires.map(NSDate::dateWithTimeIntervalSince1970);
    match &date {
        Some(d) => {
            keys.push(unsafe { NSHTTPCookieExpires });
            vals.push(d);
        }
        None => {
            keys.push(unsafe { NSHTTPCookieDiscard });
            vals.push(&yes);
        }
    }
    if c.secure {
        keys.push(unsafe { NSHTTPCookieSecure });
        vals.push(&yes);
    }
    // No public constant; "HttpOnly" is the key CFNetwork reads (the selftest checks isHTTPOnly).
    let http_only = s("HttpOnly");
    if c.http_only {
        keys.push(&http_only);
        vals.push(&yes);
    }
    match c.same_site {
        1 => {
            keys.push(unsafe { NSHTTPCookieSameSitePolicy });
            vals.push(unsafe { NSHTTPCookieSameSiteLax });
        }
        2 => {
            keys.push(unsafe { NSHTTPCookieSameSitePolicy });
            vals.push(unsafe { NSHTTPCookieSameSiteStrict });
        }
        _ => {} // none or unspecified: no SameSite attribute
    }
    let props = NSDictionary::<NSString, AnyObject>::from_slices(&keys, &vals);
    // SAFETY: the keys are NSHTTPCookie property keys and the values NSString or NSDate, as documented.
    unsafe { NSHTTPCookie::cookieWithProperties(&props) }
}

/// Set every cookie in the running profile's cookie store. (set, refused by Foundation). Call off the main thread.
pub fn set_all(app: &AppHandle, cookies: Vec<Cookie>) -> Result<(usize, usize), String> {
    let (mut set, mut failed) = (0, 0);
    let mut it = cookies.into_iter().peekable();
    while it.peek().is_some() {
        let batch: Vec<Cookie> = it.by_ref().take(BATCH).collect();
        let n = batch.len();
        let (tx, rx) = channel::<usize>();
        app.run_on_main_thread(move || {
            let Some(mtm) = MainThreadMarker::new() else {
                let _ = tx.send(batch.len());
                return;
            };
            let made: Vec<_> = batch.iter().filter_map(ns_cookie).collect();
            let bad = batch.len() - made.len();
            if made.is_empty() {
                let _ = tx.send(bad);
                return;
            }
            let Some(store) = store(mtm) else {
                let _ = tx.send(NO_STORE);
                return;
            };
            let left = Rc::new(Cell::new(made.len()));
            for k in &made {
                let (left, tx) = (left.clone(), tx.clone());
                let done = RcBlock::new(move || {
                    left.set(left.get() - 1);
                    if left.get() == 0 {
                        let _ = tx.send(bad);
                    }
                });
                // SAFETY: main thread; WebKit copies the cookie and calls `done` on the main thread.
                unsafe { store.setCookie_completionHandler(k, Some(&done)) };
            }
        })
        .map_err(|e| e.to_string())?;
        let bad = rx.recv_timeout(Duration::from_secs(60)).map_err(|_| "Iron's cookie store did not answer".to_string())?;
        if bad == NO_STORE {
            return Err("Iron's cookie store could not be opened".into());
        }
        set += n - bad;
        failed += bad;
    }
    Ok((set, failed))
}

// The store a checked set (Sign In with Passkey) writes to in a selftest build: a fresh
// non-persistent store the test makes, never Ali's (a selftest's default store is his real one).
#[cfg(feature = "selftest")]
thread_local! {
    static TEST_STORE: std::cell::RefCell<Option<Retained<WKWebsiteDataStore>>> = const { std::cell::RefCell::new(None) };
}
/// Selftest only: compare names, domains and paths only (the old read back), the value-check control.
#[cfg(feature = "selftest")]
pub static KEYS_ONLY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The store `set_checked` writes to: the running profile's. A selftest build writes only to its
/// test store, and to nothing (fail closed) before the test made one.
fn checked_store(mtm: MainThreadMarker) -> Option<Retained<WKHTTPCookieStore>> {
    #[cfg(feature = "selftest")]
    {
        let _ = mtm;
        // SAFETY: main thread (mtm); a plain getter.
        TEST_STORE.with(|s| s.borrow().clone()).map(|s| unsafe { s.httpCookieStore() })
    }
    #[cfg(not(feature = "selftest"))]
    store(mtm)
}

/// (domain, path, name, value) of each cookie, sorted. Compared in memory only, never logged.
fn full_keys(all: &[Retained<NSHTTPCookie>]) -> Vec<(String, String, String, String)> {
    #[cfg(feature = "selftest")]
    let keys_only = KEYS_ONLY.load(std::sync::atomic::Ordering::SeqCst);
    #[cfg(not(feature = "selftest"))]
    let keys_only = false;
    let mut k: Vec<_> = all.iter().map(|c| (c.domain().to_string(), c.path().to_string(), c.name().to_string(), if keys_only { String::new() } else { c.value().to_string() })).collect();
    k.sort();
    k
}

/// Set `cookies` into the running profile's store (Sign In with Passkey), then read the store back:
/// every one must be there with its domain, path, name and value. The store holds other cookies, so
/// this is a subset check, and the value is in it so an old cookie with the same name cannot pass for
/// a set that did not land (setCookie reports no error). Ok(how many) only if Foundation made every
/// cookie and every one was found. Off the main thread; at most 20 s.
pub fn set_checked(app: &AppHandle, cookies: Vec<Cookie>) -> Result<usize, ()> {
    let n = cookies.len();
    let (tx, rx) = channel::<bool>();
    app.run_on_main_thread(move || {
        let mut cookies = cookies;
        let made: Vec<_> = cookies.iter().filter_map(ns_cookie).collect();
        for c in &mut cookies {
            crate::passwords::wipe_string(&mut c.value);
        }
        let Some(cs) = MainThreadMarker::new().and_then(checked_store) else {
            let _ = tx.send(false);
            return;
        };
        if made.is_empty() || made.len() != cookies.len() {
            let _ = tx.send(false);
            return;
        }
        let want = full_keys(&made);
        #[allow(unused_mut)]
        let mut to_set = made;
        #[cfg(feature = "selftest")]
        if FAIL_SET.load(std::sync::atomic::Ordering::SeqCst) {
            to_set.pop();
        }
        let check = {
            let cs = cs.clone();
            move || {
                let (want, tx) = (want.clone(), tx.clone());
                let back = RcBlock::new(move |all: std::ptr::NonNull<objc2_foundation::NSArray<NSHTTPCookie>>| {
                    // SAFETY: WebKit passes a valid array for the duration of the call.
                    let got = full_keys(&unsafe { all.as_ref() }.to_vec());
                    let _ = tx.send(want.iter().all(|w| got.binary_search(w).is_ok()));
                });
                // SAFETY: main thread.
                unsafe { cs.getAllCookies(&back) };
            }
        };
        if to_set.is_empty() {
            check();
            return;
        }
        let left = Rc::new(Cell::new(to_set.len()));
        let check = Rc::new(check);
        for k in &to_set {
            let (left, check) = (left.clone(), check.clone());
            let one = RcBlock::new(move || {
                left.set(left.get() - 1);
                if left.get() == 0 {
                    check();
                }
            });
            // SAFETY: main thread; WebKit copies the cookie and calls `one` on the main thread.
            unsafe { cs.setCookie_completionHandler(k, Some(&one)) };
        }
    })
    .map_err(|_| ())?;
    match rx.recv_timeout(crate::borrow::COPY_TIMEOUT) {
        Ok(true) => Ok(n),
        _ => Err(()),
    }
}

/// Delete the cookies in `set_checked`'s store whose domain `pick` says yes to (Sign In with
/// Passkey's "remove old cookies" box). Cookies only: no storage, no other records. Ok(how many)
/// once WebKit says each delete is done. Off the main thread; at most 20 s.
pub fn remove_where(app: &AppHandle, pick: impl Fn(&str) -> bool + Send + 'static) -> Result<usize, ()> {
    let (tx, rx) = channel::<usize>();
    app.run_on_main_thread(move || {
        let Some(cs) = MainThreadMarker::new().and_then(checked_store) else { return };
        let cs2 = cs.clone();
        let done = RcBlock::new(move |all: std::ptr::NonNull<objc2_foundation::NSArray<NSHTTPCookie>>| {
            // SAFETY: WebKit passes a valid array for the duration of the call.
            let hits: Vec<_> = unsafe { all.as_ref() }.iter().filter(|c| pick(&c.domain().to_string())).collect();
            let n = hits.len();
            if n == 0 {
                let _ = tx.send(0);
                return;
            }
            let left = Rc::new(Cell::new(n));
            for c in &hits {
                let (left, tx) = (left.clone(), tx.clone());
                let gone = RcBlock::new(move || {
                    left.set(left.get() - 1);
                    if left.get() == 0 {
                        let _ = tx.send(n);
                    }
                });
                // SAFETY: main thread; WebKit calls `gone` on the main thread.
                unsafe { cs2.deleteCookie_completionHandler(c, Some(&gone)) };
            }
        });
        // SAFETY: main thread.
        unsafe { cs.getAllCookies(&done) };
    })
    .map_err(|_| ())?;
    rx.recv_timeout(crate::borrow::COPY_TIMEOUT).map_err(|_| ())
}

/// Is a cookie with this `domain` one of site `key`'s (sitedata.rs `site_key`, the registrable domain)?
fn in_site(domain: &str, key: &str) -> bool {
    super::sitedata::site_key(domain.trim_start_matches('.')).is_some_and(|k| k == key)
}

/// How many cookies in the running profile's store belong to site `key` (site info panel). Values are never read.
/// Off the main thread; at most 10 s.
pub fn count_site(app: &AppHandle, key: String) -> Result<usize, ()> {
    let (tx, rx) = channel::<usize>();
    app.run_on_main_thread(move || {
        let Some(cs) = MainThreadMarker::new().and_then(store) else { return };
        let done = RcBlock::new(move |all: std::ptr::NonNull<objc2_foundation::NSArray<NSHTTPCookie>>| {
            // SAFETY: WebKit passes a valid array for the duration of the call.
            let n = unsafe { all.as_ref() }.iter().filter(|c| in_site(&c.domain().to_string(), &key)).count();
            let _ = tx.send(n);
        });
        // SAFETY: main thread.
        unsafe { cs.getAllCookies(&done) };
    })
    .map_err(|_| ())?;
    rx.recv_timeout(Duration::from_secs(10)).map_err(|_| ())
}

/// Selftest: make a fresh non-persistent store for `set_checked` (`on`), or drop it.
#[cfg(feature = "selftest")]
pub fn test_store(app: &AppHandle, on: bool) {
    let (tx, rx) = channel::<()>();
    let _ = app.run_on_main_thread(move || {
        // SAFETY: main thread (mtm); WebKit makes a new store that lives in memory only.
        let s = MainThreadMarker::new().filter(|_| on).map(|mtm| unsafe { WKWebsiteDataStore::nonPersistentDataStore(mtm) });
        TEST_STORE.with(|t| *t.borrow_mut() = s);
        let _ = tx.send(());
    });
    let _ = rx.recv_timeout(Duration::from_secs(10));
}

/// Selftest: (domain, name, path, value) of every cookie in the test store, sorted.
#[cfg(feature = "selftest")]
pub fn test_store_list(app: &AppHandle) -> Vec<(String, String, String, String)> {
    let (tx, rx) = channel();
    let _ = app.run_on_main_thread(move || {
        let Some(s) = TEST_STORE.with(|t| t.borrow().clone()) else { return };
        let done = RcBlock::new(move |all: std::ptr::NonNull<objc2_foundation::NSArray<NSHTTPCookie>>| {
            // SAFETY: WebKit passes a valid array for the duration of the call.
            let mut v: Vec<_> = unsafe { all.as_ref() }.iter().map(|c| (c.domain().to_string(), c.name().to_string(), c.path().to_string(), c.value().to_string())).collect();
            v.sort();
            let _ = tx.send(v);
        });
        // SAFETY: main thread.
        unsafe { s.httpCookieStore().getAllCookies(&done) };
    });
    rx.recv_timeout(Duration::from_secs(10)).unwrap_or_default()
}

/// Why a borrow's copy did not happen. Every one of them grants nothing.
#[derive(Debug, PartialEq)]
pub enum Copy {
    /// No cookie of Ali's would go to that host.
    Nothing,
    /// More than borrow::MAX_COOKIES would.
    TooMany,
    /// WebKit failed or did not answer in time (a set that did not land, the list, the read back).
    Failed,
    /// The store was torn down meanwhile (Stop, revoke, the owner's end).
    Gone,
}

/// How often a copy that waits looks at its store and the clock.
const COPY_POLL: Duration = Duration::from_millis(50);

/// Selftest only: leave the last cookie out of the set (the read back must catch it).
#[cfg(feature = "selftest")]
pub static FAIL_SET: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Selftest only: hold the copy after every cookie is in the new store and read back, before it
/// counts as done (it still hears a teardown), and how many times it was held.
#[cfg(feature = "selftest")]
pub static PAUSE_COPY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
#[cfg(feature = "selftest")]
pub static COPY_HELD: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// The selftest build only ever copies its own cookies, never one of Ali's.
#[cfg(feature = "selftest")]
pub const TEST_PREFIX: &str = "iron_selftest_";

/// Copy Ali's sign-in for `host` from the running profile's store into borrowed store `gen` of `owner`, all or
/// nothing (borrow.rs has the rules): its one-host list and empty store first, then the cookies
/// WebKit would send to `host`, the very cookie objects, set unchanged; then the new store is read
/// back and must hold exactly those. At most 20 s for everything. The store number is checked at
/// every step and every 50 ms while waiting, so a teardown ends the copy at once. Any Err leaves the
/// caller to drop the store (hidden::drop_borrow). Call off the main thread. Ok: how many cookies.
pub fn copy_host(app: &AppHandle, owner: u64, gen: u64, host: &str) -> Result<usize, Copy> {
    let deadline = std::time::Instant::now() + crate::borrow::COPY_TIMEOUT;
    let dir = crate::shield::rule_dir(app).ok_or(Copy::Failed)?;
    let json = crate::borrow::one_host_rules(host);
    let (tx, rx) = channel();
    app.run_on_main_thread(move || super::stores::begin_borrow(owner, gen, &dir, &json, tx)).map_err(|_| Copy::Failed)?;
    if !wait_copy(&rx, gen, deadline)? {
        return Err(Copy::Failed);
    }
    let (tx, rx) = channel();
    let h = host.to_string();
    app.run_on_main_thread(move || copy_on_main(gen, h, tx)).map_err(|_| Copy::Failed)?;
    let n = wait_copy(&rx, gen, deadline)??;
    #[cfg(feature = "selftest")]
    {
        use std::sync::atomic::Ordering;
        if PAUSE_COPY.load(Ordering::SeqCst) {
            COPY_HELD.fetch_add(1, Ordering::SeqCst);
        }
        while PAUSE_COPY.load(Ordering::SeqCst) && crate::hidden::is_live(gen) {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    if !crate::hidden::is_live(gen) {
        return Err(Copy::Gone);
    }
    Ok(n)
}

/// Wait for one main-thread step of the copy, looking at the store and the clock every 50 ms.
fn wait_copy<T>(rx: &std::sync::mpsc::Receiver<T>, gen: u64, deadline: std::time::Instant) -> Result<T, Copy> {
    use std::sync::mpsc::RecvTimeoutError;
    loop {
        if !crate::hidden::is_live(gen) {
            return Err(Copy::Gone);
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            return Err(Copy::Failed);
        }
        match rx.recv_timeout(COPY_POLL.min(deadline - now)) {
            Ok(v) => return Ok(v),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Err(Copy::Failed),
        }
    }
}

/// A partitioned (CHIPS) cookie, or one whose properties Iron cannot read: skipped either way. There
/// is no public NSHTTPCookie flag for it, so any property key that names a partition and has a value
/// counts (fail closed).
fn partitioned(c: &NSHTTPCookie) -> bool {
    let Some(p) = c.properties() else { return true };
    p.allKeys().iter().any(|k| {
        let named = k.to_string().to_ascii_lowercase().contains("partition");
        named && p.objectForKey(&k).is_some_and(|v| v.downcast_ref::<NSString>().is_none_or(|s| s.length() > 0))
    })
}

/// (domain, path, name) of each cookie, sorted: what the read back compares. No value.
fn keys(all: &[Retained<NSHTTPCookie>]) -> Vec<(String, String, String)> {
    let mut k: Vec<_> = all.iter().map(|c| (c.domain().to_string(), c.path().to_string(), c.name().to_string())).collect();
    k.sort();
    k
}

/// Step 2 of `copy_host`, on the main thread: read the running profile's cookies, pick the host's, set them into the
/// borrowed store, read it back. `done` gets the count or why not.
fn copy_on_main(gen: u64, host: String, done: std::sync::mpsc::Sender<Result<usize, Copy>>) {
    let Some(mtm) = MainThreadMarker::new() else {
        let _ = done.send(Err(Copy::Failed));
        return;
    };
    let Some(target) = super::stores::borrowed(gen) else {
        let _ = done.send(Err(Copy::Gone));
        return;
    };
    let Some(from) = store(mtm) else {
        let _ = done.send(Err(Copy::Failed));
        return;
    };
    let block = RcBlock::new(move |all: std::ptr::NonNull<objc2_foundation::NSArray<NSHTTPCookie>>| {
        // SAFETY: WebKit passes a valid array for the duration of the call.
        let all = unsafe { all.as_ref() }.to_vec();
        #[cfg(feature = "selftest")]
        let all: Vec<_> = all.into_iter().filter(|c| c.name().to_string().starts_with(TEST_PREFIX)).collect();
        let meta = |c: &Retained<NSHTTPCookie>| crate::borrow::Meta { domain: c.domain().to_string(), partitioned: partitioned(c) };
        match crate::borrow::pick(&host, all, crate::borrow::MAX_COOKIES, meta) {
            Ok(picked) => set_into(&target, gen, picked, done.clone()),
            Err(crate::borrow::Pick::Nothing) => {
                let _ = done.send(Err(Copy::Nothing));
            }
            Err(crate::borrow::Pick::TooMany) => {
                let _ = done.send(Err(Copy::TooMany));
            }
        }
    });
    // SAFETY: main thread; WebKit calls the block on the main thread.
    unsafe { from.getAllCookies(&block) };
}

/// Set `picked` into `target` (unchanged objects), then read it back: it must hold exactly them.
fn set_into(target: &Retained<WKWebsiteDataStore>, gen: u64, picked: Vec<Retained<NSHTTPCookie>>, done: std::sync::mpsc::Sender<Result<usize, Copy>>) {
    if !crate::hidden::is_live(gen) {
        let _ = done.send(Err(Copy::Gone));
        return;
    }
    let want = keys(&picked);
    #[allow(unused_mut)]
    let mut to_set = picked;
    #[cfg(feature = "selftest")]
    if FAIL_SET.load(std::sync::atomic::Ordering::SeqCst) {
        to_set.pop();
    }
    // SAFETY: main thread.
    let cs = unsafe { target.httpCookieStore() };
    let check = {
        let cs = cs.clone();
        move || {
            if !crate::hidden::is_live(gen) {
                let _ = done.send(Err(Copy::Gone));
                return;
            }
            let (want, done) = (want.clone(), done.clone());
            let back = RcBlock::new(move |all: std::ptr::NonNull<objc2_foundation::NSArray<NSHTTPCookie>>| {
                // SAFETY: as above.
                let got = keys(&unsafe { all.as_ref() }.to_vec());
                let _ = done.send(if got == want { Ok(want.len()) } else { Err(Copy::Failed) });
            });
            // SAFETY: main thread.
            unsafe { cs.getAllCookies(&back) };
        }
    };
    if to_set.is_empty() {
        check();
        return;
    }
    let left = Rc::new(Cell::new(to_set.len()));
    let check = Rc::new(check);
    for k in &to_set {
        let (left, check) = (left.clone(), check.clone());
        let one = RcBlock::new(move || {
            left.set(left.get() - 1);
            if left.get() == 0 {
                check();
            }
        });
        // SAFETY: main thread; WebKit copies the cookie and calls `one` on the main thread.
        unsafe { cs.setCookie_completionHandler(k, Some(&one)) };
    }
}

/// Show a native alert and wait. `buttons` empty: one OK button, returns None. Otherwise the
/// buttons plus Cancel; returns the index of the button clicked (Cancel is `buttons.len()`).
/// Call off the main thread. Every step goes to the breadcrumb log (the title only, never the text).
/// Err(()) means the alert never showed (it could not be scheduled or closed without an answer),
/// which callers must not read as Cancel.
pub fn alert(app: &AppHandle, title: &str, text: &str, buttons: &[&str]) -> Result<Option<usize>, ()> {
    use crate::crumbs::note;
    #[cfg(feature = "selftest")]
    if let Some(h) = crate::brave::test_hooks() {
        h.shown.lock().unwrap_or_else(|e| e.into_inner()).push(format!("{title} | {text}"));
        if buttons.is_empty() {
            return Ok(None); // an OK-only message takes no scripted answer
        }
        let a = h.answers.lock().unwrap_or_else(|e| e.into_inner()).pop_front().flatten();
        note("alert", &format!("selftest answered {a:?}"));
        return Ok(a);
    }
    let (title, text) = (title.to_string(), text.to_string());
    let buttons: Vec<String> = buttons.iter().map(|b| b.to_string()).collect();
    let (tx, rx) = channel::<Option<usize>>();
    note("alert", &format!("scheduled: {title}"));
    let r = app.run_on_main_thread(move || {
        let Some(mtm) = MainThreadMarker::new() else {
            note("alert", "not on the main thread, not shown");
            return;
        };
        let a = NSAlert::new(mtm);
        a.setMessageText(&NSString::from_str(&title));
        a.setInformativeText(&NSString::from_str(&text));
        for b in &buttons {
            a.addButtonWithTitle(&NSString::from_str(b));
        }
        if !buttons.is_empty() {
            a.addButtonWithTitle(&NSString::from_str("Cancel"));
        }
        // Bring Iron forward, so the alert is not hidden behind another app.
        objc2_app_kit::NSApplication::sharedApplication(mtm).activate();
        note("alert", "shown");
        let r = a.runModal() - objc2_app_kit::NSAlertFirstButtonReturn;
        note("alert", &format!("answered: button {r}"));
        let _ = tx.send((!buttons.is_empty()).then(|| usize::try_from(r).unwrap_or(usize::MAX)));
    });
    if let Err(e) = r {
        note("alert", &format!("could not be scheduled: {e}"));
        return Err(());
    }
    rx.recv().map_err(|_| note("alert", "closed without an answer"))
}

/// A yes or no question where Cancel is the default button (Return and Escape both cancel). True only for `yes`.
/// Off the main thread. Err(()) if the alert never showed.
pub fn confirm_cancel_first(app: &AppHandle, title: &str, text: &str, yes: &str) -> Result<bool, ()> {
    let (title, text, yes) = (title.to_string(), text.to_string(), yes.to_string());
    let (tx, rx) = channel::<bool>();
    app.run_on_main_thread(move || {
        let Some(mtm) = MainThreadMarker::new() else { return };
        let a = NSAlert::new(mtm);
        a.setMessageText(&NSString::from_str(&title));
        a.setInformativeText(&NSString::from_str(&text));
        a.addButtonWithTitle(&NSString::from_str("Cancel"));
        a.addButtonWithTitle(&NSString::from_str(&yes));
        objc2_app_kit::NSApplication::sharedApplication(mtm).activate();
        let _ = tx.send(a.runModal() - objc2_app_kit::NSAlertFirstButtonReturn == 1);
    })
    .map_err(|_| ())?;
    rx.recv().map_err(|_| ())
}

/// A native alert with one text box (File > Profile > New Profile). `ok` is the main button, Cancel
/// comes after it. Some(text) for `ok`, None for Cancel; Err(()) if it never showed. Off the main thread.
/// The text is untrusted input: the caller checks it (profiles::check_name).
pub fn ask_text(app: &AppHandle, title: &str, text: &str, ok: &str) -> Result<Option<String>, ()> {
    use crate::crumbs::note;
    use objc2_app_kit::NSTextField;
    let (title, text, ok) = (title.to_string(), text.to_string(), ok.to_string());
    let (tx, rx) = channel::<Option<String>>();
    note("alert", &format!("scheduled: {title}"));
    app.run_on_main_thread(move || {
        let Some(mtm) = MainThreadMarker::new() else { return };
        let a = NSAlert::new(mtm);
        a.setMessageText(&NSString::from_str(&title));
        a.setInformativeText(&NSString::from_str(&text));
        a.addButtonWithTitle(&NSString::from_str(&ok));
        a.addButtonWithTitle(&NSString::from_str("Cancel"));
        let field = NSTextField::textFieldWithString(&NSString::from_str(""), mtm);
        field.setFrameSize(objc2_foundation::NSSize::new(260.0, 24.0));
        a.setAccessoryView(Some(&field));
        a.window().setInitialFirstResponder(Some(&field));
        objc2_app_kit::NSApplication::sharedApplication(mtm).activate();
        let r = a.runModal() - objc2_app_kit::NSAlertFirstButtonReturn;
        note("alert", &format!("answered: button {r}"));
        let _ = tx.send((r == 0).then(|| field.stringValue().to_string()));
    })
    .map_err(|_| ())?;
    rx.recv().map_err(|_| ())
}

/// The last visible sign when no alert can show: the Dock icon bounces until Iron is brought forward.
pub fn request_attention(app: &AppHandle) {
    use crate::crumbs::note;
    let r = app.run_on_main_thread(|| {
        let Some(mtm) = MainThreadMarker::new() else { return };
        objc2_app_kit::NSApplication::sharedApplication(mtm).requestUserAttention(objc2_app_kit::NSRequestUserAttentionType::CriticalRequest);
        note("alert", "asked for attention instead");
    });
    if let Err(e) = r {
        note("alert", &format!("attention request could not be scheduled: {e}"));
    }
}

/// An open panel for folders only, starting at `at`. The folder Ali picks, or None. Picking a
/// folder there is the user intent macOS asks for before an app may read another app's data.
pub fn choose_folder(app: &AppHandle, at: &std::path::Path, message: &str) -> Option<std::path::PathBuf> {
    use crate::crumbs::note;
    #[cfg(feature = "selftest")]
    if let Some(h) = crate::brave::test_hooks() {
        note("panel", "selftest answered");
        return h.pick.clone();
    }
    let (at, message) = (at.to_path_buf(), message.to_string());
    let (tx, rx) = channel::<Option<std::path::PathBuf>>();
    note("panel", "scheduled");
    let r = app.run_on_main_thread(move || {
        let Some(mtm) = MainThreadMarker::new() else { return };
        let p = objc2_app_kit::NSOpenPanel::openPanel(mtm);
        p.setCanChooseDirectories(true);
        p.setCanChooseFiles(false);
        p.setAllowsMultipleSelection(false);
        p.setMessage(Some(&NSString::from_str(&message)));
        p.setCanCreateDirectories(true);
        p.setPrompt(Some(&NSString::from_str("Open")));
        let url = objc2_foundation::NSURL::fileURLWithPath(&NSString::from_str(&at.to_string_lossy()));
        p.setDirectoryURL(Some(&url));
        objc2_app_kit::NSApplication::sharedApplication(mtm).activate();
        note("panel", "shown");
        let ok = p.runModal() == objc2_app_kit::NSModalResponseOK;
        let picked = if ok { p.URL().and_then(|u| u.path()).map(|s| std::path::PathBuf::from(s.to_string())) } else { None };
        note("panel", if picked.is_some() { "answered: a folder" } else { "answered: cancelled" });
        let _ = tx.send(picked);
    });
    if let Err(e) = r {
        note("panel", &format!("could not be scheduled: {e}"));
        return None;
    }
    rx.recv().ok().flatten()
}

/// System Settings at Privacy & Security > Full Disk Access. A fixed address, no input.
pub fn open_privacy_pane() {
    #[cfg(feature = "selftest")]
    if crate::brave::test_hooks().is_some() {
        return;
    }
    let child = {
        let _spawning = crate::spawn_lock(); // see main.rs SPAWN
        std::process::Command::new("/usr/bin/open").arg("x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles").spawn()
    };
    let r = child.and_then(|mut c| c.wait());
    crate::crumbs::note("brave", if r.is_ok_and(|s| s.success()) { "opened Full Disk Access settings" } else { "could not open Full Disk Access settings" });
}

/// Selftest: (domain, name, httpOnly) of the cookies in the store whose domain and name match one of
/// `want` exactly. Only the test's own cookies are ever looked at.
#[cfg(feature = "selftest")]
pub fn list_for_test(app: &AppHandle, want: &[(&str, &str)]) -> Vec<(String, String, bool)> {
    let want: Vec<(String, String)> = want.iter().map(|(d, n)| (d.to_string(), n.to_string())).collect();
    let (tx, rx) = channel();
    let _ = app.run_on_main_thread(move || {
        let Some(mtm) = MainThreadMarker::new() else { return };
        let done = RcBlock::new(move |all: std::ptr::NonNull<objc2_foundation::NSArray<NSHTTPCookie>>| {
            // SAFETY: WebKit passes a valid array for the duration of the call.
            let all = unsafe { all.as_ref() };
            let v: Vec<(String, String, bool)> = all
                .iter()
                .map(|c| (c.domain().to_string(), c.name().to_string(), c.isHTTPOnly()))
                .filter(|(d, n, _)| want.iter().any(|(wd, wn)| wd == d && wn == n))
                .collect();
            let _ = tx.send(v);
        });
        // SAFETY: main thread.
        if let Some(s) = store(mtm) {
            unsafe { s.getAllCookies(&done) };
        }
    });
    rx.recv_timeout(Duration::from_secs(10)).unwrap_or_default()
}

/// Selftest: delete exactly the cookies `want` names (domain and name), and wait until WebKit says
/// each delete is done. Returns how many were deleted.
#[cfg(feature = "selftest")]
pub fn delete_for_test(app: &AppHandle, want: &[(&str, &str)]) -> usize {
    let want: Vec<(String, String)> = want.iter().map(|(d, n)| (d.to_string(), n.to_string())).collect();
    let (tx, rx) = channel::<usize>();
    let _ = app.run_on_main_thread(move || {
        let Some(mtm) = MainThreadMarker::new() else { return };
        let done = RcBlock::new(move |all: std::ptr::NonNull<objc2_foundation::NSArray<NSHTTPCookie>>| {
            let Some(mtm) = MainThreadMarker::new() else { return };
            // SAFETY: as in list_for_test.
            let all = unsafe { all.as_ref() };
            let hits: Vec<_> = all.iter().filter(|c| want.iter().any(|(d, n)| c.domain().to_string() == *d && c.name().to_string() == *n)).collect();
            let n = hits.len();
            if n == 0 {
                let _ = tx.send(0);
                return;
            }
            let left = Rc::new(Cell::new(n));
            let Some(s) = store(mtm) else {
                let _ = tx.send(0);
                return;
            };
            for c in &hits {
                let (left, tx) = (left.clone(), tx.clone());
                let gone = RcBlock::new(move || {
                    left.set(left.get() - 1);
                    if left.get() == 0 {
                        let _ = tx.send(n);
                    }
                });
                // SAFETY: main thread.
                unsafe { s.deleteCookie_completionHandler(c, Some(&gone)) };
            }
        });
        // SAFETY: main thread.
        if let Some(s) = store(mtm) {
            unsafe { s.getAllCookies(&done) };
        }
    });
    rx.recv_timeout(Duration::from_secs(10)).unwrap_or(0)
}

#[cfg(test)]
mod count_tests {
    use super::in_site;

    #[test]
    fn a_cookie_counts_for_its_registrable_domain_only() {
        for d in ["example.com", ".example.com", "www.example.com", ".sub.example.com", "EXAMPLE.com."] {
            assert!(in_site(d, "example.com"), "{d}");
        }
        for d in ["example.org", "notexample.com", "example.com.evil.com", "", ".", "com"] {
            assert!(!in_site(d, "example.com"), "{d}");
        }
        assert!(in_site("localhost", "localhost") && !in_site("a.localhost", "localhost"));
    }
}
