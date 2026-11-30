// Page full screen, the WebKit side (see fullscreen.rs for the rules). Two things per visible tab:
// - WebKit's own element full screen stays ON, so embedded frames (Canvas, Pearson players) keep it. The
//   script below overrides the API in the MAIN frame only, so the top page never reaches WebKit's window;
// - the page-world script pagefs.js and a script message handler "ironfs" in the PAGE world (a page
//   can reach it, unlike the private "iron" bridge). That is fine: the handler only carries the words
//   "enter" and "exit", from the main frame, and fullscreen.rs decides (active tab, real click or key).
//   A page that calls the handler itself gets nothing a page cannot already do to itself.
// Main thread only, like the rest of mac/.
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{define_class, msg_send, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_foundation::{NSObject, NSObjectProtocol, NSString};
use objc2_web_kit::{WKContentWorld, WKScriptMessage, WKScriptMessageHandler, WKUserContentController, WKUserScript, WKUserScriptInjectionTime, WKWebViewConfiguration};

const NAME: &str = "ironfs";
const JS: &str = include_str!("pagefs.js");

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and Handler has no Drop of its own (its
    // ivar, the tab label, is a plain String that objc2 drops).
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "IronFullscreenHandler"]
    #[ivars = String]
    struct Handler;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for Handler {}

    // SAFETY: the method name and signature are WKScriptMessageHandler's.
    unsafe impl WKScriptMessageHandler for Handler {
        #[unsafe(method(userContentController:didReceiveScriptMessage:))]
        fn did_receive(&self, _ucc: &WKUserContentController, msg: &WKScriptMessage) {
            // SAFETY: WebKit hands us a live message on the main thread; plain property reads.
            let (main, body) = unsafe { (msg.frameInfo().isMainFrame(), msg.body()) };
            // A short string only (the longest real message is "confirm:" and a number).
            let text = body.downcast_ref::<NSString>().filter(|s| s.length() <= 40).map(|s| s.to_string());
            if let (true, Some(t)) = (main, text) {
                crate::fullscreen::asked(self.ivars(), &t);
            }
        }
    }
);

impl Handler {
    fn new(mtm: MainThreadMarker, label: String) -> Retained<Handler> {
        let this = mtm.alloc::<Handler>().set_ivars(label);
        // SAFETY: NSObject's init on a freshly allocated object with its ivars set.
        unsafe { msg_send![super(this), init] }
    }
}

/// Add the page script and handler. Called from
/// blocker.rs `attach` for a new visible tab's configuration (its controller is brand new).
pub fn attach(config: &WKWebViewConfiguration, label: &str, mtm: MainThreadMarker) {
    // SAFETY: main thread; plain setters and object creation. WebKit throws only if the handler name
    // is already taken in that world; the controller is new, so it never is (the catch is a second guard).
    unsafe {
        let ucc = config.userContentController();
        let handler = Handler::new(mtm, label.to_string());
        let world = WKContentWorld::pageWorld(mtm);
        let name = NSString::from_str(NAME);
        let added = objc2::exception::catch(std::panic::AssertUnwindSafe(|| ucc.addScriptMessageHandler_contentWorld_name(ProtocolObject::from_ref(&*handler), &world, &name)));
        if added.is_err() {
            eprintln!("fullscreen: could not add the handler to {label}");
            return;
        }
        let script = WKUserScript::initWithSource_injectionTime_forMainFrameOnly(WKUserScript::alloc(mtm), &NSString::from_str(JS), WKUserScriptInjectionTime::AtDocumentStart, true);
        ucc.addUserScript(&script);
    }
}

/// Run `f` once, on the next `name` notification of `win` (for example NSWindowDidEnterFullScreenNotification),
/// then remove the observer. The same pattern as window.rs `observe_exit_fullscreen`. Main thread.
pub fn observe_once(win: &tauri::Window, name: &str, f: impl Fn() + 'static) {
    use objc2::runtime::{AnyClass, AnyObject};
    use std::cell::RefCell;
    use std::rc::Rc;
    let Ok(p) = win.ns_window() else { return };
    let token: Rc<RefCell<Option<Retained<AnyObject>>>> = Rc::new(RefCell::new(None));
    let t2 = token.clone();
    let block = block2::RcBlock::new(move |_n: *mut AnyObject| {
        f();
        let Some(tok) = t2.borrow_mut().take() else { return };
        // SAFETY: removing the observer with the token addObserverForName returned.
        unsafe {
            if let Some(cls) = AnyClass::get(c"NSNotificationCenter") {
                let nc: Retained<AnyObject> = msg_send![cls, defaultCenter];
                let _: () = msg_send![&*nc, removeObserver: &*tok];
            }
        }
    });
    // SAFETY: documented Foundation calls. `p` is the live NSWindow; the center copies the block.
    unsafe {
        let Some(cls) = AnyClass::get(c"NSNotificationCenter") else { return };
        let nc: Retained<AnyObject> = msg_send![cls, defaultCenter];
        let name = NSString::from_str(name);
        let nil: *const AnyObject = std::ptr::null();
        let tok: Retained<AnyObject> = msg_send![&*nc, addObserverForName: &*name, object: p as *mut AnyObject, queue: nil, usingBlock: &*block];
        *token.borrow_mut() = Some(tok);
    }
}
