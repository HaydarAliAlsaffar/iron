// IRON_ONLY_READER: Reader mode (reader.rs, tabs.rs reader_toggle and reader_leave, menu.rs, mac.rs Esc).
// Hidden: no window shown. The fixture article and a non-article page are the selftest's own.
use super::*;
use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType, NSView};
use objc2_foundation::NSString;

impl Run {
    pub(super) fn reader_group(&mut self) {
        let r = self.reader_button();
        self.report("reader: an article page gets the Reader button (once loaded), a page with no article text does not", r);
        let r = self.reader_view();
        self.report("reader: View > Reader opens a tab after the page with the title, byline, headings, paragraphs and list; no script, frame, form, event handler, javascript: or data: address; Escape and the menu go back", r);
        // The Reader's notices go to the selftest's list, never to a real alert.
        let shown = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let (tx, _rx) = std::sync::mpsc::channel();
        *crate::brave::TEST.lock().unwrap() = Some(crate::brave::TestHooks { root: std::env::temp_dir(), password: vec![], answers: Default::default(), pick: None, shown: shown.clone(), done: tx });
        let r = self.reader_refuse(&shown);
        self.report("reader: View > Reader on a page with no article opens nothing and tells Ali", r);
        let r = self.reader_huge(&shown);
        self.report("reader: one paragraph of 20 MB answers fast, its text cut or refused, and Iron stays responsive", r);
        *crate::brave::TEST.lock().unwrap() = None;
        println!("NEEDS ALI Open a news article, a blog post and a Wikipedia article: the book button shows in the address bar, View > Reader (Cmd+Alt+R) shows a clean page, Esc or the button goes back to the page. Home, a search page and the settings pages show no button.");
    }

    fn reader_state(&self, id: u32) -> Option<u8> {
        tabs::snapshot(&self.app).tabs.iter().find(|t| t.id == id).map(|t| t.reader)
    }

    fn reader_button(&self) -> Result<String, String> {
        let a = self.basics_tab("rd1", "/readerart")?;
        let b = self.basics_tab("rd2", "/readernot")?;
        let r = (|| {
            if !wait(|| self.reader_state(a) == Some(1)) {
                return Err(format!("the article page has no button (state {:?})", self.reader_state(a)));
            }
            sleep(Duration::from_millis(1200));
            if self.reader_state(b) != Some(0) {
                return Err(format!("the non-article page has state {:?}", self.reader_state(b)));
            }
            // The chrome draws the button for the shown tab only when it is an article.
            tabs::switch(&self.app, a)?;
            if !wait(|| self.reader_chrome_button() == "y") {
                return Err("the chrome shows no Reader button on the article".into());
            }
            tabs::switch(&self.app, b)?;
            if !wait(|| self.reader_chrome_button() == "n") {
                return Err("the chrome shows a Reader button on the page with no article".into());
            }
            tabs::switch(&self.app, a)?;
            // A new page ends it.
            tabs::navigate(&self.app, a, Url::parse(&self.fx.url("127.0.0.1", "/readernot?n=rd1b")).unwrap())?;
            if !wait(|| self.reader_state(a) == Some(0) && tabs::snapshot(&self.app).tabs.iter().any(|t| t.id == a && t.loaded && t.url.contains("rd1b"))) {
                return Err("the button stayed after the page changed".into());
            }
            Ok("the article showed the button, the short page and the page after a navigation did not".to_string())
        })();
        let _ = tabs::close(&self.app, a);
        let _ = tabs::close(&self.app, b);
        r
    }

    /// "y" if the chrome has the Reader button now, "n" if not.
    fn reader_chrome_button(&self) -> String {
        self.chrome_read("document.querySelector('.ib.reader') ? 'y' : 'n'").unwrap_or_default()
    }

    fn reader_esc(&self, id: u32) -> Result<(), String> {
        let w = self.app.get_webview(&format!("tab-{id}")).ok_or("no view")?;
        w.with_webview(move |pw| {
            let Some(view) = (unsafe { pw.inner().cast::<NSView>().as_ref() }) else { return };
            let Some(win) = view.window() else { return };
            win.makeFirstResponder(Some(view));
            let s = NSString::from_str("\u{1b}");
            let Some(e) = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(NSEventType::KeyDown, objc2_foundation::NSPoint::new(0.0, 0.0), NSEventModifierFlags::empty(), 0.0, win.windowNumber(), None, &s, &s, false, 53) else { return };
            // The real monitor: true means it passed the key on, so the reader did not take it.
            if crate::mac::test_monitor(&e) {
                eprintln!("reader selftest: the monitor passed Escape on");
            }
        })
        .map_err(|e| e.to_string())
    }

    fn reader_view(&self) -> Result<String, String> {
        let a = self.basics_tab("rd3", "/readerart")?;
        let r = (|| {
            tabs::switch(&self.app, a)?;
            if !wait(|| self.reader_state(a) == Some(1)) {
                return Err("no Reader button on the article".into());
            }
            let enter = |what: &str| -> Result<u32, String> {
                let before: Vec<u32> = tabs::snapshot(&self.app).tabs.iter().map(|t| t.id).collect();
                crate::menu::run(&self.app, "reader")?;
                let new = self.qol3_new_after(a, &before).map_err(|e| format!("{what}: {e}"))?;
                if !wait(|| self.reader_state(new) == Some(2) && tabs::snapshot(&self.app).tabs.iter().any(|t| t.id == new && t.loaded && t.title == "Reader Fixture Title")) {
                    return Err(format!("{what}: the reader tab is not ready: {:?}", tabs::snapshot(&self.app).tabs.iter().find(|t| t.id == new).map(|t| (t.title.clone(), t.reader))));
                }
                Ok(new)
            };
            let new = enter("first")?;
            if !wait(|| tabs::snapshot(&self.app).active == Some(new)) {
                return Err("the reader tab did not become active".into());
            }
            let read = r#"JSON.stringify({
  title: document.title, h1: (document.querySelector('h1')||{}).textContent, text: document.body.innerText,
  bad: document.querySelectorAll('script,iframe,form,input,object,embed,nav,footer,svg').length,
  attrs: Array.from(new Set(Array.from(document.querySelectorAll('body *')).flatMap(function(e){return Array.from(e.attributes).map(function(a){return a.name})}))).sort(),
  hrefs: Array.from(document.querySelectorAll('[href]')).map(function(e){return e.getAttribute('href')}),
  srcs: Array.from(document.querySelectorAll('[src]')).map(function(e){return e.getAttribute('src')}),
  ps: document.querySelectorAll('p').length, h2: document.querySelectorAll('h2').length, li: document.querySelectorAll('li').length,
  q: document.querySelectorAll('blockquote').length, pre: document.querySelectorAll('pre').length,
  csp: (document.querySelector('meta[http-equiv]')||{}).content||''})"#;
            let v: serde_json::Value = serde_json::from_str(&self.private_eval(&format!("tab-{new}"), read)?).map_err(|e| e.to_string())?;
            let text = v["text"].as_str().unwrap_or("");
            for want in ["Reader Fixture Title", "By Ada Tester", "Second heading", "First paragraph", "Third paragraph", "list two", "a quote in the article", "code <x> line", "<script>document.title='pwn'</script>", "<img src=x onerror=alert(1)>"] {
                if !text.contains(want) {
                    return Err(format!("the reader lacks {want:?}: {text:?}"));
                }
            }
            for gone in ["Menu menu menu", "footer text"] {
                if text.contains(gone) {
                    return Err(format!("the reader kept page chrome {gone:?}"));
                }
            }
            if v["bad"] != 0 || v["title"] != "Reader Fixture Title" || v["h1"] != "Reader Fixture Title" {
                return Err(format!("script-like elements or a changed title: {v}"));
            }
            let allowed = ["href", "rel", "src", "alt", "referrerpolicy", "class"];
            if let Some(a) = v["attrs"].as_array().into_iter().flatten().filter_map(|a| a.as_str()).find(|a| !allowed.contains(a)) {
                return Err(format!("attribute {a} is not allowed: {}", v["attrs"]));
            }
            let web = |k: &str| v[k].as_array().into_iter().flatten().filter_map(|a| a.as_str()).all(|s| s.starts_with("http://") || s.starts_with("https://"));
            if !web("hrefs") || !web("srcs") || v["hrefs"].as_array().map_or(0, Vec::len) != 1 || v["srcs"].as_array().map_or(0, Vec::len) != 1 {
                return Err(format!("addresses: {} {}", v["hrefs"], v["srcs"]));
            }
            if v["ps"].as_u64() < Some(4) || v["h2"] != 1 || v["li"] != 2 || v["q"] != 1 || v["pre"] != 1 || !v["csp"].as_str().unwrap_or("").contains("default-src 'none'") {
                return Err(format!("structure: {v}"));
            }
            // The page it came from is untouched and still the same tab.
            if tabs::snapshot(&self.app).tabs.iter().find(|t| t.id == a).is_none_or(|t| !t.url.contains("/readerart") || t.reader != 1) {
                return Err("the page changed".into());
            }
            // Escape (through the real monitor) with the keyboard in the reader tab goes back.
            self.reader_esc(new)?;
            if !wait(|| tabs::snapshot(&self.app).active == Some(a) && !tabs::snapshot(&self.app).tabs.iter().any(|t| t.id == new)) {
                return Err("Escape did not close the reader and show the page".into());
            }
            // The menu item goes in and out.
            let again = enter("second")?;
            crate::menu::run(&self.app, "reader")?;
            if !wait(|| tabs::snapshot(&self.app).active == Some(a) && !tabs::snapshot(&self.app).tabs.iter().any(|t| t.id == again)) {
                return Err("the Reader item did not leave the reader".into());
            }
            // The chrome's button (the toggle_reader command) goes in, shows as pressed in the reader, and goes out.
            let before: Vec<u32> = tabs::snapshot(&self.app).tabs.iter().map(|t| t.id).collect();
            if !wait(|| self.reader_chrome_button() == "y") {
                return Err("no button after leaving".into());
            }
            self.chrome_eval("document.querySelector('.ib.reader').click()")?;
            let third = self.qol3_new_after(a, &before).map_err(|e| format!("button: {e}"))?;
            if !wait(|| self.reader_state(third) == Some(2) && self.chrome_read("document.querySelector('.ib.reader.on') ? 'y' : 'n'").is_ok_and(|s| s == "y")) {
                return Err("the button did not enter the reader or did not show as pressed".into());
            }
            self.chrome_eval("document.querySelector('.ib.reader').click()")?;
            if !wait(|| tabs::snapshot(&self.app).active == Some(a) && !tabs::snapshot(&self.app).tabs.iter().any(|t| t.id == third)) {
                return Err("the button did not leave the reader".into());
            }
            // Escape on an ordinary page is not taken.
            self.reader_esc(a)?;
            sleep(Duration::from_millis(300));
            if tabs::snapshot(&self.app).active != Some(a) {
                return Err("Escape on a plain page changed the tab".into());
            }
            Ok(format!("{} paragraphs, 1 heading, 2 list items, 1 quote, 1 code block; attributes {}; 1 link and 1 image kept (the javascript: link and data: image dropped); Esc, the menu and the chrome button went in and out", v["ps"], v["attrs"]))
        })();
        let _ = tabs::close(&self.app, a);
        r
    }

    fn reader_huge(&self, shown: &std::sync::Mutex<Vec<String>>) -> Result<String, String> {
        let h = self.basics_tab("rd5", "/readerhuge")?;
        let r = (|| {
            tabs::switch(&self.app, h)?;
            let (n, notes) = (tabs::snapshot(&self.app).tabs.len(), shown.lock().unwrap().len());
            let t0 = Instant::now();
            let _ = crate::menu::run(&self.app, "reader");
            if !wait(|| tabs::snapshot(&self.app).tabs.len() > n || shown.lock().unwrap().len() > notes) {
                return Err("no answer in 15 s".into());
            }
            let took = t0.elapsed();
            if took > Duration::from_secs(10) {
                return Err(format!("took {took:?}"));
            }
            // Still responsive: the chrome answers a script.
            if self.chrome_read("'ok'").unwrap_or_default() != "ok" {
                return Err("the chrome did not answer".into());
            }
            if tabs::snapshot(&self.app).tabs.len() > n {
                let new = tabs::snapshot(&self.app).tabs.iter().find(|t| t.reader == 2).map(|t| t.id).ok_or("no reader tab")?;
                let len: usize = self.private_eval(&format!("tab-{new}"), "String(document.body.innerText.length)")?.parse().map_err(|_| "no length")?;
                let _ = tabs::close(&self.app, new);
                if len > 320_000 {
                    return Err(format!("the text was not cut: {len} characters"));
                }
                return Ok(format!("answered in {took:?}; the reader text was cut to {len} characters from 20 000 000"));
            }
            Ok(format!("answered in {took:?}; refused with a notice"))
        })();
        let _ = tabs::close(&self.app, h);
        r
    }

    fn reader_refuse(&self, shown: &std::sync::Mutex<Vec<String>>) -> Result<String, String> {
        let b = self.basics_tab("rd4", "/readernot")?;
        let r = (|| {
            tabs::switch(&self.app, b)?;
            let n = tabs::snapshot(&self.app).tabs.len();
            let _ = crate::menu::run(&self.app, "reader");
            if !wait(|| shown.lock().unwrap().iter().any(|s| s.contains("no article"))) {
                return Err("Ali was told nothing".into());
            }
            if tabs::snapshot(&self.app).tabs.len() != n {
                return Err("Reader opened a tab on a page with no article".into());
            }
            Ok("no tab opened, and the notice \"This page has no article to read.\" was shown".to_string())
        })();
        let _ = tabs::close(&self.app, b);
        r
    }
}
