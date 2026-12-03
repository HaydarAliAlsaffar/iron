// Developer comforts (QoL batch 3): View Source, the Web Inspector switch and Picture in Picture.
// All public WebKit API. Nothing here runs unless Ali picks a menu item: no page script is added.
//
// - View Source reads the page's DOM as text (`outerHTML`) in Iron's own content world, then tabs.rs
//   shows it as an escaped, script-less page (`source_page`). The text is page data: it is escaped
//   here and a Content-Security-Policy stops all scripts and loads even if the escaping had a hole.
// - The Web Inspector: `isInspectable` (macOS 13.3 and later) lets Safari's Develop menu attach to a
//   tab. It is off at every start; the View menu's Developer Tools check item turns it on for every tab.
// - Picture in Picture: `webkitSetPresentationMode` on a video, run from the menu click with
//   `callAsyncJavaScript` (that call counts as a user gesture, which PiP needs).
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool};
use objc2::{msg_send, sel};
use objc2_foundation::{MainThreadMarker, NSError, NSObjectProtocol, NSString};
use objc2_web_kit::{WKContentWorld, WKWebView};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};

static INSPECTABLE: AtomicBool = AtomicBool::new(false);

/// Is the Web Inspector switch on?
pub fn inspector_on() -> bool {
    INSPECTABLE.load(Ordering::SeqCst)
}

/// Set `isInspectable` on one view (a no-op on a macOS without it). Main thread.
pub fn set_inspectable(ptr: *mut c_void, on: bool) {
    let Some(wk) = (unsafe { ptr.cast::<WKWebView>().as_ref() }) else { return };
    if wk.respondsToSelector(sel!(setInspectable:)) {
        // SAFETY: the public property setter (a BOOL) on a live WKWebView, main thread.
        unsafe {
            let () = msg_send![wk, setInspectable: Bool::new(on)];
        }
    }
}

/// What `isInspectable` says now (None where the property does not exist). Selftest only. Main thread.
#[cfg(feature = "selftest")]
pub fn is_inspectable(ptr: *mut c_void) -> Option<bool> {
    let wk = unsafe { ptr.cast::<WKWebView>().as_ref() }?;
    wk.respondsToSelector(sel!(isInspectable)).then(|| {
        // SAFETY: the public property getter (a BOOL) on a live WKWebView, main thread.
        let b: Bool = unsafe { msg_send![wk, isInspectable] };
        b.as_bool()
    })
}

/// The switch's value. tabs.rs `set_inspector` sets it, then every view that exists; new views read `inspector_on`.
pub fn set_switch(on: bool) {
    INSPECTABLE.store(on, Ordering::SeqCst);
}

/// The page as text: its doctype and its `outerHTML`, cut at 3 million characters. The DOM as it is now
/// (scripts may have changed it), not the bytes the server sent.
const SOURCE_JS: &str = r"(function(){try{var d=document.doctype?new XMLSerializer().serializeToString(document.doctype)+'\n':'';
return (d+document.documentElement.outerHTML).slice(0,3000000);}catch(_){return '';}})()";

/// Picture in Picture for one video: leave it if one is already out; otherwise the video under the click (`X` and `Y`,
/// when the page menu asks), else the video that is playing, else the largest. Answers a word, never throws. Not in a shadow root or another frame (the view's top
/// document only).
pub const PIP_JS: &str = r"var vs=Array.prototype.slice.call(document.querySelectorAll('video'));
if(!vs.length)return 'none';
var out=vs.filter(function(v){return v.webkitPresentationMode==='picture-in-picture'})[0];
if(out){out.webkitSetPresentationMode('inline');return 'inline';}
var under=null;
if(typeof X==='number'){var st=document.elementsFromPoint(X,Y);for(var i=0;i<st.length&&!under;i++){if(String(st[i].tagName).toUpperCase()==='VIDEO')under=st[i];}}
var v=under||vs.filter(function(p){return !p.paused&&!p.ended})[0]||vs.sort(function(a,b){return b.clientWidth*b.clientHeight-a.clientWidth*a.clientHeight})[0];
if(typeof v.webkitSupportsPresentationMode!=='function'||!v.webkitSupportsPresentationMode('picture-in-picture'))return 'unsupported';
v.webkitSetPresentationMode('picture-in-picture');return 'pip';";

fn world(mtm: MainThreadMarker) -> Retained<WKContentWorld> {
    // SAFETY: main thread; a named world made on first use, the one page menu reads use (invisible to page script).
    unsafe { WKContentWorld::worldWithName(&NSString::from_str("iron-menu"), mtm) }
}

/// Read the page's source text from the view, then call `done` with it (None if the read failed or came
/// back empty). Main thread; `done` runs on the main thread too.
pub fn read_source(ptr: usize, done: impl FnOnce(Option<String>) + 'static) {
    read_with(ptr, SOURCE_JS, done)
}

/// Run `js` (one of Iron's own scripts, never page text) in the `iron-menu` world and call `done` with its string
/// answer (None if it failed or came back empty). Main thread; `done` runs on the main thread too.
pub fn read_with(ptr: usize, js: &'static str, done: impl FnOnce(Option<String>) + 'static) {
    read_in(ptr, js, true, done)
}

/// Same, but in the PAGE's own world: a private world costs about 0.7 MB on every page (memory: field-script-memory),
/// the page world about 0.06 MB. Only for a one-shot hint whose answer decides nothing but a button (the page could
/// fake the answer, never read it or reach Iron).
pub fn read_in_page(ptr: usize, js: &'static str, done: impl FnOnce(Option<String>) + 'static) {
    read_in(ptr, js, false, done)
}

fn read_in(ptr: usize, js: &'static str, private: bool, done: impl FnOnce(Option<String>) + 'static) {
    let (Some(mtm), Some(wk)) = (MainThreadMarker::new(), unsafe { (ptr as *const WKWebView).as_ref() }) else { return done(None) };
    let done = std::cell::Cell::new(Some(done));
    let block = block2::RcBlock::new(move |r: *mut AnyObject, _e: *mut NSError| {
        // SAFETY: a string result is an NSString; anything else is ignored.
        let text = unsafe { r.as_ref() }.and_then(|r| r.downcast_ref::<NSString>()).map(|s| s.to_string()).filter(|s| !s.is_empty());
        if let Some(f) = done.take() {
            f(text);
        }
    });
    // SAFETY: main thread; WebKit copies the block.
    unsafe {
        if private {
            wk.evaluateJavaScript_inFrame_inContentWorld_completionHandler(&NSString::from_str(js), None, &world(mtm), Some(&block))
        } else {
            wk.evaluateJavaScript_completionHandler(&NSString::from_str(js), Some(&block))
        }
    };
}

/// Run the PiP script in the view from a menu click (`at`: the click's place in the page, for the page menu), and call `done` with its word ("pip", "inline",
/// "none", "unsupported", or "error: ..."). `callAsyncJavaScript` is a user gesture (memory: cic-round4-facts).
/// Main thread.
pub fn pip(ptr: usize, at: Option<(f64, f64)>, done: impl FnOnce(String) + 'static) {
    let (Some(mtm), Some(wk)) = (MainThreadMarker::new(), unsafe { (ptr as *const WKWebView).as_ref() }) else { return done("error: no view".into()) };
    let done = std::cell::Cell::new(Some(done));
    let block = block2::RcBlock::new(move |r: *mut AnyObject, e: *mut NSError| {
        // SAFETY: WebKit passes a live result or null, and a live error or null.
        let word = match unsafe { e.as_ref() } {
            Some(e) => format!("error: {}", e.localizedDescription()),
            None => unsafe { r.as_ref() }.and_then(|r| r.downcast_ref::<NSString>()).map_or_else(String::new, |s| s.to_string()),
        };
        if let Some(f) = done.take() {
            f(word);
        }
    });
    // The point goes in as two numbers (never text from a page): the video under it, if any.
    let body = match at.filter(|(x, y)| x.is_finite() && y.is_finite()) {
        Some((x, y)) => format!("var X={x:.2},Y={y:.2};{PIP_JS}"),
        None => PIP_JS.to_string(),
    };
    // SAFETY: main thread; WebKit copies the string and the block. A null frame is the main frame; no arguments.
    unsafe { wk.callAsyncJavaScript_arguments_inFrame_inContentWorld_completionHandler(&NSString::from_str(&body), None, None, &world(mtm), Some(&block)) };
}

/// Show an HTML string in the view, with no base address (so no site can be its origin). Main thread.
pub fn load_text(ptr: *mut c_void, html: &str) {
    let Some(wk) = (unsafe { ptr.cast::<WKWebView>().as_ref() }) else { return };
    // SAFETY: a live WKWebView on the main thread; a nil base URL is allowed.
    let _ = unsafe { wk.loadHTMLString_baseURL(&NSString::from_str(html), None) };
}

const MAX_SHOWN: usize = 3_000_000;

/// Text made safe for an HTML body: `& < > " '` become entities, control characters (except new line and tab)
/// and bidi controls are dropped, and anything past `MAX_SHOWN` characters is cut.
pub fn escape(raw: &str) -> String {
    let bidi = |c: char| matches!(c, '\u{200e}' | '\u{200f}' | '\u{061c}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    let mut out = String::with_capacity(raw.len().min(MAX_SHOWN) + 64);
    for c in raw.chars().take(MAX_SHOWN) {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '\r' => {}
            '\n' | '\t' => out.push(c),
            c if c.is_control() || bidi(c) => {}
            c => out.push(c),
        }
    }
    out
}

/// The page that shows a source: a title naming the address, one `<pre>` with wrapping lines, and a policy
/// that allows no script, no load and no frame at all (only the inline style below).
pub fn source_page(url: &str, text: &str) -> String {
    let title: String = url.chars().take(200).collect();
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'\"><title>view-source: {}</title><style>body{{margin:0;background:#fff;color:#1b1b1b}}pre{{margin:0;padding:12px 16px;font:12px/1.5 ui-monospace,Menlo,monospace;white-space:pre-wrap;overflow-wrap:anywhere;tab-size:4}}@media(prefers-color-scheme:dark){{body{{background:#1c1c1e;color:#e6e6e6}}}}</style></head><body><pre>{}</pre></body></html>",
        escape(&title),
        escape(text)
    )
}

#[cfg(test)]
mod tests {
    use super::{escape, source_page};

    #[test]
    fn page_text_never_becomes_markup() {
        let evil = "<script>alert(1)</script><img src=x onerror=\"a('b')\">&amp;\u{202e}x\u{0}y\r\nz\t";
        let out = escape(evil);
        assert_eq!(out, "&lt;script&gt;alert(1)&lt;/script&gt;&lt;img src=x onerror=&quot;a(&#39;b&#39;)&quot;&gt;&amp;amp;xy\nz\t");
        assert!(!out.contains('<') && !out.contains('"') && !out.contains('\''));
    }

    #[test]
    fn the_page_has_a_policy_and_one_escaped_body() {
        let p = source_page("https://a.test/?q=</title><script>1</script>", "<b>hi</b>");
        assert!(p.contains("default-src 'none'"));
        assert!(p.contains("<pre>&lt;b&gt;hi&lt;/b&gt;</pre>"));
        assert_eq!(p.matches("<script").count(), 0);
        assert!(p.contains("view-source: https://a.test/?q=&lt;/title&gt;&lt;script&gt;1&lt;/script&gt;"));
    }

    #[test]
    fn long_text_is_cut() {
        assert_eq!(escape(&"a".repeat(3_100_000)).len(), 3_000_000);
    }
}
