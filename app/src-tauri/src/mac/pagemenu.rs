// The page's right-click menu (QoL D1). WebKit builds it and shows "Open Link in New Window". Iron
// swaps that one item for "Open Link in New Tab" and "Open Link in Background Tab". The link comes
// from WebKit itself: the new items arm a one-shot pick (tabs.rs `arm_pick`), then press the stock
// item, so WebKit asks for the new window with the real link address. No page script is involved,
// and only a click on a native menu item (Ali's own) can arm a pick.
//
// QoL 2 adds four more items, all from the same read of the click: "Copy Link Address" (next to WebKit's
// "Copy Link", which stays), "Copy Image Address" and "Open Image in New Tab" (next to Download Image), and
// "Search Google for selected text" (next to WebKit's Copy). Addresses come from the page, so
// Copy takes only http, https and mailto, and the opens take only web addresses, through
// `tabs::open_link` like a link does. The search item has a fixed title; the selection is read when it is
// chosen, and the search is refused if the page committed again since the menu opened.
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
/// WebKit's Copy item (a text selection exists). Not measured on a real menu (unlike the ones above): if it
/// is not there, the search item is simply not added.
const STOCK_COPY: &str = "WKMenuItemIdentifierCopy";
const COPY_LINK: &str = "Copy Link Address";
const COPY_IMAGE: &str = "Copy Image Address";
const OPEN_IMAGE: &str = "Open Image in New Tab";
/// The search item's title: the text is read when it is chosen, so it is not in the title.
const SEARCH_LABEL: &str = "Search Google for selected text";
const VIEW_SOURCE: &str = "View Page Source";
const TRANSLATE: &str = "Translate Page with Claude";
/// WebKit's own video item, measured on a real menu over a video (03/12/26). When it is there Iron adds nothing.
const STOCK_PIP: &str = "WKMenuItemIdentifierTogglePictureInPicture";
const PIP_TITLE: &str = "Picture in Picture";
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
            let changed = prepare(app, menu, view, event);
            #[cfg(feature = "selftest")]
            {
                SEEN.lock().unwrap_or_else(|e| e.into_inner()).push((before, changed, list(menu).into_iter().map(|x| x.0).collect()));
                match ACT.load(Ordering::SeqCst) {
                    0 => {}
                    mode => act_later(app, menu, mode),
                }
            }
            let _ = changed;
            add_dev_items(app, menu, view);
            add_video_item(app, menu, view, event);
        }
    });
}

// Where the latest Picture in Picture item was offered: (the tab's view, the click's place in the page).
// The menu `add_video_item` last served (a number, and when): a late answer for an older or closed menu does nothing.
static VIDEO_MENU: std::sync::Mutex<(u64, Option<std::time::Instant>)> = std::sync::Mutex::new((0, None));
/// How long after a menu opened its video answer may still change it.
const VIDEO_LIFE: std::time::Duration = std::time::Duration::from_millis(1000);
static PIP_AT: std::sync::Mutex<Option<(usize, f64, f64)>> = std::sync::Mutex::new(None);

/// A video under the click, looking through everything stacked there (`elementsFromPoint`, and open shadow roots).
const FIND_VIDEO_JS: &str = r"(function(x,y){var f=function(r,d){var l=r.elementsFromPoint?r.elementsFromPoint(x,y):[];for(var i=0;i<l.length;i++){var e=l[i];if(String(e.tagName).toUpperCase()==='VIDEO')return 1;if(e.shadowRoot&&d<8&&f(e.shadowRoot,d+1))return 1;}return 0};return f(document,0)+''})";

/// QoL 3: the page menu of a click on or over a video, where WebKit has no Picture in Picture item of its own (a
/// transparent layer on top of the video takes the click, so WebKit sees a plain page): ask the page whether a video
/// is under the click, and when the answer comes (long before a person can choose) put "Picture in Picture" at the
/// top of the open menu. Never waits. Main thread.
pub fn add_video_item(app: &AppHandle, menu: &NSMenu, view: usize, event: usize) {
    use objc2_app_kit::NSEvent;
    use objc2_web_kit::{WKContentWorld, WKWebView};
    let Some(mtm) = MainThreadMarker::new() else { return };
    if crate::tabs::menu_tab(app, view).is_none() || menu.itemArray().iter().any(|i| identifier(&i).as_deref() == Some(STOCK_PIP)) {
        return;
    }
    // SAFETY: both are live objects AppKit gave to willOpenMenu, read on the main thread within it.
    let (Some(wk), Some(ev)) = (unsafe { (view as *const WKWebView).as_ref() }, unsafe { (event as *const NSEvent).as_ref() }) else { return };
    let (x, y) = click_point(wk, ev);
    let held = menu.retain();
    let gen = {
        let mut v = VIDEO_MENU.lock().unwrap_or_else(|e| e.into_inner());
        *v = (v.0 + 1, Some(std::time::Instant::now()));
        v.0
    };
    let block = block2::RcBlock::new(move |r: *mut AnyObject, _e: *mut objc2_foundation::NSError| {
        // Only the newest menu, and only soon after it opened (a closed menu gets nothing and sets no point).
        let fresh = VIDEO_MENU.lock().unwrap_or_else(|e| e.into_inner());
        if fresh.0 != gen || fresh.1.is_none_or(|t| t.elapsed() > VIDEO_LIFE) {
            return;
        }
        drop(fresh);
        // SAFETY: a string result is an NSString; anything else is ignored.
        if unsafe { r.as_ref() }.and_then(|r| r.downcast_ref::<NSString>()).is_none_or(|s| s.to_string() != "1") {
            return;
        }
        let Some(mtm) = MainThreadMarker::new() else { return };
        *PIP_AT.lock().unwrap_or_else(|e| e.into_inner()) = Some((view, x, y));
        held.insertItem_atIndex(&iron_item(mtm, PIP_TITLE, sel!(pictureInPicture:), view), 0);
        held.insertItem_atIndex(&NSMenuItem::separatorItem(mtm), 1);
    });
    // SAFETY: main thread; WebKit copies the block. Iron's own named world, as `find_link` uses.
    unsafe {
        let world = WKContentWorld::worldWithName(&NSString::from_str("iron-menu"), mtm);
        wk.evaluateJavaScript_inFrame_inContentWorld_completionHandler(&NSString::from_str(&format!("{FIND_VIDEO_JS}({x:.2},{y:.2})")), None, &world, Some(&block));
    }
}

// Picture in Picture chosen from the page menu: the video under the click, if this is still the shown tab.
extern "C-unwind" fn picture_in_picture(_this: *mut AnyObject, _cmd: Sel, sender: *mut AnyObject) {
    let sender = sender as usize;
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: AppKit passes the item that was chosen.
        let (Some(item), Some(app)) = (unsafe { (sender as *const NSMenuItem).as_ref() }, APP.get()) else { return };
        let view = item.tag() as usize;
        let at = PIP_AT.lock().unwrap_or_else(|e| e.into_inner()).take().filter(|a| a.0 == view).map(|a| (a.1, a.2));
        if crate::tabs::menu_tab(app, view).is_some_and(|t| crate::tabs::active_id(app) == Some(t)) {
            if let Err(e) = crate::tabs::picture_in_picture(app, at) {
                eprintln!("pagemenu: picture in picture: {e}");
            }
        }
    });
}

/// QoL 3: "View Page Source" at the end of the page menu of an ordinary tab, below a separator. It is
/// the same for every page, so it is not part of `prepare` (which the selftest checks item by item).
/// Main thread.
pub fn add_dev_items(app: &AppHandle, menu: &NSMenu, view: usize) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    if crate::tabs::menu_tab(app, view).is_none() {
        return;
    }
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    menu.addItem(&iron_item(mtm, TRANSLATE, sel!(translatePage:), view));
    menu.addItem(&iron_item(mtm, VIEW_SOURCE, sel!(viewSource:), view));
}

/// Everything Iron does to a menu about to open for tab view `view` (`event` is the click): swap and add
/// items, read the click, add the search item. True when the menu was changed. Main thread.
/// (Also what the selftest runs on a menu it builds itself and never shows.)
pub fn prepare(app: &AppHandle, menu: &NSMenu, view: usize, event: usize) -> bool {
    let changed = customise(app, menu, view);
    let tab = crate::tabs::menu_tab(app, view);
    if changed {
        find_link(view, event);
    }
    // A text menu (WebKit's Copy is in it): a fixed-text search item. The text is read when it is chosen.
    if let (Some(tab), Some(at)) = (tab, selection_anchor(menu)) {
        if let Some(commits) = crate::tabs::commits(app, tab) {
            add_search(menu, view, at, commits);
        }
    }
    changed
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
        // E13: the pinch method goes on the same class. If it is refused the menu still works.
        if crate::mac::pinch::add_method(cls) == 0 {
            eprintln!("pagemenu: no gesture-not-handled selector found; pinch zoom is off");
        }
        added.as_bool().then_some(())
    })()
    .is_some();
    if !ok {
        eprintln!("pagemenu: willOpenMenu not added; the page menu stays WebKit's");
    }
    STATE.store(if ok { 1 } else { 2 }, Ordering::SeqCst);
    ok
}

/// The app handle `ensure_hook` was given (None before the first tab).
pub fn app() -> Option<&'static AppHandle> {
    APP.get()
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
    // Image menu (Download Image is in it): Open Image in New Tab above it, Copy Image Address below it.
    if let Some(at) = menu.itemArray().iter().position(|i| i.action() == Some(sel!(downloadImage:))) {
        menu.insertItem_atIndex(&iron_item(mtm, OPEN_IMAGE, sel!(openImage:), view), at as isize);
        menu.insertItem_atIndex(&iron_item(mtm, COPY_IMAGE, sel!(copyImageAddress:), view), at as isize + 2);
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
    menu.insertItem_atIndex(&iron_item(mtm, COPY_LINK, sel!(copyLinkAddress:), view), at as isize + 2);
    true
}

/// A new item for the page menu: Iron's target, the tab's view in the tag.
fn iron_item(mtm: MainThreadMarker, title: &str, action: Sel, view: usize) -> Retained<NSMenuItem> {
    // SAFETY: a new item with a title, an action our target answers and no key; the target is never freed.
    let it = unsafe { NSMenuItem::initWithTitle_action_keyEquivalent(mtm.alloc(), &NSString::from_str(title), Some(action), &NSString::from_str("")) };
    unsafe { it.setTarget(Some(&*target())) };
    it.setTag(view as isize);
    it
}

/// The place the search item goes: right after WebKit's Copy. None when the menu has no Copy item.
fn selection_anchor(menu: &NSMenu) -> Option<usize> {
    menu.itemArray().iter().position(|i| identifier(&i).as_deref() == Some(STOCK_COPY)).map(|at| at + 1)
}

// The page a search item was made for: (the tab's view, its page count at that time). The choice is
// refused if the page committed again since (a navigation).
static SEARCH_FOR: std::sync::Mutex<Option<(usize, u32)>> = std::sync::Mutex::new(None);

/// Add "Search Google for selected text" at `at`. The text is not known yet: it is read when chosen.
fn add_search(menu: &NSMenu, view: usize, at: usize, commits: u32) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let it = iron_item(mtm, SEARCH_LABEL, sel!(searchSelection:), view);
    *SEARCH_FOR.lock().unwrap_or_else(|e| e.into_inner()) = Some((view, commits));
    menu.insertItem_atIndex(&it, at.min(menu.numberOfItems() as usize) as isize);
}

/// The page's selected text now (never from a password field), cut to 4200 characters.
const SELECTION_JS: &str = r"(function(){var sel='';try{sel=String(getSelection()||'');var ae=document.activeElement;
if(!sel&&ae&&typeof ae.value==='string'&&ae.type!=='password'&&ae.selectionEnd>ae.selectionStart)sel=ae.value.slice(ae.selectionStart,ae.selectionEnd);}catch(_){}
return sel.slice(0,4200);})()";

/// The search item was chosen: read the selection from the same view, and open the search only if the page
/// has not committed again since the menu opened. Main thread (the answer comes back on it).
fn search_chosen(view: usize) {
    use objc2_web_kit::{WKContentWorld, WKWebView};
    let Some(mtm) = MainThreadMarker::new() else { return };
    let Some(app) = APP.get() else { return };
    let asked = SEARCH_FOR.lock().unwrap_or_else(|e| e.into_inner()).take().filter(|a| a.0 == view);
    let (Some((_, commits)), Some(tab)) = (asked, crate::tabs::menu_tab(app, view)) else { return };
    // SAFETY: the view of a live tab, found just above, on the main thread.
    let Some(wk) = (unsafe { (view as *const WKWebView).as_ref() }) else { return };
    let app = app.clone();
    let block = block2::RcBlock::new(move |r: *mut AnyObject, _e: *mut objc2_foundation::NSError| {
        // SAFETY: a string result is an NSString; anything else is ignored.
        let Some(text) = (unsafe { r.as_ref() }).and_then(|r| r.downcast_ref::<NSString>()).map(|s| s.to_string()) else { return };
        if crate::tabs::commits(&app, tab) != Some(commits) || crate::tabs::menu_tab(&app, view) != Some(tab) {
            eprintln!("pagemenu: the page changed since the menu opened; no search");
            return;
        }
        let Some(url) = search_url(&text) else { return };
        if crate::nav::is_web_url(&url) && !crate::tabs::open_link(&app, tab, &url, false) {
            eprintln!("pagemenu: the tab did not open");
        }
    });
    // SAFETY: main thread; WebKit copies the block. Iron's own named world, as `find_link` uses.
    unsafe {
        let world = WKContentWorld::worldWithName(&NSString::from_str("iron-menu"), mtm);
        wk.evaluateJavaScript_inFrame_inContentWorld_completionHandler(&NSString::from_str(SELECTION_JS), None, &world, Some(&block));
    }
}

/// Control and bidi characters out, white space to single spaces. The one cleaning for the label and the search.
pub fn clean_selection(raw: &str) -> String {
    let bidi = |c: char| matches!(c, '\u{200e}' | '\u{200f}' | '\u{061c}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    let kept: String = raw.chars().filter(|&c| c.is_whitespace() || !(c.is_control() || bidi(c))).collect();
    kept.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The search address for selected text (up to `nav::MAX_INPUT` characters, cleaned). None when nothing is left.
pub fn search_url(raw: &str) -> Option<tauri::Url> {
    let text: String = clean_selection(raw).chars().take(crate::nav::MAX_INPUT).collect();
    (!text.is_empty()).then(|| crate::nav::search(&text))
}

/// The text a page address may be copied as: http, https and mailto only (a javascript:, data: or file: address is not copied).
pub fn copy_text(url: &tauri::Url) -> Option<String> {
    matches!(url.scheme(), "http" | "https" | "mailto").then(|| url.as_str().to_string())
}

/// Put plain text on the general pasteboard.
pub fn pasteboard_set(text: &str) -> bool {
    // SAFETY: public NSPasteboard calls with live objects; nil results are false.
    unsafe {
        let Some(cls) = AnyClass::get(c"NSPasteboard") else { return false };
        let pb: Option<Retained<AnyObject>> = msg_send![cls, generalPasteboard];
        let Some(pb) = pb else { return false };
        let _: isize = msg_send![&*pb, clearContents];
        let ok: objc2::runtime::Bool = msg_send![&*pb, setString: &*NSString::from_str(text), forType: &*NSString::from_str("public.utf8-plain-text")];
        ok.as_bool()
    }
}

/// Selftest: tell the menu items that the click found these addresses (as the page script answers).
#[cfg(feature = "selftest")]
pub fn set_read_for_test(view: usize, link: Option<&str>, image: Option<&str>) {
    let (link, image) = (link.and_then(|u| tauri::Url::parse(u).ok()), image.and_then(|u| tauri::Url::parse(u).ok()));
    *LINK.lock().unwrap_or_else(|e| e.into_inner()) = Some(Read { view, link, image });
}

/// Selftest: the search item put at `at` of a menu that is never shown.
#[cfg(feature = "selftest")]
pub fn add_search_for_test(app: &AppHandle, menu: &NSMenu, view: usize, at: usize) {
    if let Some(c) = crate::tabs::menu_tab(app, view).and_then(|t| crate::tabs::commits(app, t)) {
        add_search(menu, view, at, c);
    }
}

/// Selftest: the pasteboard's plain text.
#[cfg(feature = "selftest")]
pub fn pasteboard_get() -> Option<String> {
    // SAFETY: public NSPasteboard calls with live objects; nil results are None.
    unsafe {
        let pb: Option<Retained<AnyObject>> = msg_send![AnyClass::get(c"NSPasteboard")?, generalPasteboard];
        let s: Option<Retained<NSString>> = msg_send![&*pb?, stringForType: &*NSString::from_str("public.utf8-plain-text")];
        s.map(|s| s.to_string())
    }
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

extern "C-unwind" fn copy_link_address(_this: *mut AnyObject, _cmd: Sel, sender: *mut AnyObject) {
    copy_chosen(sender as usize, false);
}

extern "C-unwind" fn copy_image_address(_this: *mut AnyObject, _cmd: Sel, sender: *mut AnyObject) {
    copy_chosen(sender as usize, true);
}

extern "C-unwind" fn open_image(_this: *mut AnyObject, _cmd: Sel, sender: *mut AnyObject) {
    web_chosen(sender as usize, true);
}

// View Page Source: only for the tab Ali is looking at (a menu can only open on that one).
extern "C-unwind" fn view_source(_this: *mut AnyObject, _cmd: Sel, sender: *mut AnyObject) {
    let sender = sender as usize;
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: AppKit passes the item that was chosen.
        let (Some(item), Some(app)) = (unsafe { (sender as *const NSMenuItem).as_ref() }, APP.get()) else { return };
        if crate::tabs::menu_tab(app, item.tag() as usize).is_some_and(|t| crate::tabs::active_id(app) == Some(t)) {
            if let Err(e) = crate::tabs::view_source(app) {
                eprintln!("pagemenu: view source: {e}");
            }
        }
    });
}

// Translate Page with Claude (E6): the same as View > Translate Page, for the tab Ali is looking at.
extern "C-unwind" fn translate_page(_this: *mut AnyObject, _cmd: Sel, sender: *mut AnyObject) {
    let sender = sender as usize;
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: AppKit passes the item that was chosen.
        let (Some(item), Some(app)) = (unsafe { (sender as *const NSMenuItem).as_ref() }, APP.get()) else { return };
        if crate::tabs::menu_tab(app, item.tag() as usize).is_some_and(|t| crate::tabs::active_id(app) == Some(t)) {
            if let Err(e) = crate::menu::run(app, crate::menu::TRANSLATE_PAGE) {
                eprintln!("pagemenu: translate: {e}");
            }
        }
    });
}

extern "C-unwind" fn search_selection(_this: *mut AnyObject, _cmd: Sel, sender: *mut AnyObject) {
    let sender = sender as usize;
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: AppKit passes the item that was chosen.
        if let Some(item) = unsafe { (sender as *const NSMenuItem).as_ref() } {
            search_chosen(item.tag() as usize);
        }
    });
}

// The read under the click for the item's view, once (None if the menu's read is for another view or gone).
fn take_read(view: usize) -> Option<Read> {
    LINK.lock().unwrap_or_else(|e| e.into_inner()).take().filter(|r| r.view == view)
}

// Copy Link Address / Copy Image Address: the address read under his click, only if it is a kind that may be copied.
fn copy_chosen(sender: usize, image: bool) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: AppKit passes the item that was chosen.
        let Some(item) = (unsafe { (sender as *const NSMenuItem).as_ref() }) else { return };
        let Some(read) = take_read(item.tag() as usize) else { return };
        let Some(text) = (if image { read.image } else { read.link }).as_ref().and_then(copy_text) else {
            eprintln!("pagemenu: that address is not one that may be copied");
            return;
        };
        if pasteboard_set(&text) {
            #[cfg(feature = "selftest")]
            COPIES.fetch_add(1, Ordering::SeqCst);
        }
    });
}

// Open Image in New Tab: the image address read under the click, only a web address, in a new tab
// next to this one, the way a link does it.
fn web_chosen(sender: usize, _image: bool) {
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: AppKit passes the item that was chosen.
        let Some(item) = (unsafe { (sender as *const NSMenuItem).as_ref() }) else { return };
        let view = item.tag() as usize;
        let Some(url) = take_read(view).and_then(|r| r.image).filter(crate::nav::is_web_url) else {
            eprintln!("pagemenu: no web address to open");
            return;
        };
        let Some(app) = APP.get() else { return };
        let Some(tab) = crate::tabs::menu_tab(app, view) else { return };
        if !crate::tabs::open_link(app, tab, &url, false) {
            eprintln!("pagemenu: the tab did not open");
        }
    });
}

/// Selftest: copy items that put text on the pasteboard.
#[cfg(feature = "selftest")]
pub static COPIES: AtomicUsize = AtomicUsize::new(0);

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

/// The click's place in the page (CSS pixels from its top left), from the event given to `willOpenMenu`.
fn click_point(wk: &objc2_web_kit::WKWebView, ev: &objc2_app_kit::NSEvent) -> (f64, f64) {
    let p = wk.convertPoint_fromView(ev.locationInWindow(), None);
    let y = if wk.isFlipped() { p.y } else { wk.bounds().size.height - p.y };
    // SAFETY: a plain property read (macOS 11 and later; 1 if it is missing).
    let zoom: f64 = if wk.respondsToSelector(sel!(pageZoom)) { unsafe { msg_send![wk, pageZoom] } } else { 1.0 };
    let zoom = if zoom > 0.0 { zoom } else { 1.0 };
    (p.x / zoom, y / zoom)
}

/// Ask the page which link is under the click, with the public `evaluateJavaScript` in Iron's own
/// named content world (page script cannot see or change that world). `elementFromPoint` runs in the
/// top frame only, so a link inside a frame is never found: its menu choice then does nothing.
/// `view` and `event` are the addresses given to `willOpenMenu`. Main thread.
fn find_link(view: usize, event: usize) -> Option<u64> {
    use objc2_app_kit::NSEvent;
    use objc2_web_kit::{WKContentWorld, WKWebView};
    let mtm = MainThreadMarker::new()?;
    // SAFETY: both are live objects AppKit gave to willOpenMenu, read on the main thread within it.
    let (wk, ev) = (unsafe { (view as *const WKWebView).as_ref() }?, unsafe { (event as *const NSEvent).as_ref() }?);
    let n = MENUS.fetch_add(1, Ordering::SeqCst) + 1;
    *LINK.lock().unwrap_or_else(|e| e.into_inner()) = None;
    let (x, y) = click_point(wk, ev);
    let js = format!("{FIND_LINK_JS}({x:.2},{y:.2})");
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
    Some(n)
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
            b.add_method(sel!(copyLinkAddress:), copy_link_address as extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject));
            b.add_method(sel!(copyImageAddress:), copy_image_address as extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject));
            b.add_method(sel!(openImage:), open_image as extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject));
            b.add_method(sel!(pictureInPicture:), picture_in_picture as extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject));
            b.add_method(sel!(translatePage:), translate_page as extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject));
            b.add_method(sel!(viewSource:), view_source as extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject));
            b.add_method(sel!(searchSelection:), search_selection as extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject));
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
                6 => *LATE.lock().unwrap_or_else(|e| e.into_inner()) = list(&m),
                _ => {}
            }
            m.cancelTracking();
        });
    });
}

/// Selftest: the titles of the menu 600 ms after it opened, when mode 6 ran (the items that came with a late answer).
#[cfg(feature = "selftest")]
pub static LATE: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());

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
