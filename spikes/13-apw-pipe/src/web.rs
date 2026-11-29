//! Fill one login into a page in a WKWebView, like Iron's tab: a private content world, main
//! frame only, values passed as arguments (never pasted into source). No window is made and the
//! app is set to Prohibited, so there is no Dock icon and no focus change. Never submits.
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
use objc2_foundation::{NSDictionary, NSError, NSPoint, NSRect, NSSize, NSString, NSURLRequest, NSURL};
use objc2_web_kit::{WKContentWorld, WKWebView, WKWebViewConfiguration};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

const FILL_JS: &str = r#"
if (window.top !== window) return "frame";
const f = document.querySelector('form input[type="password"]');
if (!f || !f.form) return "no field";
const els = Array.from(f.form.elements);
const before = els.slice(0, els.indexOf(f)).filter((e) => e.tagName === "INPUT" && (e.type === "text" || e.type === "email"));
const name = before.length ? before[before.length - 1] : null;
const set = (el, v) => {
  el.value = v;
  el.dispatchEvent(new Event("input", { bubbles: true }));
  el.dispatchEvent(new Event("change", { bubbles: true }));
};
if (name) set(name, u);
set(f, p);
return name ? "filled username and password" : "filled password";
"#;

fn pump(ms: u64) {
    core_foundation::runloop::CFRunLoop::run_in_mode(unsafe { core_foundation::runloop::kCFRunLoopDefaultMode }, Duration::from_millis(ms), true);
}

pub fn fill(url: &str, user: &str, pass: &str) -> Result<String, String> {
    let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    unsafe {
        let config = WKWebViewConfiguration::new(mtm);
        let web = WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(800.0, 600.0)), &config);
        let u = NSURL::URLWithString(&NSString::from_str(url)).ok_or("bad url")?;
        web.loadRequest(&NSURLRequest::requestWithURL(&u));
        let t = Instant::now();
        pump(200);
        while (web.isLoading() || web.URL().is_none()) && t.elapsed() < Duration::from_secs(15) {
            pump(50);
        }
        if web.isLoading() {
            return Err("page did not load".into());
        }
        let world = WKContentWorld::worldWithName(&NSString::from_str("iron13-fill"), mtm);
        let (ku, kp) = (NSString::from_str("u"), NSString::from_str("p"));
        let (vu, vp) = (NSString::from_str(user), NSString::from_str(pass));
        let vals: [&AnyObject; 2] = [&vu, &vp];
        let args: Retained<NSDictionary<NSString, AnyObject>> = NSDictionary::from_slices(&[&*ku, &*kp], &vals);
        let done: Rc<RefCell<Option<Result<String, String>>>> = Rc::default();
        let d2 = done.clone();
        let block = RcBlock::new(move |res: *mut AnyObject, err: *mut NSError| {
            let r = if !err.is_null() {
                Err(format!("script error: {}", (*err).localizedDescription()))
            } else if let Some(s) = res.as_ref().and_then(|o| o.downcast_ref::<NSString>()) {
                Ok(s.to_string())
            } else {
                Err("no result".into())
            };
            *d2.borrow_mut() = Some(r);
        });
        web.callAsyncJavaScript_arguments_inFrame_inContentWorld_completionHandler(&NSString::from_str(FILL_JS), Some(&args), None, &world, Some(&block));
        let t = Instant::now();
        while done.borrow().is_none() && t.elapsed() < Duration::from_secs(10) {
            pump(50);
        }
        pump(1500); // let the fixture page post its hash
        let r = done.borrow_mut().take().unwrap_or(Err("fill timed out".into()));
        web.removeFromSuperview();
        r
    }
}
