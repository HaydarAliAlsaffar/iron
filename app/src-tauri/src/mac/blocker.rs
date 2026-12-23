// Mac network blocking and per-frame scripts. All the Objective-C (unsafe) code for them is
// here. Everything runs on the main thread (WebKit objects are main-thread only), and the
// state sits in thread_local variables that only the main thread ever sees. The pattern is
// the one proven in spikes/08-mac-swap (docs/SPIKES.md, section 08).
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_foundation::{NSError, NSString, NSURL};
use objc2_web_kit::{
    WKContentRuleList, WKContentWorld, WKContentRuleListStore, WKUserContentController, WKUserScript, WKUserScriptInjectionTime,
    WKWebViewConfiguration,
};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

/// Most (frame host, top host) scripts remembered per tab. A page cannot make this grow without bound.
const MAX_HOSTS: usize = 64;
/// A "reload without blocking" is over after this long whatever happens (shield.rs runs a timer).
static BARE_MS: AtomicU64 = AtomicU64::new(30_000);

pub fn bare_max() -> Duration {
    Duration::from_millis(BARE_MS.load(Ordering::Relaxed))
}

/// A shorter limit for the selftest.
#[cfg(feature = "selftest")]
pub fn set_bare_max(ms: u64) {
    BARE_MS.store(ms, Ordering::Relaxed);
}
const IDS: [&str; 2] = ["iron-full", "iron-light"];

struct Tab {
    ucc: Retained<WKUserContentController>,
    // Tauri's own scripts, taken at the first rebuild (wry added them before any page loaded)
    // and put back after every removeAllUserScripts.
    base: Option<Vec<Retained<WKUserScript>>>,
    // "frame host|top host" -> JavaScript body. Cleared on every main-frame commit and on a mode change.
    map: BTreeMap<String, String>,
    // False until Tauri has added its own scripts to the controller (`new_config` runs before the
    // tab is built). Before that, a rebuild would snapshot `base` too early and later rebuilds
    // would drop Tauri's scripts. Set by `ready`, or by the first navigation or commit (both
    // can only happen after the tab is built).
    ready: bool,
    // The dark script `new_config` put in the controller, so the base snapshot can leave it out.
    dark_added: Option<Retained<WKUserScript>>,
    // "Reload without blocking" (watchdog.rs): the lists are off in this tab. When it began, and
    // whether the reloaded page has committed yet.
    bare: Option<(Instant, bool)>,
    // A hidden page (Phase 4): it never gets the dark-mode script.
    hidden: bool,
    // The login field script (names.rs), None for a hidden page. In the controller only while a
    // helper is paired (`names::on`), ahead of every other script, as `new_config` first put it.
    field: Option<Retained<WKUserScript>>,
    // The user scripts `new_config` put in the controller (userscripts.rs; none for a hidden page or
    // when no file is installed), so the base snapshot can leave them out like the dark script.
    user_added: Vec<Retained<WKUserScript>>,
    // CiC round 4: the console and request recorder (mac/channel.rs `cap_install`), once a tool
    // asked in this tab. Put back after every removeAllUserScripts, last, until `drop_capture`.
    cap: Vec<Retained<WKUserScript>>,
}

struct Pending {
    token: u64,
    done: Sender<Result<(), String>>,
    results: [Option<Result<Retained<WKContentRuleList>, String>>; 2],
}

type Compiled = [Retained<WKContentRuleList>; 2];

thread_local! {
    static TABS: RefCell<HashMap<String, Tab>> = RefCell::new(HashMap::new());
    // Index 0 is Full, 1 is Light. The lists every tab has right now.
    static LISTS: RefCell<[Option<Retained<WKContentRuleList>>; 2]> = const { RefCell::new([None, None]) };
    static STORE: RefCell<Option<Retained<WKContentRuleListStore>>> = const { RefCell::new(None) };
    static PENDING: RefCell<Option<Pending>> = const { RefCell::new(None) };
    // Compiled and waiting for `commit`. Only one, and only for the token that made it.
    static CANDIDATE: RefCell<Option<(u64, Compiled)>> = const { RefCell::new(None) };
    // The dark-mode script (dark.rs). One object shared by every tab, main frame only.
    static DARK: RefCell<Option<Retained<WKUserScript>>> = const { RefCell::new(None) };
    // The user scripts (userscripts.rs): at most two, one per world. Empty when no file is installed.
    static USER: RefCell<Vec<Retained<WKUserScript>>> = const { RefCell::new(Vec::new()) };
}

/// The world of the user scripts. It has no message handler, so a user script cannot reach Iron's
/// bridge, and it is not the passwords world (channel.rs) or the page's.
const USER_WORLD: &str = "iron-user";

/// Selftest negative controls (`IRON_USER_CONTROL=bridge|frames|hidden`): turn one guard off so its
/// check lines must FAIL. Always false in a normal build.
#[cfg(feature = "selftest")]
fn control(name: &str) -> bool {
    std::env::var("IRON_USER_CONTROL").is_ok_and(|v| v == name)
}
#[cfg(not(feature = "selftest"))]
fn control(_: &str) -> bool {
    false
}

fn ns(s: &str) -> Retained<NSString> {
    NSString::from_str(s)
}

/// A configuration for a new tab, with both rule lists already attached, so the very first
/// load is covered. Tauri adds its own scripts to its controller when it builds the tab.
/// `hidden` is Some((owner, store number)) for a hidden page: it gets that in-memory data store
/// (stores.rs) and no dark-mode script, and keeps the rule lists and the bridge. A visible tab gets
/// the running profile's store (stores.rs `profile_store`). None if the store could not be set (or
/// was torn down meanwhile).
pub fn new_config(label: &str, hidden: Option<(u64, u64)>) -> Option<Retained<WKWebViewConfiguration>> {
    let mtm = MainThreadMarker::new()?;
    // SAFETY: main thread; plain object creation and reads.
    unsafe {
        let config = WKWebViewConfiguration::new(mtm);
        no_backspace_back(&config);
        if hidden.is_some_and(|(owner, gen)| !super::stores::make_hidden(&config, owner, gen)) {
            return None;
        }
        // A visible view gets the running profile's store, set every time (also the first profile's
        // default store): no store, no view (profiles.rs).
        if hidden.is_none() {
            let store = super::stores::profile_store(mtm)?;
            config.setWebsiteDataStore(&store);
        }
        attach(&config, label, hidden, mtm);
        Some(config)
    }
}

/// Backspace only deletes (Ali, 22/12/26): WebKit's private `_setBackspaceKeyNavigationEnabled:` is
/// on by default and goes back a page outside a text field. Popups copy their opener's preferences.
/// Back and forward stay on Cmd+Left/Right and Cmd+[/]. Probed on this Mac 22/12/26.
fn no_backspace_back(config: &WKWebViewConfiguration) {
    use objc2::runtime::{Bool, NSObjectProtocol};
    // SAFETY: main thread; a plain getter on a configuration nobody has used yet.
    let prefs = unsafe { config.preferences() };
    if prefs.respondsToSelector(objc2::sel!(_setBackspaceKeyNavigationEnabled:)) {
        // SAFETY: WKPreferences answers this selector (checked above); one BOOL, returns nothing.
        unsafe {
            let () = objc2::msg_send![&*prefs, _setBackspaceKeyNavigationEnabled: Bool::NO];
        }
    }
}

/// A popup (tabs.rs `popup`): WebKit's offered configuration, which must be used as it is (it ties
/// the new view to its opener). It carries the opener's controller, so the popup gets a fresh one
/// with everything a new tab gets. False (no popup) unless the offered store is the running
/// profile's own store, the one every visible tab has. Main thread.
pub fn popup_config(label: &str, config: &WKWebViewConfiguration) -> bool {
    let Some(mtm) = MainThreadMarker::new() else { return false };
    // SAFETY: main thread; reads, one plain object creation and one setter.
    unsafe {
        let Some(store) = super::stores::profile_store(mtm) else { return false };
        if Retained::as_ptr(&config.websiteDataStore()) != Retained::as_ptr(&store) {
            return false;
        }
        config.setUserContentController(&WKUserContentController::new(mtm));
    }
    attach(config, label, None, mtm);
    true
}

// The rule lists, the dark and user scripts, the bridge and the field watch, on the controller of
// a new tab's configuration, and the tab's entry. Main thread.
fn attach(config: &WKWebViewConfiguration, label: &str, hidden: Option<(u64, u64)>, mtm: MainThreadMarker) {
    // SAFETY: main thread; plain object creation and reads.
    unsafe {
        let ucc = config.userContentController();
        LISTS.with(|l| {
            for list in l.borrow().iter().flatten() {
                ucc.addContentRuleList(list);
            }
        });
        let dark_added = if hidden.is_some() { None } else { DARK.with(|d| d.borrow().clone()) };
        if let Some(s) = &dark_added {
            ucc.addUserScript(s);
        }
        let user_added = if hidden.is_some() && !control("hidden") { Vec::new() } else { USER.with(|u| u.borrow().clone()) };
        for s in &user_added {
            ucc.addUserScript(s);
        }
        super::channel::attach(label, &ucc, mtm); // the private-world bridge (channel.rs)
        // Page full screen inside the Iron window, never WebKit's own window (pagefs.rs).
        if hidden.is_none() {
            super::pagefs::attach(config, label, mtm);
        }
        // The login field watch (names.rs): visible tabs only, and only while a helper is paired.
        let field = if hidden.is_none() { super::names::script(mtm) } else { None };
        if let Some(s) = field.as_ref().filter(|_| super::names::on()) {
            ucc.addUserScript(s);
        }
        TABS.with(|t| t.borrow_mut().insert(label.to_string(), Tab { ucc, base: None, map: BTreeMap::new(), ready: false, dark_added, bare: None, hidden: hidden.is_some(), field, user_added, cap: Vec::new() }));
    }
}

pub fn forget(label: &str) {
    TABS.with(|t| t.borrow_mut().remove(label));
    super::channel::forget(label);
}

// The page-world script. A frame runs only the entry for its own host AND its top page's host. The
// top page uses its own host as the top host; a frame reads it from location.ancestorOrigins (the
// outermost one). A frame that cannot tell its top host runs nothing. Bodies are JavaScript from the
// lists, wrapped in functions.
fn page_script(map: &BTreeMap<String, String>) -> Option<Retained<WKUserScript>> {
    let mtm = MainThreadMarker::new()?;
    let entries: Vec<String> = map.iter().map(|(k, body)| format!("{}:function(){{{body}\n}}", serde_json::to_string(k).unwrap_or_default())).collect();
    let src = format!(
        "(function(){{var m={{{}}};var t=location.hostname;if(window!==window.top){{var a=location.ancestorOrigins;if(!a||!a.length)return;try{{t=new URL(a[a.length-1]).hostname}}catch(e){{return}}}}var f=m[location.hostname+\"|\"+t];if(f)f();}})();",
        entries.join(",")
    );
    // SAFETY: plain object creation. false = inject into every frame, not just the main one.
    Some(unsafe { WKUserScript::initWithSource_injectionTime_forMainFrameOnly(WKUserScript::alloc(mtm), &ns(&src), WKUserScriptInjectionTime::AtDocumentStart, false) })
}

// Only for a ready tab (see `Tab::ready`).
fn rebuild(t: &mut Tab) {
    let dark = if t.hidden { None } else { DARK.with(|d| d.borrow().clone()) };
    // SAFETY: main thread; the controller is kept alive by `t.ucc`.
    unsafe {
        // Base is Tauri's scripts only. The dark script is also in the controller (new_config added
        // it), and it is added again below, so it is left out here (same object, compared by pointer)
        // or a tab would end up with two copies.
        let base = t.base.get_or_insert_with(|| {
            let ours = |s: &Retained<WKUserScript>| {
                let user = USER.with(|u| u.borrow().iter().any(|d| Retained::as_ptr(d) == Retained::as_ptr(s)));
                user || [dark.as_ref(), t.dark_added.as_ref(), t.field.as_ref()].into_iter().chain(t.user_added.iter().map(Some)).chain(t.cap.iter().map(Some)).flatten().any(|d| Retained::as_ptr(d) == Retained::as_ptr(s))
            };
            t.ucc.userScripts().to_vec().into_iter().filter(|s| !ours(s)).collect()
        });
        t.ucc.removeAllUserScripts();
        if let Some(s) = t.field.as_ref().filter(|_| super::names::on()) {
            t.ucc.addUserScript(s);
        }
        for s in base.iter() {
            t.ucc.addUserScript(s);
        }
        if let Some(s) = &dark {
            t.ucc.addUserScript(s);
        }
        if !t.hidden || control("hidden") {
            USER.with(|u| u.borrow().iter().for_each(|s| t.ucc.addUserScript(s)));
        }
        if !t.map.is_empty() {
            if let Some(s) = page_script(&t.map) {
                t.ucc.addUserScript(&s);
            }
        }
        for s in &t.cap {
            t.ucc.addUserScript(s);
        }
    }
}

/// CiC round 4: add the recorder's scripts to this tab's controller (for pages loaded from now on)
/// and keep them through rebuilds. Main thread.
pub fn add_capture(label: &str, scripts: Vec<Retained<WKUserScript>>) {
    TABS.with(|m| {
        if let Some(t) = m.borrow_mut().get_mut(label) {
            for s in &scripts {
                // SAFETY: main thread; the controller is kept alive by `t.ucc`.
                unsafe { t.ucc.addUserScript(s) };
            }
            t.cap.extend(scripts);
        }
    });
}

/// CiC round 4: take the recorder's scripts out of this tab's controller (the share ended, the job
/// ended or Stop). Main thread.
pub fn drop_capture(label: &str) {
    TABS.with(|m| {
        if let Some(t) = m.borrow_mut().get_mut(label).filter(|t| !t.cap.is_empty()) {
            t.cap.clear();
            // Fix L9: never "not ready" here. cap_install needs a committed page, and the first
            // navigation or commit sets `ready`, so a tab with capture scripts is always ready.
            debug_assert!(t.ready, "capture scripts in {label} before its first navigation");
            if t.ready {
                rebuild(t);
            }
        }
    });
}

/// Add scripts for frames in this tab, as ("frame host|top host", body) pairs. Call from
/// `on_navigation` (main thread, before the request starts). Does nothing if all are already there.
// shortcut: the table is per tab and filled per navigation, and WebKit does not say which frame a
// navigation is for. A frame whose request arrives before the new page's commit event is seen with
// the old top host, so it gets no script (it fails closed). Upgrade: the uBO Lite way, one static
// script holding every Full site's scriptlets keyed by host, deciding in the page from
// location.ancestorOrigins, with no per-navigation table.
pub fn add_entries(label: &str, items: Vec<(String, String)>) {
    TABS.with(|m| {
        let mut m = m.borrow_mut();
        let Some(t) = m.get_mut(label) else { return };
        t.ready = true; // a navigation only happens in a built tab
        let mut changed = false;
        for (key, body) in items {
            if t.map.get(&key) == Some(&body) {
                continue;
            }
            if t.map.len() >= MAX_HOSTS && !t.map.contains_key(&key) {
                t.map.pop_first();
            }
            t.map.insert(key, body);
            changed = true;
        }
        if changed {
            rebuild(t);
        }
    });
}

// The tab's lists come back (the current ones, whatever happened to them meanwhile).
fn restore(t: &mut Tab) {
    t.bare = None;
    // SAFETY: main thread; the lists are kept alive by LISTS.
    LISTS.with(|l| l.borrow().iter().flatten().for_each(|list| unsafe { t.ucc.addContentRuleList(list) }));
}

/// Turn the network lists off in this tab for its next load. Returns when it began (the caller's
/// timer ends exactly this one), or None if there is no such tab. `bare_navigation` skips the
/// scripts for the reload itself. Main thread.
pub fn go_bare(label: &str) -> Option<Instant> {
    TABS.with(|m| {
        let mut m = m.borrow_mut();
        let t = m.get_mut(label)?;
        if t.bare.is_none() {
            // SAFETY: main thread; the lists are kept alive by LISTS.
            LISTS.with(|l| l.borrow().iter().flatten().for_each(|list| unsafe { t.ucc.removeContentRuleList(list) }));
        }
        let now = Instant::now();
        t.bare = Some((now, false));
        Some(now)
    })
}

/// Give a tab its lists back at once (the reload failed, or its page finished loading). Main thread.
pub fn end_bare(label: &str) {
    TABS.with(|m| {
        if let Some(t) = m.borrow_mut().get_mut(label).filter(|t| t.bare.is_some()) {
            restore(t);
        }
    });
}

/// The timer: end the bare load that began at `since`, if it is still the one running. Main thread.
pub fn expire_bare(label: &str, since: Instant) {
    TABS.with(|m| {
        if let Some(t) = m.borrow_mut().get_mut(label).filter(|t| t.bare.map(|b| b.0) == Some(since)) {
            restore(t);
        }
    });
}

/// The page finished loading (wry's page-load Finished). Once the bare page has committed, that
/// ends the bare load. Main thread.
pub fn page_finished(label: &str) {
    TABS.with(|m| {
        if let Some(t) = m.borrow_mut().get_mut(label).filter(|t| matches!(t.bare, Some((_, true)))) {
            restore(t);
        }
    });
}

/// A frame of this tab is about to load (shield.rs `on_navigation`). True: this is the bare load
/// itself, so no scripts for it. Any navigation request after the bare page committed ends the bare
/// load first, so the new request has the lists. Main thread.
// shortcut: on_navigation cannot tell a frame from the top page, so a frame request after the
// commit also ends the bare load (the safe side). Upgrade: a native navigation delegate.
pub fn bare_navigation(label: &str) -> bool {
    TABS.with(|m| {
        let mut m = m.borrow_mut();
        let Some((t, (since, loaded))) = m.get_mut(label).and_then(|t| Some((t.bare?, t))).map(|(b, t)| (t, b)) else { return false };
        if !loaded && since.elapsed() <= bare_max() {
            return true;
        }
        restore(t);
        false
    })
}

/// The tab committed a page. The first commit after `go_bare` is the bare page itself; the next one
/// ends it. Main thread.
pub fn page_committed(label: &str) {
    TABS.with(|m| {
        let mut m = m.borrow_mut();
        let Some(t) = m.get_mut(label) else { return };
        match t.bare {
            Some((since, false)) if since.elapsed() <= bare_max() => t.bare = Some((since, true)),
            Some(_) => restore(t),
            None => {}
        }
    });
}

/// Is this tab's blocking off right now? (selftest)
/// How many recorder scripts the tab's controller list holds (None: no such tab). Selftest.
#[cfg(feature = "selftest")]
pub fn capture_scripts(label: &str) -> Option<usize> {
    TABS.with(|m| m.borrow().get(label).map(|t| t.cap.len()))
}

#[cfg(feature = "selftest")]
pub fn is_bare(label: &str) -> bool {
    TABS.with(|m| m.borrow().get(label).is_some_and(|t| t.bare.is_some()))
}

/// Forget every script of this tab (a new page committed). Main thread.
pub fn clear(label: &str) {
    TABS.with(|m| {
        if let Some(t) = m.borrow_mut().get_mut(label) {
            t.ready = true; // a commit only happens in a built tab
            if !t.map.is_empty() {
                t.map.clear();
                rebuild(t);
            }
        }
    });
}

/// Forget every script of every tab (modes changed). Main thread.
pub fn clear_all() {
    // Tabs not built yet have nothing to clear, and must not be marked ready here.
    let labels: Vec<String> = TABS.with(|m| m.borrow().iter().filter(|(_, t)| t.ready).map(|(l, _)| l.clone()).collect());
    for l in labels {
        clear(&l);
    }
}

/// Install (or remove, with None) the dark-mode script in every tab, and in tabs made later.
/// Open pages keep what they have until they load again. Main thread.
pub fn set_dark(js: Option<String>) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    // SAFETY: plain object creation. true = main frame only.
    let new = js.map(|src| unsafe { WKUserScript::initWithSource_injectionTime_forMainFrameOnly(WKUserScript::alloc(mtm), &ns(&src), WKUserScriptInjectionTime::AtDocumentStart, true) });
    DARK.with(|d| *d.borrow_mut() = new);
    TABS.with(|m| {
        // A tab not built yet is skipped: `ready` brings it up to date.
        for t in m.borrow_mut().values_mut().filter(|t| t.ready) {
            rebuild(t);
        }
    });
}

/// Install the user scripts (userscripts.rs) in every tab, and in tabs made later: `own` runs in the
/// "iron-user" world, `page` (one script per file) in the page's world. None for both removes them. Main frame only, document
/// start. Open pages keep what they have until they load again. Main thread.
pub fn set_user(own: Option<String>, page: Vec<String>) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    // SAFETY: plain object creation. true = main frame only.
    let make = |src: String, world: Retained<WKContentWorld>| unsafe { WKUserScript::initWithSource_injectionTime_forMainFrameOnly_inContentWorld(WKUserScript::alloc(mtm), &ns(&src), WKUserScriptInjectionTime::AtDocumentStart, !control("frames"), &world) };
    // SAFETY: main thread (the marker proves it); plain class methods.
    let (own_world, page_world) = unsafe { (WKContentWorld::worldWithName(&ns(USER_WORLD), mtm), WKContentWorld::pageWorld(mtm)) };
    let own_world = if control("bridge") { super::channel::world(mtm) } else { own_world };
    let new: Vec<_> = own.map(|s| make(s, own_world)).into_iter().chain(page.into_iter().map(|s| make(s, page_world.clone()))).collect();
    USER.with(|u| *u.borrow_mut() = new);
    TABS.with(|m| {
        for t in m.borrow_mut().values_mut().filter(|t| t.ready) {
            rebuild(t);
        }
    });
}

/// How many of the user scripts this tab's next load gets, and how many are installed. (selftest)
#[cfg(feature = "selftest")]
pub fn user_count(label: &str) -> (usize, usize) {
    let installed = USER.with(|u| u.borrow().clone());
    // SAFETY: main thread (TABS is main-thread only); a plain read of the controller's scripts.
    let in_tab = TABS.with(|m| m.borrow().get(label).map_or(0, |t| unsafe { t.ucc.userScripts().iter().filter(|s| installed.iter().any(|d| Retained::as_ptr(d) == Retained::as_ptr(s))).count() }));
    (in_tab, installed.len())
}

/// A helper was paired or stopped (names.rs, main queue): every built tab's next load gets the
/// login field script or not. Open pages keep what they have until they load again.
pub fn field_changed() {
    TABS.with(|m| {
        for t in m.borrow_mut().values_mut().filter(|t| t.ready && t.field.is_some()) {
            rebuild(t);
        }
    });
}

/// Does this tab's next load get the login field script? Asked at each commit (names.rs `committed`):
/// the committed page has field.js if its controller held it then. Main thread.
pub fn has_field(label: &str) -> bool {
    // SAFETY: main thread (TABS is main-thread only); a plain read of the controller's scripts.
    TABS.with(|m| m.borrow().get(label).is_some_and(|t| t.field.as_ref().is_some_and(|f| unsafe { t.ucc.userScripts().iter().any(|s| Retained::as_ptr(&s) == Retained::as_ptr(f)) })))
}

/// The tab's webview was built (Tauri's scripts are in): from now on it can be rebuilt, and it
/// gets the dark script as it is now, in case it changed while the tab was being made. Main thread.
pub fn ready(label: &str) {
    TABS.with(|m| {
        if let Some(t) = m.borrow_mut().get_mut(label) {
            t.ready = true;
            rebuild(t);
        }
    });
}

/// How many user scripts the tab has (selftest: Tauri's scripts must still be there).
#[cfg(feature = "selftest")]
pub fn script_count(label: &str) -> usize {
    TABS.with(|m| m.borrow().get(label).map_or(0, |t| unsafe { t.ucc.userScripts().len() }))
}

fn finish(token: u64, slot: usize, result: Result<Retained<WKContentRuleList>, String>) {
    let Some(p) = PENDING.with(|p| {
        let mut p = p.borrow_mut();
        let cur = p.as_mut().filter(|c| c.token == token)?;
        cur.results[slot] = Some(result);
        if cur.results.iter().all(Option::is_some) { p.take() } else { None }
    }) else {
        return; // cancelled or replaced: a late answer is ignored
    };
    let [a, b] = p.results;
    let answer = match (a.unwrap_or(Err("missing".into())), b.unwrap_or(Err("missing".into()))) {
        (Ok(full), Ok(light)) => {
            CANDIDATE.with(|c| *c.borrow_mut() = Some((token, [full, light])));
            Ok(())
        }
        (Err(e), _) | (_, Err(e)) => Err(e),
    };
    let _ = p.done.send(answer);
}

/// Put the compiled candidate into every tab (remove the old list, add the new one) and use it for
/// tabs opened later. False if `token` is not the candidate (cancelled, replaced or never compiled).
pub fn commit(token: u64) -> bool {
    let Some((_, new)) = CANDIDATE.with(|c| c.borrow_mut().take_if(|c| c.0 == token)) else { return false };
    let old = LISTS.with(|l| l.replace(new.clone().map(Some)));
    TABS.with(|t| {
        // A tab in a bare load has none of them; `restore` gives it the new ones.
        for tab in t.borrow().values().filter(|t| t.bare.is_none()) {
            // SAFETY: main thread; the lists are kept alive here.
            unsafe {
                for old in old.iter().flatten() {
                    tab.ucc.removeContentRuleList(old);
                }
                for list in &new {
                    tab.ucc.addContentRuleList(list);
                }
            }
        }
    });
    true
}

/// Drop a pending compile or a waiting candidate of this token: a late WebKit answer is ignored.
pub fn cancel(token: u64) {
    PENDING.with(|p| {
        let mut p = p.borrow_mut();
        if p.as_ref().is_some_and(|c| c.token == token) {
            *p = None;
        }
    });
    CANDIDATE.with(|c| {
        c.borrow_mut().take_if(|c| c.0 == token);
    });
}

/// The rule list store at `store_dir`, made the first time. Main thread.
fn rule_store(store_dir: &Path, mtm: MainThreadMarker) -> Option<Retained<WKContentRuleListStore>> {
    STORE.with(|s| {
        let mut s = s.borrow_mut();
        if s.is_none() {
            // SAFETY: main thread; the store is created at a folder we own.
            *s = unsafe { WKContentRuleListStore::storeWithURL(Some(&NSURL::fileURLWithPath(&ns(&store_dir.to_string_lossy()))), mtm) };
        }
        s.clone()
    })
}

/// Compile one list (a borrowed page's one-host list, borrow.rs) under `id`, then remove it from the
/// store on disk at once, so the host it names does not stay there; the compiled list in memory is
/// what pages use (the borrow selftest checks it still blocks). `done` gets the list, or None. Main
/// thread; WebKit answers on the main thread.
pub fn compile_one(store_dir: &Path, id: &str, json: &str, done: impl FnOnce(Option<Retained<WKContentRuleList>>) + 'static) {
    let Some(mtm) = MainThreadMarker::new() else {
        done(None);
        return;
    };
    let Some(store) = rule_store(store_dir, mtm) else {
        done(None);
        return;
    };
    let done = std::cell::Cell::new(Some(done));
    let (keep, name) = (store.clone(), id.to_string());
    let block = RcBlock::new(move |list: *mut WKContentRuleList, _err: *mut NSError| {
        // SAFETY: WebKit passes either a live list or null on the main thread.
        let list = unsafe { Retained::retain(list) };
        #[cfg(feature = "selftest")]
        let remove = !KEEP_LIST.load(Ordering::SeqCst);
        #[cfg(not(feature = "selftest"))]
        let remove = true;
        if remove {
            remove_list(&keep, &name);
        }
        if let Some(f) = done.take() {
            f(list);
        }
    });
    // SAFETY: the strings and the block are valid for the call; WebKit copies the block.
    unsafe { store.compileContentRuleListForIdentifier_encodedContentRuleList_completionHandler(Some(&ns(id)), Some(&ns(json)), Some(&block)) };
}

/// Selftest only: leave a borrowed page's list on disk after its compile (as a failed removal would),
/// so the selftest can see the file and the start-up sweep remove it.
#[cfg(feature = "selftest")]
pub static KEEP_LIST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The name every borrowed page's one-host list is compiled under (then a store number).
pub const BORROW_PREFIX: &str = "iron-borrow-";

/// Remove list `id` from the store on disk. A failure is logged (the id only: a store number, never
/// a host); the sweep at the next start (`sweep_borrowed`) tries again. Main thread.
fn remove_list(store: &WKContentRuleListStore, id: &str) {
    let what = id.to_string();
    let gone = RcBlock::new(move |err: *mut NSError| {
        if !err.is_null() {
            crate::crumbs::note("shield", &format!("could not remove the rule list {what}"));
        }
    });
    // SAFETY: main thread; the name is valid for the call and WebKit copies the block.
    unsafe { store.removeContentRuleListForIdentifier_completionHandler(Some(&ns(id)), Some(&gone)) };
}

/// At start-up: remove every borrowed page's list still in the store on disk (a removal that failed,
/// or Iron quit between a compile and its removal), so no host it names stays there. Main thread.
pub fn sweep_borrowed(store_dir: &Path) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let Some(store) = rule_store(store_dir, mtm) else { return };
    let keep = store.clone();
    let block = RcBlock::new(move |ids: *mut objc2_foundation::NSArray<NSString>| {
        // SAFETY: WebKit passes a live array of strings, or null, on the main thread.
        let Some(ids) = (unsafe { ids.as_ref() }) else { return };
        for id in ids.to_vec().iter().map(|s| s.to_string()).filter(|s| s.starts_with(BORROW_PREFIX)) {
            remove_list(&keep, &id);
        }
    });
    // SAFETY: main thread; WebKit copies the block.
    unsafe { store.getAvailableContentRuleListIdentifiers(Some(&block)) };
}

/// Compile both lists. Nothing is attached yet: on success the pair waits as the candidate until
/// `commit(token)`. `done` gets the answer. Main thread. WebKit compiles on its own queue, so the
/// main thread is not held up; the answer arrives later.
pub fn compile(store_dir: &Path, token: u64, full: &str, light: &str, done: Sender<Result<(), String>>) {
    let Some(mtm) = MainThreadMarker::new() else {
        let _ = done.send(Err("not on the main thread".into()));
        return;
    };
    let Some(store) = rule_store(store_dir, mtm) else {
        let _ = done.send(Err("no rule list store".into()));
        return;
    };
    PENDING.with(|p| *p.borrow_mut() = Some(Pending { token, done, results: [None, None] }));
    for (slot, json) in [full, light].into_iter().enumerate() {
        let block = RcBlock::new(move |list: *mut WKContentRuleList, err: *mut NSError| {
            // SAFETY: WebKit passes either a live list or a live error (or null) on the main thread.
            let r = unsafe {
                match Retained::retain(list) {
                    Some(l) => Ok(l),
                    None => Err(Retained::retain(err).map_or("unknown error".to_string(), |e| e.localizedDescription().to_string())),
                }
            };
            finish(token, slot, r);
        });
        // SAFETY: the strings and the block are valid for the call; WebKit copies the block.
        unsafe {
            store.compileContentRuleListForIdentifier_encodedContentRuleList_completionHandler(Some(&ns(IDS[slot])), Some(&ns(json)), Some(&block));
        }
    }
}
