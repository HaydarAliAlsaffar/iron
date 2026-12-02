// The in-memory data stores of hidden pages (Phase 4). A hidden page does not use Ali's cookies. It
// gets a non-persistent WKWebsiteDataStore: cookies, storage and cache live in memory and are gone
// when the store is let go. Each owner (a sidebar job's id, or 0 for outside clients, who share one)
// has its own anonymous store, so two owners never see each other's cookies.
// Step 2: a store is kept by its number (hidden.rs), not by its owner. A torn-down store's number is
// never live again, so a page made after a teardown gets a new, empty store, never the old one.
// Step 3: a borrowed sign-in is a store of its own, per owner and host, made before its page with
// the cookies mac/cookies.rs copies in, and it carries the one-host content rule list every page in
// it gets. Every store is wiped (all website data, since the epoch) as it is let go.
// Main thread only: WebKit objects are, so the table is a thread_local that only it can reach.
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::MainThreadMarker;
use objc2_foundation::NSDate;
use objc2_web_kit::{WKAudiovisualMediaTypes, WKContentRuleList, WKInactiveSchedulingPolicy, WKWebViewConfiguration, WKWebsiteDataStore};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::mpsc::Sender;

struct Held {
    #[cfg_attr(not(feature = "selftest"), allow(dead_code))] // read by the selftest's views
    owner: u64,
    store: Retained<WKWebsiteDataStore>,
    /// A borrowed store's one-host list (borrow.rs `one_host_rules`). None for an anonymous store.
    list: Option<Retained<WKContentRuleList>>,
}

thread_local! {
    /// Store number -> the WebKit store.
    static ANON: RefCell<HashMap<u64, Held>> = RefCell::new(HashMap::new());
    /// Stores let go of whose final wipe WebKit has not confirmed yet.
    static FINISHING: RefCell<std::collections::HashSet<u64>> = RefCell::new(std::collections::HashSet::new());
    /// Callers waiting for a store's teardown to be over (`when_gone`).
    static WAITERS: RefCell<HashMap<u64, Vec<Sender<()>>>> = RefCell::new(HashMap::new());
}

/// `tx` hears once store `gen` is let go after its last view closed and its final wipe is confirmed,
/// whichever teardown did it (the reaper, revoke, expiry, a connection's end): at once if that is
/// over already or the store never had a WebKit store. One teardown per store; every caller waits on
/// it. Main thread.
pub fn when_gone(gen: u64, tx: Sender<()>) {
    let busy = ANON.with(|m| m.borrow().contains_key(&gen)) || FINISHING.with(|f| f.borrow().contains(&gen));
    if busy {
        WAITERS.with(|w| w.borrow_mut().entry(gen).or_default().push(tx));
    } else {
        let _ = tx.send(());
    }
}

/// Store `gen`'s final wipe is confirmed: its teardown is over.
fn gone_now(gen: u64) {
    FINISHING.with(|f| f.borrow_mut().remove(&gen));
    for tx in WAITERS.with(|w| w.borrow_mut().remove(&gen)).unwrap_or_default() {
        let _ = tx.send(());
    }
}

/// Make `config` a hidden page's: the in-memory store number `gen` of `owner`, WebKit not slowing the
/// page down for being out of sight, and no media without a user action (so no sound). A borrowed
/// store's page also gets its one-host list, and only a store made by `begin_borrow` will do. Main
/// thread; false if it could not be done or `gen` was torn down meanwhile (the caller then builds
/// nothing: a hidden page must never use Ali's store, nor a store that was torn down).
pub fn make_hidden(config: &WKWebViewConfiguration, owner: u64, gen: u64) -> bool {
    let Some(mtm) = MainThreadMarker::new() else { return false };
    if gen == 0 || !crate::hidden::is_live(gen) {
        return false;
    }
    let borrowed = crate::hidden::host_of(gen).is_some();
    let held = ANON.with(|m| {
        let mut m = m.borrow_mut();
        if borrowed {
            // Never an empty stand-in: no copied store or no list means no page.
            return m.get(&gen).filter(|h| h.list.is_some()).map(|h| (h.store.clone(), h.list.clone()));
        }
        // SAFETY: main thread; plain object creation.
        let h = m.entry(gen).or_insert_with(|| Held { owner, store: unsafe { WKWebsiteDataStore::nonPersistentDataStore(mtm) }, list: None });
        Some((h.store.clone(), None))
    });
    let Some((store, list)) = held else { return false };
    // SAFETY: main thread; plain setters on a configuration nobody has used yet.
    unsafe {
        config.setWebsiteDataStore(&store);
        config.preferences().setInactiveSchedulingPolicy(WKInactiveSchedulingPolicy::None);
        config.setMediaTypesRequiringUserActionForPlayback(WKAudiovisualMediaTypes::All);
        if let Some(l) = &list {
            #[cfg(feature = "selftest")]
            let attach = !NO_LIST.load(std::sync::atomic::Ordering::SeqCst);
            #[cfg(not(feature = "selftest"))]
            let attach = true;
            if attach {
                config.userContentController().addContentRuleList(l);
            }
        }
    }
    // A borrowed page gets no WebRTC: a peer connection's traffic (STUN, TURN, data channels) is not a
    // load the one-host list sees. Fail closed: no switch, no page.
    list.is_none() || no_webrtc(config)
}

/// Turn RTCPeerConnection off for pages made with `config` (WebKit's `_setPeerConnectionEnabled:`,
/// a private setting of WKPreferences that WebKit's own tests use; probed on this Mac 26/11/26). With
/// it off, the constructor is not defined in any frame of the page. False if this WebKit lacks it.
fn no_webrtc(config: &WKWebViewConfiguration) -> bool {
    use objc2::runtime::{Bool, NSObjectProtocol};
    // SAFETY: main thread; a plain getter on a configuration nobody has used yet.
    let prefs = unsafe { config.preferences() };
    let set = objc2::sel!(_setPeerConnectionEnabled:);
    if !prefs.respondsToSelector(set) {
        return false;
    }
    // SAFETY: WKPreferences answers this selector (checked above); it takes one BOOL, returns nothing.
    unsafe {
        let () = objc2::msg_send![&*prefs, _setPeerConnectionEnabled: Bool::NO];
    }
    true
}

/// Selftest only: build borrowed pages without their one-host list (to reach the backstop that
/// closes a page that committed on another host).
#[cfg(feature = "selftest")]
pub static NO_LIST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Step 1 of a borrow, on the main thread: compile store `gen`'s one-host list (`json`, in the rule
/// list store at `dir`) and make its empty in-memory store. `done` gets true once both exist and
/// `gen` is still live.
pub fn begin_borrow(owner: u64, gen: u64, dir: &std::path::Path, json: &str, done: Sender<bool>) {
    let Some(mtm) = MainThreadMarker::new() else {
        let _ = done.send(false);
        return;
    };
    let id = format!("{}{gen}", super::blocker::BORROW_PREFIX);
    super::blocker::compile_one(dir, &id, json, move |list| {
        let ok = match list {
            Some(list) if crate::hidden::is_live(gen) => {
                // SAFETY: main thread (WebKit calls the compile's answer there); plain object creation.
                let store = unsafe { WKWebsiteDataStore::nonPersistentDataStore(mtm) };
                ANON.with(|m| m.borrow_mut().insert(gen, Held { owner, store, list: Some(list) }));
                true
            }
            _ => false,
        };
        let _ = done.send(ok);
    });
}

/// Borrowed store `gen`'s WebKit store, if it is held and still live. Main thread.
pub fn borrowed(gen: u64) -> Option<Retained<WKWebsiteDataStore>> {
    if !crate::hidden::is_live(gen) {
        return None;
    }
    ANON.with(|m| m.borrow().get(&gen).filter(|h| h.list.is_some()).map(|h| h.store.clone()))
}

/// Delete every cookie and all website data in `store`, of every type, since the epoch. `done` runs
/// once WebKit says it is gone. The block keeps the store alive until then. Main thread.
fn wipe(mtm: MainThreadMarker, gen: u64, store: Retained<WKWebsiteDataStore>, done: impl FnOnce() + 'static) {
    let done = Cell::new(Some(done));
    let keep = store.clone();
    let block = RcBlock::new(move || {
        let _ = &keep;
        #[cfg(feature = "selftest")]
        WIPED.lock().unwrap_or_else(|e| e.into_inner()).push(gen);
        let _ = gen;
        if let Some(f) = done.take() {
            f();
        }
    });
    // SAFETY: main thread; the set and the date are valid for the call, and WebKit copies the block.
    unsafe {
        let types = WKWebsiteDataStore::allWebsiteDataTypes(mtm);
        store.removeDataOfTypes_modifiedSince_completionHandler(&types, &NSDate::dateWithTimeIntervalSince1970(0.0), &block);
    }
}

/// Let go of store `gen` (after its last hidden page closed), wiped first. A live borrowed store is
/// kept: its sign-in lasts until revoke, expiry or a teardown, not until its last page. Main thread.
pub fn release(gen: u64) {
    if crate::hidden::host_of(gen).is_some() {
        return;
    }
    let Some(mtm) = MainThreadMarker::new() else { return };
    if let Some(h) = ANON.with(|m| m.borrow_mut().remove(&gen)) {
        wipe(mtm, gen, h.store, || {});
    }
}

/// Every store that is torn down (its number no longer live) is wiped; it is let go too, once no view
/// uses it (`in_use`: a tab in the list, or a view still closing), so the last wipe is always against
/// the store its pages used and comes after they closed. `done` gets one message once WebKit has
/// answered for all of them (at once if there are none). Main thread.
pub fn wipe_dead(done: Option<Sender<()>>, in_use: impl Fn(u64) -> bool) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    // (store number, its WebKit store, let go now: its final wipe)
    let dead: Vec<(u64, Retained<WKWebsiteDataStore>, bool)> = ANON.with(|m| {
        let mut m = m.borrow_mut();
        let gens: Vec<u64> = m.keys().copied().filter(|g| !crate::hidden::is_live(*g)).collect();
        gens.into_iter().filter_map(|g| if in_use(g) { m.get(&g).map(|h| (g, h.store.clone(), false)) } else { m.remove(&g).map(|h| (g, h.store, true)) }).collect()
    });
    FINISHING.with(|f| f.borrow_mut().extend(dead.iter().filter(|d| d.2).map(|d| d.0)));
    if dead.is_empty() {
        if let Some(tx) = done {
            let _ = tx.send(());
        }
        return;
    }
    let left = Rc::new(Cell::new(dead.len()));
    for (gen, store, last) in dead {
        let (left, done) = (left.clone(), done.clone());
        wipe(mtm, gen, store, move || {
            if last {
                gone_now(gen);
            }
            left.set(left.get() - 1);
            if left.get() == 0 {
                if let Some(tx) = done {
                    let _ = tx.send(());
                }
            }
        });
    }
}

/// Selftest only: every store whose wipe WebKit has confirmed, in order.
#[cfg(feature = "selftest")]
pub static WIPED: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());

/// Is store `gen` held? (selftest)
#[cfg(feature = "selftest")]
pub fn held_gen(gen: u64) -> bool {
    ANON.with(|m| m.borrow().contains_key(&gen))
}

/// How many borrowed stores are held. (selftest)
#[cfg(feature = "selftest")]
pub fn borrowed_count() -> usize {
    ANON.with(|m| m.borrow().values().filter(|h| h.list.is_some()).count())
}

/// Is a store held for this owner? (selftest)
#[cfg(feature = "selftest")]
pub fn held(owner: u64) -> bool {
    ANON.with(|m| m.borrow().values().any(|h| h.owner == owner))
}

/// Cookie names in the owner's newest anonymous store (none if it holds no store), or in the running
/// profile's store when `owner` is None. Calls `done` with them, on the main thread. (selftest)
#[cfg(feature = "selftest")]
pub fn cookie_names(owner: Option<u64>, done: std::sync::mpsc::Sender<Vec<String>>) {
    names_of(owner.map_or(Pick::Default, Pick::Owner), done);
}

/// Cookie names in the real default store, on the main thread. (selftest)
#[cfg(feature = "selftest")]
pub fn default_cookie_names(done: std::sync::mpsc::Sender<Vec<String>>) {
    use objc2_foundation::{NSArray, NSHTTPCookie};
    let Some(mtm) = MainThreadMarker::new() else { return };
    let block = RcBlock::new(move |all: std::ptr::NonNull<NSArray<NSHTTPCookie>>| {
        // SAFETY: WebKit hands a valid array for the call.
        let _ = done.send(unsafe { all.as_ref() }.to_vec().iter().map(|c| c.name().to_string()).collect());
    });
    // SAFETY: main thread.
    unsafe { real_default_store(mtm).httpCookieStore().getAllCookies(&block) };
}

/// Cookie names in store `gen` (none if it is not held). (selftest)
#[cfg(feature = "selftest")]
pub fn cookie_names_in(gen: u64, done: std::sync::mpsc::Sender<Vec<String>>) {
    names_of(Pick::Gen(gen), done);
}

#[cfg(feature = "selftest")]
enum Pick {
    Default,
    Owner(u64),
    Gen(u64),
}

#[cfg(feature = "selftest")]
fn names_of(pick: Pick, done: std::sync::mpsc::Sender<Vec<String>>) {
    use objc2_foundation::{NSArray, NSHTTPCookie};
    let Some(mtm) = MainThreadMarker::new() else { return };
    // SAFETY: main thread; WebKit calls the block on the main thread.
    unsafe {
        let store = match pick {
            Pick::Owner(o) => ANON.with(|m| m.borrow().iter().filter(|(_, h)| h.owner == o && h.list.is_none()).max_by_key(|(g, _)| **g).map(|(_, h)| h.store.clone())),
            Pick::Gen(g) => ANON.with(|m| m.borrow().get(&g).map(|h| h.store.clone())),
            Pick::Default => profile_store(mtm),
        };
        let Some(store) = store else {
            let _ = done.send(vec![]);
            return;
        };
        let block = RcBlock::new(move |all: std::ptr::NonNull<NSArray<NSHTTPCookie>>| {
            let names = all.as_ref().to_vec().iter().map(|c| c.name().to_string()).collect();
            let _ = done.send(names);
        });
        store.httpCookieStore().getAllCookies(&block);
    }
}

// ---- Profiles (Phase 7 item 5) ----

thread_local! {
    /// The profile stores made so far, by WebKit store id (one object per id).
    static PROFILE_STORES: RefCell<HashMap<[u8; 16], Retained<WKWebsiteDataStore>>> = RefCell::new(HashMap::new());
}

/// The running profile's WebKit store: the default store for the first profile, its own persistent
/// store (`dataStoreForIdentifier:`) for any other. Every visible view and every cookie call (Import
/// from Brave, borrowed sign-ins, the selftest) gets its store here and nowhere else. None (no
/// profile picked, or the store cannot be made): the caller builds no view and sets no cookie.
/// Main thread.
pub fn profile_store(mtm: MainThreadMarker) -> Option<Retained<WKWebsiteDataStore>> {
    #[cfg(feature = "selftest")]
    if crate::profiles::test::FAIL_STORE.load(std::sync::atomic::Ordering::SeqCst) {
        return None;
    }
    let id = crate::profiles::store_id()?;
    #[cfg(feature = "selftest")]
    let id = if crate::profiles::test::control("store") { None } else { id }; // negative control
    // A selftest run never uses the default store (Ali's real one): its own persistent store instead.
    #[cfg(feature = "selftest")]
    let id = id.or_else(crate::profiles::selftest_store);
    let Some(id) = id else {
        return Some(real_default_store(mtm));
    };
    let store = PROFILE_STORES.with(|m| {
        m.borrow_mut()
            .entry(id)
            // SAFETY: main thread; the id is never all zero (profiles::valid_id), which is the one case WebKit throws on.
            .or_insert_with(|| unsafe { WKWebsiteDataStore::dataStoreForIdentifier(&objc2_foundation::NSUUID::from_bytes(id), mtm) })
            .clone()
    });
    Some(store)
}

/// WebKit's default store: Ali's real cookies. Only the first profile's views, and the one-time cleanup
/// and the selftest's check that reads it, use it.
pub fn real_default_store(mtm: MainThreadMarker) -> Retained<WKWebsiteDataStore> {
    // SAFETY: main thread (mtm); the default store lives for the whole app.
    unsafe { WKWebsiteDataStore::defaultDataStore(mtm) }
}

/// A leftover of an old selftest run: the exact name prefix on a fixture host (what the selftest
/// fixtures serve from), nothing else. A real site's cookie with such a name stays.
pub fn is_selftest_cookie(name: &str, domain: &str) -> bool {
    let host = domain.trim_start_matches('.').trim_start_matches('[').trim_end_matches(']');
    name.starts_with("iron_selftest_") && (matches!(host, "localhost" | "127.0.0.1" | "::1") || host.ends_with(".localhost"))
}

/// One time: delete the `iron_selftest_` cookies on fixture hosts that old selftest runs left in the
/// default store. `marker` is written only after every delete reported done and a second read finds
/// none left; on any failure there is no marker and the next start tries again. Any thread; the work
/// runs on the main thread.
pub fn clean_selftest_cookies(app: &tauri::AppHandle, marker: std::path::PathBuf) {
    use objc2_foundation::{NSArray, NSHTTPCookie};
    if marker.exists() {
        return;
    }
    let _ = app.run_on_main_thread(move || {
        let Some(mtm) = MainThreadMarker::new() else { return };
        let left_of = |all: &NSArray<NSHTTPCookie>| -> Vec<Retained<NSHTTPCookie>> { all.to_vec().into_iter().filter(|c| is_selftest_cookie(&c.name().to_string(), &c.domain().to_string())).collect() };
        // The second read, after every delete reported: nothing left means the marker.
        let verify: Rc<dyn Fn()> = Rc::new(move || {
            let marker = marker.clone();
            let block = RcBlock::new(move |all: std::ptr::NonNull<NSArray<NSHTTPCookie>>| {
                // SAFETY: WebKit hands a valid array for the call.
                if left_of(unsafe { all.as_ref() }).is_empty() {
                    let _ = std::fs::write(&marker, "done
");
                }
            });
            // SAFETY: main thread.
            unsafe { real_default_store(mtm).httpCookieStore().getAllCookies(&block) };
        });
        let done = RcBlock::new(move |all: std::ptr::NonNull<NSArray<NSHTTPCookie>>| {
            // SAFETY: WebKit hands a valid array for the call; main thread.
            let found = left_of(unsafe { all.as_ref() });
            if found.is_empty() {
                verify();
                return;
            }
            let store = unsafe { real_default_store(mtm).httpCookieStore() };
            let left = Rc::new(Cell::new(found.len()));
            for c in &found {
                let (left, verify) = (left.clone(), verify.clone());
                let gone = RcBlock::new(move || {
                    left.set(left.get() - 1);
                    if left.get() == 0 {
                        verify();
                    }
                });
                // SAFETY: main thread.
                unsafe { store.deleteCookie_completionHandler(c, Some(&gone)) };
            }
        });
        // SAFETY: main thread.
        unsafe { real_default_store(mtm).httpCookieStore().getAllCookies(&done) };
    });
}

/// The persistent profile stores WebKit has on disk. Main thread; `done` hears once.
fn store_ids(mtm: MainThreadMarker, done: impl FnOnce(Vec<[u8; 16]>) + 'static) {
    use objc2_foundation::{NSArray, NSUUID};
    let done = Cell::new(Some(done));
    let block = RcBlock::new(move |all: std::ptr::NonNull<NSArray<NSUUID>>| {
        // SAFETY: WebKit hands a valid array for the call.
        let ids = unsafe { all.as_ref() }.to_vec().iter().map(|u| u.as_bytes()).collect();
        if let Some(f) = done.take() {
            f(ids);
        }
    });
    // SAFETY: main thread; WebKit calls the block on the main thread.
    unsafe { WKWebsiteDataStore::fetchAllDataStoreIdentifiers(&block, mtm) };
}

/// Remove profile store `id` from disk (a profile delete). Never the running profile's (profiles.rs
/// refuses that first). Ok if WebKit has no such store. Off the main thread; waits up to 15 s.
pub fn remove_profile_store(app: &tauri::AppHandle, id: [u8; 16]) -> Result<(), String> {
    #[cfg(feature = "selftest")]
    if crate::profiles::test::FAIL_REMOVE.load(std::sync::atomic::Ordering::SeqCst) {
        return Err("WebKit did not remove the store (selftest)".into());
    }
    let (tx, rx) = std::sync::mpsc::channel::<Result<(), String>>();
    app.run_on_main_thread(move || {
        let Some(mtm) = MainThreadMarker::new() else {
            let _ = tx.send(Err("not on the main thread".into()));
            return;
        };
        // Let go of our own object first: WebKit removes only a store nobody holds.
        PROFILE_STORES.with(|m| m.borrow_mut().remove(&id));
        store_ids(mtm, move |ids| {
            if !ids.contains(&id) {
                let _ = tx.send(Ok(()));
                return;
            }
            let tx = Cell::new(Some(tx));
            let block = RcBlock::new(move |err: *mut objc2_foundation::NSError| {
                let r = if err.is_null() {
                    Ok(())
                } else {
                    // SAFETY: a non-null error from WebKit is a valid NSError for the call.
                    Err(format!("WebKit did not remove the store: {}", unsafe { (*err).localizedDescription() }))
                };
                if let Some(tx) = tx.take() {
                    let _ = tx.send(r);
                }
            });
            // SAFETY: main thread; the id is a valid UUID; WebKit calls the block on the main thread.
            unsafe { WKWebsiteDataStore::removeDataStoreForIdentifier_completionHandler(&objc2_foundation::NSUUID::from_bytes(id), &block, mtm) };
        });
    })
    .map_err(|e| e.to_string())?;
    rx.recv_timeout(std::time::Duration::from_secs(15)).map_err(|_| "WebKit did not answer the removal".to_string())?
}

/// Does WebKit have profile store `id` on disk? (selftest)
#[cfg(feature = "selftest")]
pub fn store_exists(app: &tauri::AppHandle, id: [u8; 16]) -> Option<bool> {
    let (tx, rx) = std::sync::mpsc::channel();
    app.run_on_main_thread(move || {
        if let Some(mtm) = MainThreadMarker::new() {
            store_ids(mtm, move |ids| {
                let _ = tx.send(ids.contains(&id));
            });
        }
    })
    .ok()?;
    rx.recv_timeout(std::time::Duration::from_secs(10)).ok()
}

/// The running profile's store id as hex, "default" for the default store, None for no store. (selftest)
#[cfg(feature = "selftest")]
pub fn profile_store_name(app: &tauri::AppHandle) -> Option<String> {
    let (tx, rx) = std::sync::mpsc::channel();
    app.run_on_main_thread(move || {
        let name = MainThreadMarker::new().and_then(profile_store).map(|s| {
            // SAFETY: main thread; a plain getter.
            unsafe { s.identifier() }.map_or_else(|| "default".to_string(), |u| u.as_bytes().iter().map(|b| format!("{b:02x}")).collect())
        });
        let _ = tx.send(name);
    })
    .ok()?;
    rx.recv_timeout(std::time::Duration::from_secs(10)).ok().flatten()
}

#[cfg(test)]
mod tests {
    #[test]
    fn selftest_cookie_is_an_exact_prefix_on_a_fixture_host() {
        for (n, d) in [("iron_selftest_devtok", "127.0.0.1"), ("iron_selftest_", "localhost"), ("iron_selftest_pk", ".localhost"), ("iron_selftest_x", "a.localhost"), ("iron_selftest_x", "::1"), ("iron_selftest_x", "[::1]")] {
            assert!(super::is_selftest_cookie(n, d), "{n} {d}");
        }
        for (n, d) in [("", "127.0.0.1"), ("iron_selftest", "127.0.0.1"), ("Iron_selftest_a", "localhost"), ("xiron_selftest_a", "localhost"), ("iron-selftest_a", "localhost"), ("session", "localhost"), ("iron_selftest_a", "example.com"), ("iron_selftest_a", "evil-localhost"), ("iron_selftest_a", "localhost.evil.com"), ("iron_selftest_a", "127.0.0.1.evil.com"), ("iron_selftest_a", "")] {
            assert!(!super::is_selftest_cookie(n, d), "{n} {d}");
        }
    }
}
