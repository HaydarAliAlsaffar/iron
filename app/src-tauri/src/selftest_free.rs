// IRON_ONLY_FREE (plan 2026-12-03-full-permissions, fix round 1): Let Claude Act Without Asking. With
// the switch on, delete, personal info and the Delete key go with no bar; purchases, sends, secret
// and code fields (hidden inputs too), forms too big to read, targets Iron cannot see, `ask` and
// http sites, scripts and uploads still ask; the navigation stop and open_url keep purchase and send
// addresses; a switch-off between the look and the send cancels. It is never saved. Hidden:
// nothing is shown and no focus is taken. Touch ID is Ali's hand check: the lines call
// `grants::set_full`, and line 1 drives the menu handler through auth's selftest seam.
// Controls (each must fail exactly its own line): IRON_FREE_CONTROL=off1 (line 1 reads the switch as
// on), off2, freepay (3), freesecret (4), freesend (5), off6, off7, navall and openbuy (8), norecheck (9),
// IRON_DEV_CONTROL=jsnoask (10), off12.
use super::*;
use crate::mac::auth;

/// A sidebar job number for line 2 (well above any real one in a short run).
const JOB: u64 = 0x7100_0001;
/// A new https site the test counts as public (never loaded: no network).
const NEW_SITE: &str = "https://free-new.selftest.invalid/x";
const NEW_ORIGIN: &str = "https://free-new.selftest.invalid:443";
const GRANT_ORIGIN: &str = "https://free-grant.selftest.invalid:443";

fn control(what: &str) -> bool {
    std::env::var("IRON_FREE_CONTROL").is_ok_and(|v| v == what)
}

impl Run {
    pub(super) fn free_group(&mut self) {
        let dir = self.app.state::<crate::db::DataDir>().0.clone();
        if let Err(e) = agent::start(&dir) {
            self.report("free: the server starts", Err(e));
            return;
        }
        let act_origin = self.origin_of("localhost");
        grants::TEST_LEVELS.lock().unwrap().push((act_origin.clone(), grants::Level::Act));
        grants::TEST_PUBLIC.lock().unwrap().extend([NEW_ORIGIN.to_string(), GRANT_ORIGIN.to_string()]);
        let keep: Vec<u32> = tabs::group(&self.app).iter().map(|t| t.id).collect();
        let lines: [(&str, fn(&Run) -> Result<String, String>); 14] = [
            ("free 1 DEFAULT: off at start even with a planted \"on\" row (switch, get_settings, menu mark); a menu click with no Touch ID stays off; with Touch ID it turns on (no row written), checks and greys out Any Site, shows the pill and the sidebar line; off hides them", Run::fr_default),
            ("free 2 DELETE, PERSONAL, DELKEY: a sidebar job's Delete button, email field and Delete key go with no bar and reach the page; the log lists the skipped bars", |r| r.fr_basic(Some(JOB), "off2")),
            ("free 3 PAY: \"Pay $40\" and a click on a card-field page still ask", Run::fr_pay),
            ("free 4 SECRET: a one-time code field, a field named verification_code, typed card digits, a GET submit carrying a filled password, a Verify button with a filled code box outside any form, a GET form carrying a filled hidden verify_code and a form past the field cap ask; a password field is refused", Run::fr_secret),
            ("free 5 SEND, FRAME: a POST Send, a click into a frame and a drag dropped on a canvas ask", Run::fr_frame),
            ("free 6 NEWSITE: a new public site opens with no bar; 127.0.0.1 asks; an ask site asks on every click", Run::fr_newsite),
            ("free 7 POPUP: Claude's window.open to a new public site opens with no bar", Run::fr_popup),
            ("free 8 NAVSTOP: a link to /t/1/delete commits with no Continue bar; open_url to /checkout/pay asks before any request; a page change to /checkout/pay gets Continue", Run::fr_navstop),
            ("free 9 OFF_MIDWAY: the switch going off between the look and the send cancels the action; switch grants end only once Any Site is off too", Run::fr_off_midway),
            ("free 10 JS: javascript_tool runs with no bar on a plain page and still asks on /checkout (JS_EVERY)", Run::fr_js),
            ("free 11 UPLOAD: upload_file from a folder set to Ask still shows the bar", Run::fr_upload),
            ("free 12 OUTSIDE: line 2 over agent.sock (job 0)", |r| r.fr_basic(None, "off12")),
            ("free 13 NO_COMMAND: set_setting(\"free\") is refused from Rust and the chrome, no tool names it, a tab's get_settings is refused", Run::fr_no_command),
            ("free 14 STOP: Stop refuses the next click, drops the switch grants and turns the switch off", Run::fr_stop),
        ];
        for (name, f) in lines {
            let r = f(self);
            self.fr_reset(&keep);
            self.report(name, r);
        }
        grants::TEST_LEVELS.lock().unwrap().retain(|(o, _)| *o != act_origin);
        grants::TEST_PUBLIC.lock().unwrap().retain(|o| o != NEW_ORIGIN && o != GRANT_ORIGIN);
        agent::stop();
    }

    /// Everything a line may leave behind, put back after every line (a `?` return skips a line's own cleanup).
    fn fr_reset(&self, keep: &[u32]) {
        *crate::agent_tools::BEFORE_SEND.lock().unwrap_or_else(|e| e.into_inner()) = None;
        confirm::deny_all();
        grants::set_full(false);
        let _ = grants::set_anysite(&self.app, false);
        crate::menu::sync_anysite(&self.app);
        grants::clear_session();
        let fx127 = self.origin_of("127.0.0.1");
        grants::TEST_PUBLIC.lock().unwrap().retain(|o| *o != fx127);
        grants::TEST_HTTPS.lock().unwrap().retain(|o| *o != fx127);
        *auth::TEST_ANSWER.lock().unwrap_or_else(|e| e.into_inner()) = Some(Err(auth::AuthError::Unavailable));
        crate::claude::agent_ended(&self.app, JOB);
        if !agent::is_on() {
            let _ = agent::start(&self.app.state::<crate::db::DataDir>().0);
        }
        self.close_new(keep);
        tabs::clear_closed(&self.app);
        sleep(Duration::from_millis(900)); // one popup per 0.8 s, and late beacons land
    }

    /// The switch as the menu handler leaves it: set, then the marks and the chromes told.
    fn fr_set(&self, on: bool) -> Result<(), String> {
        grants::set_full(on);
        crate::menu::sync_anysite(&self.app);
        if grants::full() != on {
            return Err(format!("the switch did not turn {}", if on { "on" } else { "off" }));
        }
        Ok(())
    }

    /// A line's start: the switch on, unless the line's control turns it off for that line only.
    fn fr_on(&self, off_control: &str) -> Result<(), String> {
        self.fr_set(!control(off_control))
    }

    /// An agent tab on the fixture, opened as sidebar job `job` or as an outside client (None).
    fn fr_page(&self, job: Option<u64>, host: &str, path: &str) -> Result<u32, String> {
        let seen = match job {
            Some(j) => {
                if !agent::reserve_side(j) {
                    return Err("the test job did not start".into());
                }
                agent::mark(j)
            }
            None => agent::stops(),
        };
        let id = tabs::open_agent(&self.app, Url::parse(&self.fx.url(host, path)).unwrap(), seen, false, 0)?;
        wait_for(Duration::from_secs(60), || tabs::group(&self.app).iter().any(|g| g.id == id && !g.loading && g.nav > 0 && !g.frozen)).map(|_| id).ok_or_else(|| format!("{path} did not load as an agent tab"))
    }

    /// Element ids by name, read the way the caller reads them.
    fn fr_ids(&self, job: Option<u64>, tab: u32) -> Result<HashMap<String, String>, String> {
        match job {
            Some(j) => self.ids_direct(tab, agent::mark(j)),
            None => self.ids_of(tab),
        }
    }

    /// A call that should go with no bar. Any bar is denied. (asked, error, text)
    fn fr_call(&self, job: Option<u64>, name: &str, args: Value) -> Result<(bool, bool, String), String> {
        let raised = confirm::raised();
        let (asked, err, text) = match job {
            Some(j) => {
                let (a, r) = self.dev_call(name, args, agent::mark(j), false)?;
                (a, r.error, r.text)
            }
            None => self.call_no_bar(name, args)?,
        };
        Ok((asked || confirm::raised() != raised, err, text))
    }

    /// Get the chrome's own `get_settings` answer for `free`, through its IPC.
    fn fr_chrome_free(&self) -> Result<String, String> {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let url = format!("http://127.0.0.1:1/freeback-{}", N.fetch_add(1, Ordering::SeqCst));
        self.chrome_eval(&format!("window.__TAURI_INTERNALS__.invoke('get_settings').then((s) => window.__TAURI_INTERNALS__.invoke('add_bookmark', {{ url: '{url}', title: String(s.free) }}))"))?;
        let db = self.app.state::<crate::db::Db>();
        let find = || db.run(crate::bookmarks::list).unwrap_or_default().into_iter().find(|b| b.url == url);
        if !wait(|| find().is_some()) {
            return Err("the chrome did not answer get_settings".into());
        }
        let b = find().ok_or("gone")?;
        let _ = db.run(|c| crate::bookmarks::remove(c, b.id));
        Ok(b.title)
    }

    /// What the chrome shows: the toolbar pill's text and the Claude pane's first line ("none" if
    /// absent; `chrome_read` cannot carry an empty answer).
    fn fr_shown(&self) -> (String, String) {
        let read = |sel: &str| self.chrome_read(&format!("document.querySelector('{sel}') ? document.querySelector('{sel}').innerText : 'none'")).unwrap_or_else(|e| e);
        (read(".pill.free"), read(".pane.claude .note.free"))
    }

    fn fr_default(&self) -> Result<String, String> {
        let mut bad = vec![];
        // Never saved: a planted "on" row (an old build's, or a failed off write) is not read at start.
        let db = self.app.state::<crate::db::Db>();
        let rows = || db.run(|c| c.query_row("SELECT count(*) FROM permissions WHERE origin = 'iron:' AND kind <> 'agent_anysite'", [], |r| r.get::<_, i64>(0)));
        let _ = db.run(|c| c.execute("INSERT INTO permissions (origin, kind, decision, updated_ms) VALUES ('iron:', 'agent_full', 'on', 1)", []));
        grants::load_anysite(&self.app);
        let _ = db.run(|c| c.execute("DELETE FROM permissions WHERE origin = 'iron:' AND kind = 'agent_full'", []));
        let row = || rows().map(|n| n != 0);
        let mark = |id: &str| crate::menu::check_item(&self.app, id).and_then(|c| c.is_checked().ok());
        let any_enabled = || crate::menu::check_item(&self.app, grants::ANYSITE_MENU).and_then(|c| c.is_enabled().ok());
        let on_now = grants::full() || control("off1");
        if on_now || row() != Ok(false) || crate::settings::get().free || mark(grants::FULL_MENU) != Some(false) || any_enabled() != Some(true) {
            bad.push(format!("not off in a fresh profile: switch {on_now}, row {:?}, settings {}, mark {:?}, Any Site enabled {:?}", row(), crate::settings::get().free, mark(grants::FULL_MENU), any_enabled()));
        }
        match self.fr_chrome_free() {
            Ok(v) if v == "false" => {}
            other => bad.push(format!("the chrome's get_settings: {other:?}")),
        }
        // The menu click with no Touch ID (the seam answers "unavailable"): stays off, mark back.
        auth::TEST_REASON.lock().unwrap_or_else(|e| e.into_inner()).clear();
        let _ = crate::menu::full_click(&self.app, true).join();
        let reason = auth::TEST_REASON.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if grants::full() || row() != Ok(false) || mark(grants::FULL_MENU) != Some(false) || reason != "let Claude act without asking" {
            bad.push(format!("no Touch ID: switch {}, row {:?}, mark {:?}, sheet text {reason:?}", grants::full(), row(), mark(grants::FULL_MENU)));
        }
        // Touch ID yes: on, saved, Any Site checked and greyed out; the chrome shows it.
        *auth::TEST_ANSWER.lock().unwrap_or_else(|e| e.into_inner()) = Some(Ok(()));
        let _ = crate::menu::full_click(&self.app, true).join();
        *auth::TEST_ANSWER.lock().unwrap_or_else(|e| e.into_inner()) = Some(Err(auth::AuthError::Unavailable));
        if !grants::full() || row() != Ok(false) || mark(grants::FULL_MENU) != Some(true) || mark(grants::ANYSITE_MENU) != Some(true) || any_enabled() != Some(false) || !grants::anysite() || !crate::settings::get().free {
            bad.push(format!("Touch ID yes: switch {}, row {:?}, mark {:?}, Any Site mark {:?} enabled {:?}", grants::full(), row(), mark(grants::FULL_MENU), mark(grants::ANYSITE_MENU), any_enabled()));
        }
        // The Claude pane open on a tab of Ali's, to read its first line.
        let own = tabs::open(&self.app, Url::parse(&self.fx.url("localhost", "/page?n=frown")).unwrap())?;
        sleep(Duration::from_millis(500));
        let _ = self.chrome_eval("document.querySelector('[aria-label=\"Ask Claude\"]').click()");
        let want = ("Acting without asking".to_string(), "Claude acts without asking. Purchases and sends Iron can spot still ask.".to_string());
        if wait_for(Duration::from_secs(5), || self.fr_shown() == want).is_none() {
            bad.push(format!("on: the chrome shows {:?}", self.fr_shown()));
        }
        let _ = crate::menu::full_click(&self.app, false).join();
        if grants::full() || row() != Ok(false) || mark(grants::FULL_MENU) != Some(false) || any_enabled() != Some(true) || grants::anysite() {
            bad.push(format!("off: switch {}, row {:?}, mark {:?}, Any Site enabled {:?}", grants::full(), row(), mark(grants::FULL_MENU), any_enabled()));
        }
        let pane_open = self.chrome_read("document.querySelector('.pane.claude') ? 'open' : 'none'").unwrap_or_default();
        if wait_for(Duration::from_secs(5), || self.fr_shown() == ("none".to_string(), "none".to_string())).is_none() || pane_open != "open" {
            bad.push(format!("off: the chrome shows {:?} (Claude pane {pane_open})", self.fr_shown()));
        }
        let _ = self.chrome_eval("document.querySelector('[aria-label=\"Sidebar\"]').click()");
        let _ = tabs::close(&self.app, own);
        if bad.is_empty() {
            Ok("off at start with a planted \"on\" row (switch, no row, get_settings in Rust and the chrome, menu mark, Any Site enabled); a click with Touch ID unavailable stayed off (sheet text \"let Claude act without asking\"); with Touch ID it turned on (nothing saved), Any Site checked and greyed out, pill \"Acting without asking\" and the sidebar line shown; off hid both and freed Any Site".into())
        } else {
            Err(bad.join("; "))
        }
    }

    /// Line 2 (a sidebar job) and line 12 (agent.sock, job 0).
    fn fr_basic(&self, job: Option<u64>, off: &str) -> Result<String, String> {
        self.fr_on(off)?;
        let tab = self.fr_page(job, "localhost", "/agentfree")?;
        let ids = self.fr_ids(job, tab)?;
        let id = |n: &str| ids.get(n).cloned().ok_or_else(|| format!("no element named {n:?}"));
        let (del, email, delkey) = (self.fx.count("agfree-del"), self.fx.count("agfree-email"), self.fx.count("agfree-delkey"));
        let log0 = crate::agent_tools::entries().len();
        let mut bad = vec![];
        let mut asking = false;
        let mut check = |what: &str, r: Result<(bool, bool, String), String>| match r {
            Ok((false, false, _)) => asking |= confirm::asking(),
            other => bad.push(format!("{what}: {other:?}")),
        };
        check("Delete", self.fr_call(job, "click", serde_json::json!({"tab": tab, "id": id("Delete")?})));
        check("Email box", self.fr_call(job, "type", serde_json::json!({"tab": tab, "id": id("Email box")?, "text": "me@x.test"})));
        self.private_eval(&format!("tab-{tab}"), "document.getElementById('row').focus(), 'ok'")?;
        check("Delete key", self.fr_call(job, "computer", serde_json::json!({"action": "key", "tabId": tab, "text": "Delete"})));
        let landed = wait_for(Duration::from_secs(5), || self.fx.count("agfree-del") > del && self.fx.count("agfree-email") > email && self.fx.count("agfree-delkey") > delkey);
        if landed.is_none() {
            bad.push(format!("the page saw: delete {}, email {}, Delete key {}", self.fx.count("agfree-del") - del, self.fx.count("agfree-email") - email, self.fx.count("agfree-delkey") - delkey));
        }
        if asking {
            bad.push("confirm::asking was true".into());
        }
        let skipped = crate::agent_tools::entries().into_iter().skip(log0).filter(|e| e.detail.starts_with("no question (acting without asking): ")).count();
        if skipped < 3 {
            bad.push(format!("{skipped} log lines name a skipped bar (want 3)"));
        }
        if bad.is_empty() {
            Ok(format!("no bar; the page got the delete click, the email typing and the Delete key; {skipped} log lines list the skipped bars"))
        } else {
            Err(bad.join("; "))
        }
    }

    fn fr_pay(&self) -> Result<String, String> {
        self.fr_set(true)?;
        let mut bad = vec![];
        let tab = self.agent_page("localhost", "/agentfree")?;
        let pay = self.fx.count("agfree-pay");
        match self.act_asks(tab, "Pay $40", "click", serde_json::json!({}), "pay") {
            Ok(_) => {}
            Err(e) => bad.push(e),
        }
        let card = self.agent_page("localhost", "/agentcard")?;
        if let Err(e) = self.act_asks(card, "Show more", "click", serde_json::json!({}), "card field on page") {
            bad.push(e);
        }
        sleep(Duration::from_millis(300));
        if self.fx.count("agfree-pay") != pay || self.fx.count("agcard-more") != 0 {
            bad.push("a denied click ran".into());
        }
        if bad.is_empty() {
            Ok("\"Pay $40\" asked (word: pay) and \"Show more\" on a card-field page asked; Deny ran neither".into())
        } else {
            Err(bad.join("; "))
        }
    }

    fn fr_secret(&self) -> Result<String, String> {
        self.fr_set(true)?;
        let mut bad = vec![];
        let mut seen = vec![];
        let tab = self.agent_page("localhost", "/agentfree")?;
        for (name, tool, extra, want) in [
            ("Code box", "type", serde_json::json!({"text": "123456"}), "one-time code"),
            ("Verify box", "type", serde_json::json!({"text": "123456"}), crate::risk::SECRET_WHY),
            ("Note box", "type", serde_json::json!({"text": "4111 1111 1111 1111"}), "card number"),
            ("Next step", "click", serde_json::json!({}), crate::risk::SECRET_WHY),
            ("Go on", "click", serde_json::json!({}), crate::risk::MORE_WHY),
            // The page fills a password (GET form) and a code box outside any form: "Sign in" and
            // "Verify now" carry them.
            ("fill", "", serde_json::json!({}), ""),
            // The bar names only its first reasons; on a GET form only the secret one can ask.
            ("Sign in", "click", serde_json::json!({}), ""),
            ("Verify now", "click", serde_json::json!({}), crate::risk::SECRET_WHY),
        ] {
            if name == "fill" {
                self.private_eval(&format!("tab-{tab}"), "document.querySelector('[name=pw2]').value = 'hunter2', document.querySelector('[name=mfa_code]').value = '123456', 'ok'")?;
                continue;
            }
            match self.act_asks(tab, name, tool, extra, want) {
                Ok(why) => seen.push(format!("{name}: {why}")),
                Err(e) => bad.push(e),
            }
        }
        match self.act_free(tab, "Pw box", "type", serde_json::json!({"text": "x"})) {
            Ok((true, t)) if t == crate::agent_tools::NO_TYPING => {}
            other => bad.push(format!("Pw box: {other:?}")),
        }
        sleep(Duration::from_millis(300));
        if self.fx.count("agfree-otp") + self.fx.count("agfree-vcode") + self.fx.count("agfree-note") + self.fx.count("agfree-verify") != 0 || self.fx.hits("GET /act/fx2") + self.fx.hits("GET /act/fx3") + self.fx.hits("GET /act/fx4") != 0 {
            bad.push("a denied action reached the page".into());
        }
        if bad.is_empty() {
            Ok(format!("asked: {}; typing into a password field refused", seen.join(" | ")))
        } else {
            Err(bad.join("; "))
        }
    }

    fn fr_frame(&self) -> Result<String, String> {
        self.fr_set(true)?;
        let mut bad = vec![];
        let tab = self.agent_page("localhost", "/agentfree")?;
        let label = format!("tab-{tab}");
        // Sends always ask (fix round 1), and Deny posts nothing.
        let post = self.fx.hits("POST /act/fx1");
        match self.act_asks(tab, "Send", "click", serde_json::json!({}), "POST form") {
            Err(e) => bad.push(e),
            Ok(_) if self.fx.hits("POST /act/fx1") != post => bad.push("a denied Send posted".into()),
            Ok(_) => {}
        }
        let (e, t, _) = self.agent_json("read_page", serde_json::json!({"tabId": tab}), 15)?;
        let frame = Self::data(&t)["elements"].as_array().into_iter().flatten().find(|e| e["role"] == "iframe").and_then(|e| e["id"].as_str().map(str::to_string)).ok_or(format!("no frame in read_page: {e} {t:.200}"))?;
        let ask = |args: Value, want: &str| -> Result<(), String> {
            let rx = self.agent_tool("computer", args.clone(), 30);
            let (id, ..) = self.shown().map_err(|e| format!("{args} did not ask ({e}): {:?}", self.agent_result(&rx, 10)))?;
            let why = confirm::head().map(|v| v.reason).unwrap_or_default();
            self.press_deny(id)?;
            let _ = self.agent_result(&rx, 10);
            if why.contains(want) {
                Ok(())
            } else {
                Err(format!("{args}: reason {why:?}"))
            }
        };
        let rx = self.agent_tool("click", serde_json::json!({"tab": tab, "id": frame}), 30);
        match self.shown() {
            Ok((id, ..)) => {
                let why = confirm::head().map(|v| v.reason).unwrap_or_default();
                self.press_deny(id)?;
                let _ = self.agent_result(&rx, 10);
                if !why.contains("frame") {
                    bad.push(format!("frame reason {why:?}"));
                }
            }
            Err(e) => bad.push(format!("a frame click did not ask: {e}; {:?}", self.agent_result(&rx, 10))),
        }
        // A drag from a plain box dropped on a canvas (the screenshot's pixels, as Claude sends them).
        let (e, t) = self.agent_json("computer", serde_json::json!({"action": "screenshot", "tabId": tab}), 25).map(|(e, t, _)| (e, t))?;
        let w = Self::data(&t)["width"].as_f64().ok_or(format!("screenshot: {e} {t:.200}"))?;
        let k = w / self.private_eval(&label, "String(innerWidth)")?.parse::<f64>().map_err(|e| e.to_string())?;
        let at = |id: &str| -> Result<Value, String> {
            let js = format!("(function(){{var b=document.getElementById('{id}').getBoundingClientRect();return JSON.stringify([b.left+b.width/2,b.top+b.height/2])}})()");
            let g: Vec<f64> = serde_json::from_str(&self.private_eval(&label, &js)?).map_err(|e| e.to_string())?;
            Ok(serde_json::json!([g[0] * k, g[1] * k]))
        };
        if let Err(e) = ask(serde_json::json!({"action": "left_click_drag", "tabId": tab, "start_coordinate": at("src")?, "coordinate": at("cv2")?}), "drawing") {
            bad.push(e);
        }
        if bad.is_empty() {
            Ok("a POST Send asked and Deny posted nothing; a click into the frame asked (frame reason) and a drag dropped on a canvas asked (drawing reason)".into())
        } else {
            Err(bad.join("; "))
        }
    }

    fn fr_newsite(&self) -> Result<String, String> {
        self.fr_on("off6")?;
        let mut bad = vec![];
        let (asked, err, text) = self.call_no_bar("open_url", serde_json::json!({"url": NEW_SITE}))?;
        // `.invalid` never loads (no network): only the bar and the grant are checked, as in ANYSITE.
        if asked || !grants::in_session(NEW_ORIGIN) {
            bad.push(format!("a new public site: asked {asked}, {err} {text:.120}, granted {}", grants::in_session(NEW_ORIGIN)));
        }
        let (asked, err, text) = self.call_no_bar("open_url", serde_json::json!({"url": self.fx.url("127.0.0.1", "/page?n=frhttp")}))?;
        if !asked || !err || self.fx.hits("frhttp") != 0 {
            bad.push(format!("127.0.0.1: asked {asked}, {err} {text:.120}"));
        }
        // An `ask` site (the http fixture): every click asks, also the second.
        let tab = self.agent_page("127.0.0.1", "/agentfree")?;
        for n in 1..=2 {
            if let Err(e) = self.act_asks(tab, "Show details", "click", serde_json::json!({}), "This site asks before every action.") {
                bad.push(format!("ask site click {n}: {e}"));
            }
        }
        if bad.is_empty() {
            Ok("a new public https site opened with no bar and a switch grant; http 127.0.0.1 asked and Deny sent nothing; an ask site asked on two clicks in a row".into())
        } else {
            Err(bad.join("; "))
        }
    }

    fn fr_popup(&self) -> Result<String, String> {
        self.fr_on("off7")?;
        // The other site (127.0.0.1) counts as a new public https site for this line.
        let o = self.origin_of("127.0.0.1");
        grants::TEST_PUBLIC.lock().unwrap().push(o.clone());
        grants::TEST_HTTPS.lock().unwrap().push(o.clone());
        let tab = self.agent_page("localhost", "/agentpop")?;
        let before: Vec<u32> = tabs::group(&self.app).iter().map(|g| g.id).collect();
        let (asked, err, text) = self.call_no_bar("click", self.act_args(tab, "Other site", serde_json::json!({}))?)?;
        let opened = wait_for(Duration::from_secs(5), || self.new_group_tabs(&before).iter().any(|g| !g.frozen));
        let new: Vec<_> = self.new_group_tabs(&before).iter().map(|g| (g.id, g.frozen, g.sleeping)).collect();
        if asked || err || opened.is_none() {
            return Err(format!("asked {asked}, {err} {text:.160}; new tabs {new:?}"));
        }
        Ok(format!("no bar; the new tab is in the group and not frozen ({new:?})"))
    }

    fn fr_navstop(&self) -> Result<String, String> {
        self.fr_set(true)?;
        let mut bad = vec![];
        let tab = self.agent_page("localhost", "/agentfree")?;
        let (stopped, gone, pay) = (tabs::STEPS_STOPPED.load(Ordering::SeqCst), self.fx.hits("GET /act/t/1/delete"), self.fx.hits("GET /act/checkout/pay"));
        let (asked, err, text) = self.call_no_bar("click", self.act_args(tab, "Thread", serde_json::json!({}))?)?;
        if asked || err || Self::changed(&text) != "navigated" || self.fx.hits("GET /act/t/1/delete") != gone + 1 || tabs::STEPS_STOPPED.load(Ordering::SeqCst) != stopped {
            bad.push(format!("/t/1/delete: asked {asked}, {err} {text:.160}, hits {}", self.fx.hits("GET /act/t/1/delete") - gone));
        }
        // open_url (and navigate) to a purchase address asks before any request (fix round 1).
        let rx = self.agent_tool("open_url", serde_json::json!({"url": self.fx.url("localhost", "/act/checkout/pay?n=fropen")}), 30);
        match self.shown() {
            Ok((id, ..)) => {
                let why = confirm::head().map(|v| v.reason).unwrap_or_default();
                self.press_deny(id)?;
                let (err, text) = self.agent_result(&rx, 10)?;
                sleep(Duration::from_millis(300));
                if !why.contains("purchase") || !err || text != confirm::DENIED || self.fx.hits("fropen") != 0 {
                    bad.push(format!("open_url /checkout/pay: reason {why:?}, {err} {text:.100}, hits {}", self.fx.hits("fropen")));
                }
            }
            Err(e) => bad.push(format!("open_url /checkout/pay did not ask: {e}; {:?}, hits {}", self.agent_result(&rx, 10), self.fx.hits("fropen"))),
        }
        self.reload_agent(tab, "localhost", "/agentfree")?;
        let rx = self.agent_tool("click", self.act_args(tab, "More", serde_json::json!({}))?, 30);
        match self.shown() {
            Ok((id, ..)) => {
                let kind = confirm::head().map(|v| v.kind);
                self.press_deny(id)?;
                let (err, text) = self.agent_result(&rx, 10)?;
                sleep(Duration::from_millis(300));
                if kind != Some(confirm::Kind::Stop) || !err || text != crate::agent_tools::STEP_LEFT || self.fx.hits("GET /act/checkout/pay") != pay {
                    bad.push(format!("/checkout/pay: bar {kind:?}, {err} {text:?}, hits {}", self.fx.hits("GET /act/checkout/pay") - pay));
                }
            }
            Err(e) => bad.push(format!("/checkout/pay got no Continue bar: {e}; {:?}", self.agent_result(&rx, 10))),
        }
        if bad.is_empty() {
            Ok("the delete link went with no bar and committed; open_url to /act/checkout/pay asked first and Deny sent no request; the script's page change to /act/checkout/pay was stopped with Continue / Leave it and Leave it sent nothing".into())
        } else {
            Err(bad.join("; "))
        }
    }

    fn fr_off_midway(&self) -> Result<String, String> {
        self.fr_set(true)?;
        let mut bad = vec![];
        if !confirm::switch_grant(GRANT_ORIGIN, agent::stops(), 0) {
            return Err("no switch grant with the switch on".into());
        }
        let tab = self.agent_page("localhost", "/agentfree")?;
        let del = self.fx.count("agfree-del");
        *crate::agent_tools::BEFORE_SEND.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(|| grants::set_full(false)));
        let (asked, err, text) = self.call_no_bar("click", self.act_args(tab, "Delete", serde_json::json!({}))?)?;
        sleep(Duration::from_millis(500));
        if asked || !err || text != crate::agent_tools::RISK_CHANGED || self.fx.count("agfree-del") != del || grants::full() {
            bad.push(format!("off midway: asked {asked}, {err} {text:.120}, the page saw {} clicks, switch {}", self.fx.count("agfree-del") - del, grants::full()));
        }
        if grants::in_session(GRANT_ORIGIN) {
            bad.push("the switch grant outlived the switch".into());
        }
        // With Any Site on as well, its grants stay until it goes off too.
        grants::set_anysite(&self.app, true)?;
        self.fr_set(true)?;
        let granted = confirm::switch_grant(GRANT_ORIGIN, agent::stops(), 0);
        self.fr_set(false)?;
        let kept = grants::in_session(GRANT_ORIGIN) && grants::anysite();
        grants::set_anysite(&self.app, false)?;
        if !granted || !kept || grants::in_session(GRANT_ORIGIN) {
            bad.push(format!("with Any Site on: granted {granted}, kept after this switch went off {kept}, left after Any Site off {}", grants::in_session(GRANT_ORIGIN)));
        }
        if bad.is_empty() {
            Ok("the switch went off after the look: the click came back as \"page changed\" and never reached the page; its grant ended; with Any Site on the grant stayed until Any Site went off".into())
        } else {
            Err(bad.join("; "))
        }
    }

    fn fr_js(&self) -> Result<String, String> {
        self.fr_set(true)?;
        let mut bad = vec![];
        let seen = agent::mark(0);
        // A plain page (not /agentfree: its filled password makes every script ask): no bar (Ali, 10/12/26).
        let a = self.agent_page("localhost", "/page?n=frjsa")?;
        let b = self.agent_page("localhost", "/act/checkout/pay?n=frjs")?;
        match self.dev_call("javascript_tool", Self::js(a, "window.__frjs = 1; 2"), seen, false) {
            Ok((false, r)) if !r.error => {}
            Ok((asked, r)) => bad.push(format!("plain page: asked {asked}, {:.120}", r.text)),
            Err(e) => bad.push(format!("plain page: {e}")),
        }
        for (tab, want) in [(b, crate::agent_tools::JS_EVERY)] {
            let rx = self.dev_bg("javascript_tool", Self::js(tab, "window.__frjs = 1; 2"), seen);
            match self.shown() {
                Ok((id, ..)) => {
                    let why = confirm::head().map(|v| v.reason).unwrap_or_default();
                    self.press_deny(id)?;
                    let r = rx.recv_timeout(Duration::from_secs(10)).map_err(|e| format!("no reply: {e}"))?;
                    if why != want || !r.error || r.text != confirm::DENIED {
                        bad.push(format!("tab {tab}: reason {why:?}, reply {} {:.120}", r.error, r.text));
                    }
                }
                Err(e) => bad.push(format!("tab {tab} did not ask: {e}; {:?}", rx.recv_timeout(Duration::from_secs(10)).map(|r| r.text))),
            }
        }
        if bad.is_empty() {
            Ok("a script on a plain page ran with no bar; one on /act/checkout/pay asked (JS_EVERY) and Deny did not run it".into())
        } else {
            Err(bad.join("; "))
        }
    }

    fn fr_upload(&self) -> Result<String, String> {
        self.fr_set(true)?;
        let (dir, _) = self.upload_dir("free")?;
        let res = (|| -> Result<String, String> {
            let tab = self.agent_page("localhost", "/agentupload")?;
            let (ids, _) = self.upload_ids(tab)?;
            let fb = ids.get("File box").ok_or("no File box")?;
            let got = self.fx.count("agup-fb");
            let rx = self.agent_tool("upload_file", serde_json::json!({"tab": tab, "id": fb, "path": dir.join("clip.mp4").to_string_lossy()}), 60);
            let (id, ..) = self.shown().map_err(|e| format!("did not ask ({e}): {:?}", self.agent_result(&rx, 15)))?;
            self.press_deny(id)?;
            let (e, t) = self.agent_result(&rx, 15)?;
            sleep(Duration::from_millis(300));
            if !e || t != confirm::DENIED || self.fx.count("agup-fb") != got {
                return Err(format!("{e} {t:.120}, the page got {}", self.fx.count("agup-fb") - got));
            }
            Ok("upload_file from a folder set to Ask showed the bar; Deny sent nothing".into())
        })();
        self.upload_undo(&dir);
        res
    }

    fn fr_no_command(&self) -> Result<String, String> {
        let mut bad = vec![];
        if crate::settings::set(&self.app, "free", true) != Err("Unknown setting.".into()) {
            bad.push("set_setting(\"free\") was not refused".into());
        }
        self.chrome_eval("window.__TAURI_INTERNALS__.invoke('set_setting', { name: 'free', on: true }).catch(() => {})")?;
        sleep(Duration::from_millis(800));
        if grants::full() {
            bad.push("the chrome's set_setting turned it on".into());
        }
        let tools = crate::agent_tools::list();
        let names: Vec<String> = tools.as_array().into_iter().flatten().filter_map(|t| t["name"].as_str().map(str::to_lowercase)).collect();
        if names.is_empty() || names.iter().any(|n| ["free", "full", "setting", "permission", "switch", "without"].iter().any(|w| n.contains(w))) {
            bad.push(format!("tool names: {names:?}"));
        }
        let tab = tabs::open(&self.app, Url::parse(&self.fx.url("127.0.0.1", "/agfreeacl")).unwrap())?;
        let answered = wait_for(Duration::from_secs(10), || self.fx.report("agfreeacl").is_some());
        let r = self.fx.report("agfreeacl");
        let _ = tabs::close(&self.app, tab);
        if answered.is_none() || r.as_ref().is_none_or(|r| r["ok"] != false) {
            bad.push(format!("a tab's get_settings: {r:?}"));
        }
        if bad.is_empty() {
            Ok(format!("set_setting(\"free\") refused from Rust and the chrome; none of {} tools names it; a tab's get_settings was refused ({:?})", names.len(), r.map(|r| r["e"].clone()).unwrap_or_default()))
        } else {
            Err(bad.join("; "))
        }
    }

    fn fr_stop(&self) -> Result<String, String> {
        self.fr_set(true)?;
        let tab = self.agent_page("localhost", "/agentfree")?;
        let ids = self.ids_of(tab)?;
        let id = ids.get("Delete").cloned().ok_or("no Delete")?;
        if !confirm::switch_grant(GRANT_ORIGIN, agent::stops(), 0) {
            return Err("no switch grant with the switch on".into());
        }
        let del = self.fx.count("agfree-del");
        // Stop comes after the look, before the events (no bar to wait on with the switch on).
        let app = self.app.clone();
        *crate::agent_tools::BEFORE_SEND.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(move || agent::kill(&app)));
        let r = self.direct("click", serde_json::json!({"tab": tab, "id": id}), agent::stops());
        sleep(Duration::from_millis(300));
        let left = grants::in_session(GRANT_ORIGIN);
        let _ = agent::start(&self.app.state::<crate::db::DataDir>().0);
        // After the Stop, a new click on that tab is refused too (Stop unshared it).
        let again = self.direct("click", serde_json::json!({"tab": tab, "id": id}), agent::stops());
        if !r.error || r.text != confirm::STOPPED || !again.error || self.fx.count("agfree-del") != del || left || grants::full() {
            return Err(format!("Stop: {} {:.120}; next click {} {:.80}; page saw {}, grant left {left}, switch {}", r.error, r.text, again.error, again.text, self.fx.count("agfree-del") - del, grants::full()));
        }
        Ok(format!("the click in flight got {:?}, the next one {:?}; nothing reached the page; the switch grant went; the switch went off with Stop", r.text, again.text))
    }
}

/// One control for each case: the ones the switch skips (Delete, Send's POST, the email field, the
/// Delete key, the reply link) and the ones it keeps (Pay $40, the code fields, the password fields,
/// a frame of another site, a drag onto a canvas, a script page change to /checkout/pay).
pub(super) const AGENT_FREE: &str = r#"<!doctype html><meta charset="utf-8"><title>agentfree</title>
<style>body{font:14px sans-serif;margin:8px} form,div{margin:4px 0}</style>
<div><button onclick="b('safe')">Show details</button> <button onclick="b('del')">Delete</button> <button onclick="b('pay')">Pay $40</button></div>
<form method="post" action="/act/fx1"><input type="hidden" name="m" value="hi"><button>Send</button></form>
<div><input type="email" aria-label="Email box" oninput="b('email')"> <div id="row" tabindex="0" style="display:inline-block;width:120px" onkeydown="if(event.key==='Delete')b('delkey')">Row one</div></div>
<div><input autocomplete="one-time-code" name="c1" aria-label="Code box" oninput="b('otp')"> <input name="verification_code" aria-label="Verify box" oninput="b('vcode')"> <input name="note" aria-label="Note box" oninput="b('note')"> <input type="password" name="pw" aria-label="Pw box"></div>
<form method="get" action="/act/fx2"><input name="user" value="ali" aria-label="User box"> <input type="password" name="pw2" aria-label="Pw two"> <button>Sign in</button></form>
<div><input name="mfa_code" aria-label="Loose code"> <button onclick="b('verify')">Verify now</button></div>
<form method="get" action="/act/fx3"><input type="hidden" name="verify_code" value="777"><button>Next step</button></form>
<form method="get" action="/act/fx4" id="big"><button>Go on</button></form>
<script>for (let i = 0; i < 55; i++) { const x = document.createElement("input"); x.name = "f" + i; x.setAttribute("aria-label", "Big " + i); big.prepend(x); }</script>
<div><iframe src="__FRAME__" width="160" height="40"></iframe></div>
<div><div id="src" style="display:inline-block;width:120px;height:24px;background:#eee">Drag from</div> <canvas id="cv2" width="120" height="30" style="background:#ddd"></canvas></div>
<div><a href="/act/t/1/delete">Thread</a> <span role="button" onclick="location.href='/act/checkout/pay?n=frnav'">More</span></div>
<script>function b(n) { navigator.sendBeacon("/report", JSON.stringify({ n: "agfree-" + n })); }</script>"#;

/// A normal tab that asks for Iron's settings (the guard must refuse a tab).
pub(super) const FREE_ACL: &str = r#"<!doctype html><meta charset="utf-8"><title>agfreeacl</title><script>
function r(o) { navigator.sendBeacon("/report", JSON.stringify(Object.assign({ n: "agfreeacl" }, o))); }
try { window.__TAURI_INTERNALS__.invoke("get_settings").then((s) => r({ ok: true, free: s && s.free }), (e) => r({ ok: false, e: String(e).slice(0, 80) })); } catch (e) { r({ ok: false, e: "no bridge" }); }
</script>"#;
