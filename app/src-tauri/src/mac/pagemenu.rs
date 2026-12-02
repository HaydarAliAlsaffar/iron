// The page's right-click menu (QoL D1). WebKit builds it and shows "Open Link in New Window". Iron
// swaps that one item for "Open Link in New Tab" and "Open Link in Background Tab". The link comes
// from WebKit itself: the new items arm a one-shot pick (tabs.rs `arm_pick`), then press the stock
// item, so WebKit asks for the new window with the real link address. No page script is involved,
// and only a click on a native menu item (Ali's own) can arm a pick.
//
// The download items ("Download Linked File", "Download Image", QoL D2) do nothing in a plain WKWebView,
// so Iron swaps each for its own item with the same title. Choosing it starts a download of the exact
// link or image address read at menu time (`find_link`), in that tab, through downloads.rs (staging,
// the Save panel, quarantine), counted as Ali's choice for that one WebKit download (mac/dlctl.rs).
//
// `willOpenMenu:withEvent:` is public NSView API. Like mac/popup.rs, the method is added at run time
// to wry's view class (an override of NSView's, calling the one it replaces first). The stock item
// is found by its identifier string, which WebKit does not document (listed in DECISIONS). If the
// item is not there, the menu stays as WebKit made it.
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, ClassBuilder, Imp, Sel};
use objc2::{msg_send, sel, ClassType};
#[cfg(feature = "selftest")]
use objc2::Message;
use objc2_app_kit::{NSApplication, NSMenu, NSMenuItem};
use objc2_foundation::{MainThreadMarker, NSObject, NSObjectProtocol, NSString};
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::OnceLock;
use tauri::AppHandle;

/// WebKit's identifier of the stock item (read from a real menu, see SPIKES 21).
const STOCK: &str = "WKMenuItemIdentifierOpenLinkInNewWindow";
/// WebKit's download items (read from a real menu, see SPIKES 22).
const STOCK_DL_LINK: &str = "WKMenuItemIdentifierDownloadLinkedFile";
const STOCK_DL_IMAGE: &str = "WKMenuItemIdentifierDownloadImage";
const NEW_TAB: &str = "Open Link in New Tab";
const BACKGROUND: &str = "Open Link in Background Tab";
// wry 0.57.3 names its view class after the module path and version (as mac/popup.rs relies on).
// A different name means a wry change: nothing is added and the menu stays WebKit's.
const CLASS_PREFIX: &str = "wry::wkwebview::class::wry_web_view::WryWebView";

// 0 not tried, 1 added, 2 refused.
static STATE: AtomicU8 = AtomicU8::new(0);
static APP: OnceLock<AppHandle> = OnceLock::new();
// The method this one replaced (the superclass's), as an address. Never 0 once STATE is 1.
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
// The one object the new items point at (menu items hold their target weakly, so it is kept for good).
static TARGET: OnceLock<usize> = OnceLock::new();

type WillOpen = extern "C-unwind" fn(&AnyObject, Sel, *mut AnyObject, *mut AnyObject);

extern "C-unwind" fn will_open_menu(this: &AnyObject, cmd: Sel, menu: *mut AnyObject, event: *mut AnyObject) {
    // SAFETY: ORIGINAL is the address of the superclass's implementation with this very signature.
    let orig: WillOpen = unsafe { std::mem::transmute(ORIGINAL.load(Ordering::SeqCst)) };
    orig(this, cmd, menu, event);
    // Never unwind into AppKit.
    let view = this as *const AnyObject as usize;
    let menu = menu as usize;
    let event = event as usize;
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: AppKit passes a live NSMenu for the length of this call.
        if let (Some(app), Some(menu)) = (APP.get(), unsafe { (menu as *const NSMenu).as_ref() }) {
            #[cfg(feature = "selftest")]
            let before = list(menu);
            let changed = customise(app, menu, view);
            if changed {
                // SAFETY: AppKit passes a live event; it is only read here.
                find_link(view, event as usize);
            }
            #[cfg(feature = "selftest")]
            {
                SEEN.lock().unwrap_or_else(|e| e.into_inner()).push((before, changed, list(menu).into_iter().map(|x| x.0).collect()));
                match ACT.load(Ordering::SeqCst) {
                    0 => {}
                    mode => act_later(app, menu, mode),
                }
            }
            let _ = changed;
        }
    });
}

/// Add the override to the class of `view` (a tab's WKWebView that wry built). Once; true when it is in.
/// Main thread.
pub fn ensure_hook(app: &AppHandle, view: *mut AnyObject) -> bool {
    match STATE.load(Ordering::SeqCst) {
        1 => return true,
        2 => return false,
        _ => {}
    }
    APP.get_or_init(|| app.clone());
    let ok = (|| {
        // SAFETY: `view` is a live object wry built, on the main thread.
        let mut cls: &AnyClass = unsafe { view.as_ref() }?.class();
        // WebKit observes its views with KVO, which swaps in a subclass of wry's class: use wry's own.
        while cls.name().to_str().ok()?.contains("NSKVONotifying_") {
            cls = cls.superclass()?;
        }
        let sup = cls.superclass()?;
        let cmd = sel!(willOpenMenu:withEvent:);
        if !cls.name().to_str().ok()?.starts_with(CLASS_PREFIX) || !sup.responds_to(cmd) {
            return None;
        }
        let orig: Imp = sup.instance_method(cmd)?.implementation();
        ORIGINAL.store(orig as usize, Ordering::SeqCst);
        let imp: Imp = unsafe { std::mem::transmute(will_open_menu as WillOpen) };
        // SAFETY: "v@:@@" is void (self, _cmd, NSMenu *, NSEvent *). class_addMethod says NO when the
        // class already has the method itself, so wry's own methods are never replaced.
        let added = unsafe { objc2::ffi::class_addMethod(cls as *const AnyClass as *mut AnyClass, cmd, imp, c"v@:@@".as_ptr()) };
        added.as_bool().then_some(())
    })()
    .is_some();
    if !ok {
        eprintln!("pagemenu: willOpenMenu not added; the page menu stays WebKit's");
    }
    STATE.store(if ok { 1 } else { 2 }, Ordering::SeqCst);
    ok
}

fn identifier(item: &NSMenuItem) -> Option<String> {
    // SAFETY: NSUserInterfaceItemIdentification's getter: an NSString or nil.
    let id: Option<Retained<NSString>> = unsafe { msg_send![item, identifier] };
    id.map(|s| s.to_string())
}

/// Swap the stock items in `menu` (shown for the tab view `view`) for Iron's. False when the view is
/// not an ordinary tab, or the menu has none of them (nothing is touched then).
pub fn customise(app: &AppHandle, menu: &NSMenu, view: usize) -> bool {
    let Some(mtm) = MainThreadMarker::new() else { return false };
    if crate::tabs::menu_tab(app, view).is_none() {
        return false;
    }
    let mut changed = false;
    // The download items: the same title, Iron's action.
    for (id, action) in [(STOCK_DL_LINK, sel!(downloadLinked:)), (STOCK_DL_IMAGE, sel!(downloadImage:))] {
        let items = menu.itemArray();
        let Some(at) = items.iter().position(|i| identifier(&i).as_deref() == Some(id)) else { continue };
        let title = items.objectAtIndex(at).title();
        // SAFETY: a new item with a title, an action our target answers and no key.
        let it = unsafe { NSMenuItem::initWithTitle_action_keyEquivalent(mtm.alloc(), &title, Some(action), &NSString::from_str("")) };
        // SAFETY: the target is never freed.
        unsafe { it.setTarget(Some(&*target())) };
        it.setTag(view as isize);
        menu.removeItemAtIndex(at as isize);
        menu.insertItem_atIndex(&it, at as isize);
        changed = true;
    }
    let items = menu.itemArray();
    let Some(at) = items.iter().position(|i| identifier(&i).as_deref() == Some(STOCK)) else { return changed };
    let stock = items.objectAtIndex(at);
    let target = target();
    let make = |title: &str, action: Sel| {
        // SAFETY: a new item, with a title, an action our target answers and no key.
        let it = unsafe { NSMenuItem::initWithTitle_action_keyEquivalent(mtm.alloc(), &NSString::from_str(title), Some(action), &NSString::from_str("")) };
        // SAFETY: the target is never freed; the stock item (kept alive here) and the view's address ride along.
        unsafe {
            it.setTarget(Some(&*target));
            it.setRepresentedObject(Some(&*stock));
        }
        it.setTag(view as isize);
        it
    };
    let (tab, background) = (make(NEW_TAB, sel!(openInNewTab:)), make(BACKGROUND, sel!(openInBackgroundTab:)));
    menu.removeItemAtIndex(at as isize);
    menu.insertItem_atIndex(&tab, at as isize);
    menu.insertItem_atIndex(&background, at as isize + 1);
    true
}

extern "C-unwind" fn open_in_new_tab(_this: *mut AnyObject, _cmd: Sel, sender: *mut AnyObject) {
    chosen(sender as usize, false);
}

extern "C-unwind" fn open_in_background_tab(_this: *mut AnyObject, _cmd: Sel, sender: *mut AnyObject) {
    chosen(sender as usize, true);
}

extern "C-unwind" fn download_linked(_this: *mut AnyObject, _cmd: Sel, sender: *mut AnyObject) {
    download_chosen(sender as usize, false);
}

extern "C-unwind" fn download_image(_this: *mut AnyObject, _cmd: Sel, sender: *mut AnyObject) {
    download_chosen(sender as usize, true);
}

// Ali picked a download item: download the link (or image) read under his click, in that tab, once.
fn download_chosen(sender: usize, image: bool) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: AppKit passes the item that was chosen.
        let Some(item) = (unsafe { (sender as *const NSMenuItem).as_ref() }) else { return };
        let view = item.tag() as usize;
        let read = LINK.lock().unwrap_or_else(|e| e.into_inner()).take().filter(|r| r.view == view);
        let Some(read) = read else {
            eprintln!("pagemenu: no address read under the click yet; nothing downloads");
            return;
        };
        let Some(url) = (if image { read.image } else { read.link }) else { return };
        let Some(app) = APP.get() else { return };
        let Some(tab) = crate::tabs::menu_tab(app, view) else { return };
        if !crate::mac::dlctl::start(app, view, &url, tab, None) {
            eprintln!("pagemenu: the download could not start");
            return;
        }
        #[cfg(feature = "selftest")]
        DOWNLOAD_STARTS.fetch_add(1, Ordering::SeqCst);
    });
}

/// Selftest: download items that started a download.
#[cfg(feature = "selftest")]
pub static DOWNLOAD_STARTS: AtomicUsize = AtomicUsize::new(0);

// Ali picked one of the two items: arm the pick, then press the stock item the way the menu would.
fn chosen(sender: usize, background: bool) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: AppKit passes the item that was chosen.
        let Some(item) = (unsafe { (sender as *const NSMenuItem).as_ref() }) else { return };
        let stock: Option<Retained<AnyObject>> = item.representedObject();
        let Some(stock) = stock.and_then(|s| s.downcast::<NSMenuItem>().ok()) else { return };
        let (Some(action), Some(mtm)) = (stock.action(), MainThreadMarker::new()) else { return };
        // The link under the click, read at menu time (`find_link`); none (a frame, no link yet) means no pick.
        let view = item.tag() as usize;
        let read = LINK.lock().unwrap_or_else(|e| e.into_inner()).take().filter(|r| r.view == view);
        let Some(link) = read.and_then(|r| r.link) else { return };
        if !crate::tabs::pick_control(if background { "nobg" } else { "nofg" }) {
            crate::tabs::arm_pick(view, background, link);
        }
        // SAFETY: the stock item's own action and target, sent the way AppKit sends a menu choice.
        let sent = unsafe { NSApplication::sharedApplication(mtm).sendAction_to_from(action, stock.target().as_deref(), Some(&stock)) };
        if !sent {
            crate::tabs::disarm_pick();
        }
    });
}

// The link and image under the latest menu's click, and the view they are for. Filled by `find_link`
// when the script answers, which is long before a person can choose.
struct Read {
    view: usize,
    link: Option<tauri::Url>,
    image: Option<tauri::Url>,
}
static LINK: std::sync::Mutex<Option<Read>> = std::sync::Mutex::new(None);
static MENUS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The read under the click: the link's address, a line break, then the image's (a parsed address
/// never holds a raw line break). It fails closed (both empty) when the click is not plainly on this
/// document's own content, since an outer link is then not what WebKit hit:
/// - open shadow roots are walked down to the deepest element under the click;
/// - that element is a frame, object or embed (another document);
/// - or it could hold a closed shadow root (a custom element, or one of the elements that allow
///   `attachShadow`) and none of its own text is drawn at that point: a closed root draws over its light
///   content, and this world cannot see inside it. An empty box of that kind inside a link reads nothing too.
/// The link and image are then looked up from that element outward, crossing open shadow roots.
const FIND_LINK_JS: &str = r"(function(x,y){
var T=function(n){return String(n&&n.tagName||'').toUpperCase()};
var e=document.elementFromPoint(x,y);
for(var k=0;e&&e.shadowRoot&&k<32;k++){var f=e.shadowRoot.elementFromPoint(x,y);if(!f||f===e)break;e=f;}
if(!e)return '\n';
var t=T(e);
if(/^(IFRAME|FRAME|OBJECT|EMBED)$/.test(t))return '\n';
if(!e.shadowRoot&&(t.indexOf('-')>=0||/^(ARTICLE|ASIDE|BLOCKQUOTE|DIV|FOOTER|H[1-6]|HEADER|MAIN|NAV|P|SECTION|SPAN)$/.test(t))){
var hit=false,c=e.childNodes;
for(var i=0;i<c.length&&!hit;i++){if(c[i].nodeType!==3)continue;var g=document.createRange();g.selectNodeContents(c[i]);var r=g.getClientRects();
for(var j=0;j<r.length;j++){var q=r[j];if(x>=q.left&&x<=q.right&&y>=q.top&&y<=q.bottom){hit=true;break;}}}
if(!hit)return '\n';}
var up=function(n,s){for(var m=0;n&&m<32;m++){var a=n.closest?n.closest(s):null;if(a)return a;var h=n.getRootNode?n.getRootNode():null;n=h&&h.host;}return null};
var s=function(v){return typeof v==='string'?v:''};
var a=up(e,'a[href]'),im=up(e,'img');
return s(a&&a.href)+'\n'+s(im&&(im.currentSrc||im.src));})";

/// Ask the page which link is under the click, with the public `evaluateJavaScript` in Iron's own
/// named content world (page script cannot see or change that world). `elementFromPoint` runs in the
/// top frame only, so a link inside a frame is never found: its menu choice then does nothing.
/// `view` and `event` are the addresses given to `willOpenMenu`. Main thread.
fn find_link(view: usize, event: usize) {
    use objc2_app_kit::NSEvent;
    use objc2_web_kit::{WKContentWorld, WKWebView};
    let Some(mtm) = MainThreadMarker::new() else { return };
    // SAFETY: both are live objects AppKit gave to willOpenMenu, read on the main thread within it.
    let (Some(wk), Some(ev)) = (unsafe { (view as *const WKWebView).as_ref() }, unsafe { (event as *const NSEvent).as_ref() }) else { return };
    let n = MENUS.fetch_add(1, Ordering::SeqCst) + 1;
    *LINK.lock().unwrap_or_else(|e| e.into_inner()) = None;
    let p = wk.convertPoint_fromView(ev.locationInWindow(), None);
    let y = if wk.isFlipped() { p.y } else { wk.bounds().size.height - p.y };
    // SAFETY: a plain property read (macOS 11 and later; 1 if it is missing).
    let zoom: f64 = if wk.respondsToSelector(sel!(pageZoom)) { unsafe { msg_send![wk, pageZoom] } } else { 1.0 };
    let zoom = if zoom > 0.0 { zoom } else { 1.0 };
    let js = format!("{FIND_LINK_JS}({:.2},{:.2})", p.x / zoom, y / zoom);
    let block = block2::RcBlock::new(move |r: *mut AnyObject, _e: *mut objc2_foundation::NSError| {
        // SAFETY: a string result is an NSString; anything else is ignored.
        let Some(s) = (unsafe { r.as_ref() }).and_then(|r| r.downcast_ref::<NSString>()) else { return };
        let s = s.to_string();
        let (link, image) = s.split_once('\n').unwrap_or((&s, ""));
        let (link, image) = (tauri::Url::parse(link).ok(), tauri::Url::parse(image).ok());
        if MENUS.load(Ordering::SeqCst) == n && (link.is_some() || image.is_some()) {
            *LINK.lock().unwrap_or_else(|e| e.into_inner()) = Some(Read { view, link, image });
        }
    });
    // SAFETY: main thread; WebKit copies the block. The world is created on first use (named, ours alone).
    unsafe {
        let world = WKContentWorld::worldWithName(&NSString::from_str("iron-menu"), mtm);
        wk.evaluateJavaScript_inFrame_inContentWorld_completionHandler(&NSString::from_str(&js), None, &world, Some(&block));
    }
}

fn target() -> Retained<AnyObject> {
    let p = *TARGET.get_or_init(|| {
        let mut b = ClassBuilder::new(c"IronPageMenuTarget", NSObject::class()).expect("class name is free");
        // SAFETY: both methods are "v@:@" (void, self, _cmd, sender), as the functions are.
        unsafe {
            b.add_method(sel!(openInNewTab:), open_in_new_tab as extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject));
            b.add_method(sel!(openInBackgroundTab:), open_in_background_tab as extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject));
            b.add_method(sel!(downloadLinked:), download_linked as extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject));
            b.add_method(sel!(downloadImage:), download_image as extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject));
        }
        let cls = b.register();
        // SAFETY: a plain NSObject subclass; the one instance is leaked on purpose.
        let obj: Retained<AnyObject> = unsafe { msg_send![cls, new] };
        Retained::into_raw(obj) as usize
    });
    // SAFETY: the pointer came from `into_raw` above and is never released.
    unsafe { Retained::retain(p as *mut AnyObject) }.expect("target exists")
}

/// The titles of the two new items, for the selftest.
#[cfg(feature = "selftest")]
pub const TITLES: [&str; 2] = [NEW_TAB, BACKGROUND];

/// Selftest: what each real menu held when it was about to open: (title, identifier) of every item,
/// before and after `customise`, and whether it changed the menu.
#[cfg(feature = "selftest")]
pub static SEEN: std::sync::Mutex<Vec<(Vec<(String, String)>, bool, Vec<String>)>> = std::sync::Mutex::new(Vec::new());

#[cfg(feature = "selftest")]
fn list(menu: &NSMenu) -> Vec<(String, String)> {
    menu.itemArray().iter().map(|i| (i.title().to_string(), identifier(&i).unwrap_or_default())).collect()
}

/// Selftest: what to do 600 ms after a real menu opens (a hidden run has nobody to click):
/// 0 nothing, 1 close it, 2 choose "Open Link in New Tab", 3 choose "Open Link in Background Tab",
/// 4 choose Iron's "Download Linked File", 5 its "Download Image"
/// (the item's own action, as AppKit sends it), then close it.
#[cfg(feature = "selftest")]
pub static ACT: AtomicU8 = AtomicU8::new(0);

#[cfg(feature = "selftest")]
fn act_later(app: &AppHandle, menu: &NSMenu, mode: u8) {
    struct Held(Retained<NSMenu>);
    // SAFETY: only touched on the main thread (run_on_main_thread).
    unsafe impl Send for Held {}
    let held = Held(menu.retain());
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(600));
        let _ = app.run_on_main_thread(move || {
            let held = held; // the whole struct (closures capture fields one by one)
            let m = held.0;
            match mode {
                2 | 3 => {
                    press(&m, TITLES[usize::from(mode - 2)]);
                }
                4 | 5 => {
                    press_action(&m, if mode == 4 { sel!(downloadLinked:) } else { sel!(downloadImage:) });
                }
                _ => {}
            }
            m.cancelTracking();
        });
    });
}

/// Selftest: send the item whose action is `action` (Iron's download items keep WebKit's titles).
#[cfg(feature = "selftest")]
fn press_action(menu: &NSMenu, action: Sel) -> bool {
    let Some(mtm) = MainThreadMarker::new() else { return false };
    let items = menu.itemArray();
    let Some(it) = items.iter().find(|i| i.action() == Some(action)) else { return false };
    // SAFETY: the item's own action and target.
    unsafe { NSApplication::sharedApplication(mtm).sendAction_to_from(action, it.target().as_deref(), Some(&it)) }
}

/// Selftest: send the action of the item titled `title`, the way AppKit does when it is chosen. Main thread.
#[cfg(feature = "selftest")]
pub fn press(menu: &NSMenu, title: &str) -> bool {
    let Some(mtm) = MainThreadMarker::new() else { return false };
    let items = menu.itemArray();
    let Some(it) = items.iter().find(|i| i.title().to_string() == title) else { return false };
    let Some(action) = it.action() else { return false };
    // SAFETY: the item's own action and target.
    unsafe { NSApplication::sharedApplication(mtm).sendAction_to_from(action, it.target().as_deref(), Some(&it)) }
}
