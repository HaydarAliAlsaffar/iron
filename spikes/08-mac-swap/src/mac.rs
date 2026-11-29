// All the Objective-C (unsafe) code lives in this file, and nowhere else.
// Everything here must run on the main thread (WebKit objects are main-thread only).
// `on_navigation` and `with_webview` closures run there, so the thread_local state below is safe.
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{define_class, msg_send, MainThreadOnly};
use objc2_foundation::{MainThreadMarker, NSError, NSObject, NSObjectProtocol, NSString, NSURL};
use objc2_web_kit::{
    WKContentRuleList, WKContentRuleListStore, WKContentWorld, WKScriptMessage, WKScriptMessageHandler,
    WKUserContentController, WKUserScript, WKUserScriptInjectionTime,
};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;

/// Messages the private-world bridge delivered: "main=<bool> host=<origin host> body=<string>".
pub static BRIDGE: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// Microseconds spent inside `on_navigation` installs.
pub static INSTALL_US: Mutex<Vec<u128>> = Mutex::new(Vec::new());
/// Rule lists whose compile finished (ok or not), and the errors.
pub static COMPILED: AtomicUsize = AtomicUsize::new(0);
pub static COMPILE_ERRORS: Mutex<Vec<String>> = Mutex::new(Vec::new());

#[derive(Clone, Copy, PartialEq)]
pub enum Scripts {
    /// No scriptlet.
    None,
    /// on_navigation adds an entry for the URL's host, then replaces the one script.
    Dynamic,
    /// Fallback: one script with an entry for every host, installed once. No swap.
    Prefilled,
}

#[derive(Clone, Copy)]
pub struct Cfg {
    /// Swap the "block" list by the URL's host on every navigation (127.0.0.1 on, localhost off).
    pub swap_list: bool,
    /// A list attached once at creation and never swapped.
    pub static_list: Option<&'static str>,
    pub scripts: Scripts,
    /// Private-world bridge script + message handler.
    pub bridge: bool,
}

struct Tab {
    ucc: Retained<WKUserContentController>,
    base: Vec<Retained<WKUserScript>>, // Tauri's own scripts (and the bridge script), snapshotted
    attached: Option<&'static str>,
    map: BTreeMap<String, String>, // host -> JS function body
    cfg: Cfg,
}

thread_local! {
    static TABS: RefCell<HashMap<String, Tab>> = RefCell::new(HashMap::new());
    static LISTS: RefCell<HashMap<&'static str, Retained<WKContentRuleList>>> = RefCell::new(HashMap::new());
    static STORE: RefCell<Option<Retained<WKContentRuleListStore>>> = const { RefCell::new(None) };
}

fn ns(s: &str) -> Retained<NSString> {
    NSString::from_str(s)
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "Spike08Handler"]
    struct Handler;

    unsafe impl NSObjectProtocol for Handler {}

    unsafe impl WKScriptMessageHandler for Handler {
        #[unsafe(method(userContentController:didReceiveScriptMessage:))]
        fn did_receive(&self, _c: &WKUserContentController, m: &WKScriptMessage) {
            // SAFETY: WebKit passes a live message on the main thread. We only read it.
            // Frame and origin come from WebKit (frameInfo), never from the payload.
            let line = unsafe {
                let f = m.frameInfo();
                let body = m.body();
                let body = body.downcast_ref::<NSString>().map(|s| s.to_string()).unwrap_or_default();
                format!("main={} host={} body={}", f.isMainFrame(), f.securityOrigin().host(), body)
            };
            BRIDGE.lock().unwrap().push(line);
        }
    }
);

impl Handler {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = mtm.alloc::<Handler>().set_ivars(());
        // SAFETY: standard init of a class defined above (no ivars).
        unsafe { msg_send![super(this), init] }
    }
}

fn script(src: &str, time: WKUserScriptInjectionTime, world: Option<&WKContentWorld>) -> Retained<WKUserScript> {
    let mtm = MainThreadMarker::new().expect("main thread");
    // SAFETY: plain object creation. false = inject into every frame, not just the main one.
    unsafe {
        match world {
            Some(w) => WKUserScript::initWithSource_injectionTime_forMainFrameOnly_inContentWorld(
                WKUserScript::alloc(mtm),
                &ns(src),
                time,
                false,
                w,
            ),
            None => WKUserScript::initWithSource_injectionTime_forMainFrameOnly(WKUserScript::alloc(mtm), &ns(src), time, false),
        }
    }
}

/// The page-world script: one function per host, each frame runs only its own host's entry.
fn page_script(map: &BTreeMap<String, String>) -> Retained<WKUserScript> {
    let entries: Vec<String> = map
        .iter()
        .map(|(h, body)| format!("{}:function(){{{}}}", serde_json::to_string(h).unwrap(), body))
        .collect();
    let src = format!("(function(){{var m={{{}}};var f=m[location.hostname];if(f)f();}})();", entries.join(","));
    script(&src, WKUserScriptInjectionTime::AtDocumentStart, None)
}

fn rebuild(t: &Tab) {
    // SAFETY: main thread, controller kept alive by `t.ucc`.
    unsafe {
        t.ucc.removeAllUserScripts();
        for s in &t.base {
            t.ucc.addUserScript(s);
        }
        if t.cfg.scripts != Scripts::None {
            t.ucc.addUserScript(&page_script(&t.map));
        }
    }
}

fn set_list(t: &mut Tab, want: Option<&'static str>) {
    if t.attached == want {
        return;
    }
    LISTS.with(|l| {
        let l = l.borrow();
        // SAFETY: main thread; lists are kept alive in LISTS.
        unsafe {
            if let Some(old) = t.attached.and_then(|n| l.get(n)) {
                t.ucc.removeContentRuleList(old);
            }
            if let Some(new) = want.and_then(|n| l.get(n)) {
                t.ucc.addContentRuleList(new);
            }
        }
    });
    t.attached = want;
}

/// Called once per tab right after creation, on the main thread.
/// `ucc` is the WKUserContentController pointer from `PlatformWebview::controller()`.
pub fn prepare(label: &str, ucc: *mut std::ffi::c_void, cfg: Cfg, hosts: &[&str]) {
    let mtm = MainThreadMarker::new().expect("prepare must run on the main thread");
    // SAFETY: Tauri hands us a live WKUserContentController owned by the WKWebView; we retain it.
    let ucc: Retained<WKUserContentController> = unsafe { Retained::retain(ucc.cast()) }.expect("null controller");
    if cfg.bridge {
        // SAFETY: main thread. The named world is private: the page cannot see its globals or handlers.
        unsafe {
            let world = WKContentWorld::worldWithName(&ns("spike08-bridge"), mtm);
            ucc.addScriptMessageHandler_contentWorld_name(ProtocolObject::from_ref(&*Handler::new(mtm)), &world, &ns("bridge"));
            let js = "window.webkit.messageHandlers.bridge.postMessage(JSON.stringify({loc: location.href, sawTag: typeof window.__tag}));";
            ucc.addUserScript(&script(js, WKUserScriptInjectionTime::AtDocumentEnd, Some(&world)));
        }
    }
    // Snapshot of every script that exists now (Tauri's init scripts, the bridge). Re-added after any remove.
    // SAFETY: main thread, read only.
    let base = unsafe { ucc.userScripts().to_vec() };
    let mut map = BTreeMap::new();
    if cfg.scripts == Scripts::Prefilled {
        for h in hosts {
            map.insert((*h).to_string(), format!("window.__tag={}+'|'+location.pathname+location.search;", serde_json::to_string(h).unwrap()));
        }
    }
    let mut t = Tab { ucc, base, attached: None, map, cfg };
    if cfg.scripts == Scripts::Prefilled {
        rebuild(&t);
    }
    if let Some(n) = cfg.static_list {
        set_list(&mut t, Some(n));
    }
    TABS.with(|m| m.borrow_mut().insert(label.to_string(), t));
}

/// Called from `on_navigation` (main thread, before the request starts, any frame).
pub fn on_navigation(label: &str, url: &tauri::Url) {
    let started = Instant::now();
    let Some(host) = url.host_str() else { return };
    TABS.with(|m| {
        let mut m = m.borrow_mut();
        let Some(t) = m.get_mut(label) else { return };
        if t.cfg.swap_list {
            set_list(t, (host == crate::fixture::HOST_A).then_some("block"));
        }
        if t.cfg.scripts == Scripts::Dynamic {
            let path = format!("{}{}", url.path(), url.query().map(|q| format!("?{q}")).unwrap_or_default());
            let tag = serde_json::to_string(&format!("{host}|{path}")).unwrap();
            t.map.insert(host.to_string(), format!("window.__tag={tag};"));
            rebuild(t);
        }
    });
    INSTALL_US.lock().unwrap().push(started.elapsed().as_micros());
}

/// Check b: drop every user script (Tauri's too).
pub fn remove_all_scripts(label: &str) {
    TABS.with(|m| {
        if let Some(t) = m.borrow().get(label) {
            // SAFETY: main thread.
            unsafe { t.ucc.removeAllUserScripts() };
        }
    });
}

/// Check b: put the snapshot back.
pub fn restore_base(label: &str) {
    TABS.with(|m| {
        if let Some(t) = m.borrow().get(label) {
            rebuild(t);
        }
    });
}

pub fn forget(label: &str) {
    TABS.with(|m| m.borrow_mut().remove(label));
}

/// Start compiling the lists. Results arrive later on the main thread (needs the run loop).
pub fn compile_lists(lists: &[(&'static str, String)]) {
    let mtm = MainThreadMarker::new().expect("compile must run on the main thread");
    let dir = std::env::temp_dir().join(format!("spike08-store-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    // SAFETY: main thread; creating a store at a path we own.
    let store = unsafe { WKContentRuleListStore::storeWithURL(Some(&NSURL::fileURLWithPath(&ns(&dir.to_string_lossy()))), mtm) }
        .expect("rule list store");
    for (id, json) in lists {
        let id: &'static str = id;
        let block = RcBlock::new(move |list: *mut WKContentRuleList, err: *mut NSError| {
            // SAFETY: WebKit passes either a live list or a live error (or null) on the main thread.
            unsafe {
                match Retained::retain(list) {
                    Some(l) => LISTS.with(|m| m.borrow_mut().insert(id, l)).map(drop).unwrap_or(()),
                    None => {
                        let why = Retained::retain(err).map(|e| format!("{:?}", e)).unwrap_or_default();
                        COMPILE_ERRORS.lock().unwrap().push(format!("{id}: {why}"));
                    }
                }
            }
            COMPILED.fetch_add(1, Ordering::SeqCst);
        });
        // SAFETY: strings and block are valid for the call; WebKit copies the block.
        unsafe {
            store.compileContentRuleListForIdentifier_encodedContentRuleList_completionHandler(Some(&ns(id)), Some(&ns(json)), Some(&block));
        }
    }
    STORE.with(|s| *s.borrow_mut() = Some(store));
}
