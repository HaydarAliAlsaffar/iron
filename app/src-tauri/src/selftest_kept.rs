// Round 1 of no approvals (23/12/26): the lines for behaviour that stayed, restored from 6bf0f60's
// selftest.rs and moved to the new rules. Nothing asks, so a line that waited on a bar now checks
// that the reply came with no payment stop and that the page saw the action. The one stop left is
// paying: its reply starts with "Payment stop" and the page sees nothing. A line whose whole point
// was a change made while Ali read a bar now makes that change right before Iron sends
// (agent_tools BEFORE_SEND). Compile-checked only when restored; the next GUI run is their first.
use super::*;

/// A tool reply that is the payment stop.
fn pay_stop(err: bool, text: &str) -> bool {
    err && text.starts_with("Payment stop")
}

fn tool_line(id: u64, name: &str, args: &Value) -> String {
    serde_json::json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": name, "arguments": args}}).to_string()
}

/// Send `line` on client `c` from a thread of its own; the client comes back with the reply.
fn call_on(mut c: AgentClient, line: String, secs: u64) -> Receiver<(AgentClient, Result<Value, String>)> {
    let (tx, rx) = channel();
    thread::spawn(move || {
        let _ = c.w.set_read_timeout(Some(Duration::from_secs(secs)));
        let r = c.call(&line);
        let _ = tx.send((c, r));
    });
    rx
}

impl Run {
    /// The newest agent log entry id now: later entries are this line's.
    pub(super) fn log_mark(&self) -> u64 {
        crate::agent_tools::entries().last().map_or(0, |e| e.id)
    }

    /// Payment stops the log recorded after `mark`. A line that must go with no question leaves 0.
    pub(super) fn stops_after(&self, mark: u64) -> usize {
        crate::agent_tools::entries().iter().filter(|e| e.id > mark && e.what.ends_with("payment stop")).count()
    }

    /// Run `js` in the tab's private world right before Iron sends the next action (as a page script
    /// could change the page between Iron's look and its click).
    pub(super) fn before_send(&self, tab: u32, js: &str) {
        let (app, label, js) = (self.app.clone(), format!("tab-{tab}"), js.to_string());
        *crate::agent_tools::BEFORE_SEND.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(move || {
            let (tx, rx) = channel();
            let _ = app.run_on_main_thread(move || {
                let _ = channel::test::eval_in(&label, &js, tx);
            });
            let _ = rx.recv_timeout(Duration::from_secs(5));
        }));
    }

    pub(super) fn no_before_send(&self) {
        *crate::agent_tools::BEFORE_SEND.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn upload_left(&self, label: &str) -> String {
        self.private_eval(label, "String(window.__ironUp ? Object.keys(window.__ironUp.parts).length : 0)").unwrap_or_else(|e| e)
    }

    pub(super) fn kept_act(&mut self) {
        let r = self.act_nav_stop();
        self.report("agent act: an unlabelled click whose script goes to /checkout/pay is a payment stop; the server sees nothing, also the second time (an outside client never pays)", r);
        let r = self.act_key_enter();
        self.report("agent act: computer key Enter in a form that posts goes with no question (one POST); Tab moves the focus (IRON_ACT_CONTROL=keyrisk fails it)", r);
        let r = self.act_history_dest();
        self.report("agent act: Back to a site Claude was never on goes with no question", r);
        let r = self.act_resubmit();
        self.report("agent act: Back onto a POST result at a plain address goes with no question", r);
        let r = self.act_popup_stop();
        self.report("agent act: a new tab to /checkout/pay after Claude's click is a payment stop; no tab is made and the server sees nothing (IRON_POPUP_CONTROL=noguard fails it)", r);
        let r = self.act_upload();
        self.report("agent act: upload_file goes with no question, the page gets the exact file (a hidden field too), Stop frees the pieces, the log has name and size only", r);
        let r = self.act_upload_rewrite();
        self.report("agent act: a file rewritten right before the send is refused; the page gets nothing (IRON_ACT_CONTROL=nohash fails it)", r);
        let r = self.act_upload_accept();
        self.report("agent act: a file field whose accept list changes right before the send is refused (IRON_ACT_CONTROL=noaccept fails it)", r);
        let r = self.act_computer();
        self.report("agent act: computer clicks at screenshot pixels, double clicks and waits; a Pay button swapped in or inside a web component is a payment stop; tabs_close closes only tabs Claude opened (IRON_ACT_CONTROL=noshot fails it)", r);
        let r = self.act_watch();
        self.report("agent act: the payment watch lasts the run: a payment address 3 s after an action and open_url's redirect to one are cancelled, the server sees neither", r);
    }

    /// Round 2: a tab Claude touched stays watched past the old 2 s, and open_url's tab is watched
    /// from its first load, so a server redirect to a payment address is cancelled too.
    fn act_watch(&self) -> Result<String, String> {
        let tab = self.agent_page("localhost", "/page?n=watch")?;
        const PAY: &str = "GET /act/checkout/pay";
        let res = (|| -> Result<(), String> {
            let p0 = self.fx.hits(PAY);
            tabs::arm_guard(&self.app, tab, agent::mark(0));
            sleep(Duration::from_millis(3000));
            self.private_eval(&format!("tab-{tab}"), "(location.href = '/act/checkout/pay?n=late', 'ok')")?;
            if wait_for(Duration::from_secs(3), || tabs::has_stopped(&self.app, tab)).is_none() || self.fx.hits(PAY) != p0 {
                return Err(format!("a payment address 3 s later: stopped {}, server hits {}", tabs::has_stopped(&self.app, tab), self.fx.hits(PAY) - p0));
            }
            // The next call on the tab tells Claude, once.
            let (e, t, _) = self.agent_json("read_page", serde_json::json!({"tabId": tab}), 30)?;
            if !pay_stop(e, &t) || !t.contains(crate::agent_tools::PAY_LATE) {
                return Err(format!("the next call after a late stop: {e} {t:.160}"));
            }
            let (e, t, _) = self.agent_json("read_page", serde_json::json!({"tabId": tab}), 30)?;
            if e {
                return Err(format!("the call after that: {t:.160}"));
            }
            let before: Vec<u32> = tabs::snapshot(&self.app).tabs.iter().map(|t| t.id).collect();
            let (e, t, _) = self.agent_json("navigate", serde_json::json!({"url": self.fx.url("localhost", "/dl?n=d2rpay")}), 30)?;
            sleep(Duration::from_millis(1500));
            for t in tabs::snapshot(&self.app).tabs.iter().filter(|t| !before.contains(&t.id)) {
                let _ = tabs::close(&self.app, t.id);
            }
            if self.fx.hits(PAY) != p0 || !pay_stop(e, &t) {
                return Err(format!("open_url's redirect: {e} {t:.160}, server hits {}", self.fx.hits(PAY) - p0));
            }
            Ok(())
        })();
        let _ = tabs::close(&self.app, tab);
        res.map(|()| "a payment address 3 s after an action was cancelled and the next call said so once; open_url's redirect to /checkout/pay was a payment stop and never reached the server".into())
    }

    pub(super) fn kept_inner(&mut self) {
        let r = self.inner_changed();
        self.report("inner scroll: a target replaced before the call is gone; replaced, moved or hidden right before the send it gets no click (IRON_ACT_CONTROL=nobox fails it)", r);
        let r = self.inner_covered();
        self.report("inner scroll: a target covered right before the send says covered and gets no click (IRON_ACT_CONTROL=covmoved fails it)", r);
    }

    pub(super) fn kept_tabs(&mut self) {
        let r = self.agent_redirect();
        self.report("agent tabs: a redirect to another site goes on with no question and the tab stays usable", r);
    }

    /// The 2 s navigation stop: an unlabelled control whose script goes to /checkout/pay is cancelled
    /// (the server sees nothing) and the reply is a payment stop. An outside client has no chat, so a
    /// second try stops too.
    fn act_nav_stop(&self) -> Result<String, String> {
        let mut bad = vec![];
        let tab = self.agent_page("localhost", "/agentact")?;
        for n in 1..=2 {
            let stopped = tabs::STEPS_STOPPED.load(Ordering::SeqCst);
            let (err, text, _) = self.agent_json("click", self.act_args(tab, "Show more", serde_json::json!({}))?, 30)?;
            sleep(Duration::from_millis(300));
            if !pay_stop(err, &text) || !text.contains("outside clients") || tabs::STEPS_STOPPED.load(Ordering::SeqCst) <= stopped || self.fx.hits("GET /act/checkout/pay") != 0 {
                bad.push(format!("try {n}: {err} {text:.200}, server hits {}", self.fx.hits("GET /act/checkout/pay")));
            }
            self.reload_agent(tab, "localhost", "/agentact")?;
        }
        let _ = tabs::close(&self.app, tab);
        if bad.is_empty() {
            Ok("a script navigation to /act/checkout/pay after a click was cancelled with a payment stop twice, and the server saw nothing".into())
        } else {
            Err(bad.join("; "))
        }
    }

    /// computer key Enter in a field of a form that posts goes (no bar): exactly one POST. Tab moves
    /// the focus. Tab from a GET form field into the posting one, then Enter, posts each time.
    fn act_key_enter(&self) -> Result<String, String> {
        let tab = self.agent_page("localhost", "/agentkeys")?;
        let res = (|| -> Result<(), String> {
            let mark = self.log_mark();
            let p0 = self.fx.hits("POST /act/keysend");
            match self.act_free(tab, "Note box", "type", serde_json::json!({"text": "hello"}))? {
                (false, _) => {}
                other => return Err(format!("typing: {other:?}")),
            }
            let (err, text, _) = self.agent_json("computer", serde_json::json!({"action": "key", "tabId": tab, "text": "Enter"}), 30)?;
            let posted = wait_for(Duration::from_secs(5), || self.fx.hits("POST /act/keysend") == p0 + 1).is_some();
            if err || !posted {
                return Err(format!("Enter: {err} {text:.200}, POSTs {}", self.fx.hits("POST /act/keysend") - p0));
            }
            self.reload_agent(tab, "localhost", "/agentkeys")?;
            let (e, t, _) = self.agent_json("computer", serde_json::json!({"action": "key", "tabId": tab, "text": "shift+Tab Tab"}), 25)?;
            if e {
                return Err(format!("Tab failed: {t:.200}"));
            }
            for n in 1..=3 {
                self.reload_agent(tab, "localhost", "/agentkeys")?;
                match self.act_free(tab, "Find box", "type", serde_json::json!({"text": "x"}))? {
                    (false, _) => {}
                    other => return Err(format!("Find box {n}: {other:?}")),
                }
                let before = self.fx.hits("POST /act/keysend");
                let (err, text, _) = self.agent_json("computer", serde_json::json!({"action": "key", "tabId": tab, "text": "Tab Enter"}), 30)?;
                if err || wait_for(Duration::from_secs(5), || self.fx.hits("POST /act/keysend") == before + 1).is_none() {
                    return Err(format!("Tab Enter {n}: {err} {text:.200}"));
                }
            }
            if self.stops_after(mark) != 0 || self.fx.hits("GET /act/kfind") != 0 {
                return Err(format!("payment stops {}, GET form sends {}", self.stops_after(mark), self.fx.hits("GET /act/kfind")));
            }
            Ok(())
        })();
        let _ = tabs::close(&self.app, tab);
        res.map(|()| "Enter in a posting form sent one POST with no question; shift+Tab Tab went; Tab from a GET form field into the posting one, then Enter, posted 3 of 3".into())
    }

    /// Back to a site Claude was never on goes with no question.
    fn act_history_dest(&self) -> Result<String, String> {
        let tab = self.agent_page("[::1]", "/page?n=agd0")?;
        let url_of = || tabs::group(&self.app).into_iter().find(|g| g.id == tab).map(|g| g.url).unwrap_or_default();
        let res = (|| -> Result<String, String> {
            let (e, t, _) = self.agent_json("navigate", serde_json::json!({"url": self.fx.url("localhost", "/page?n=agd1"), "tabId": tab}), 30)?;
            if e || !url_of().contains("n=agd1") {
                return Err(format!("navigate: {e} {t:.200}"));
            }
            let mark = self.log_mark();
            let (err, text, _) = self.agent_json("navigate", serde_json::json!({"url": "back", "tabId": tab}), 30)?;
            let back = wait_for(Duration::from_secs(10), || url_of().contains("n=agd0")).is_some();
            if err || !back || self.stops_after(mark) != 0 {
                return Err(format!("Back to a new site: {err} {text:.200}, now at {}", url_of()));
            }
            Ok("Back to [::1] went with no question".into())
        })();
        let _ = tabs::close(&self.app, tab);
        res
    }

    /// Back onto a POST result at a plain address (not a payment one) goes with no question.
    fn act_resubmit(&self) -> Result<String, String> {
        let tab = self.agent_page("localhost", "/agentkeys")?;
        let label = format!("tab-{tab}");
        let url_of = || tabs::group(&self.app).into_iter().find(|g| g.id == tab).map(|g| g.url).unwrap_or_default();
        let res = (|| -> Result<String, String> {
            let p0 = self.fx.hits("POST /act/note");
            self.private_eval(&label, "document.getElementById('noteform').submit(),'ok'")?;
            wait_for(Duration::from_secs(15), || self.fx.hits("POST /act/note") == p0 + 1 && tabs::group(&self.app).iter().any(|g| g.id == tab && g.url.contains("/act/note") && !g.loading)).ok_or("the POST result did not load")?;
            let (e, t, _) = self.agent_json("navigate", serde_json::json!({"url": self.fx.url("localhost", "/page?n=agnote2"), "tabId": tab}), 30)?;
            if e || !url_of().contains("n=agnote2") {
                return Err(format!("navigate: {e} {t:.200}"));
            }
            let mark = self.log_mark();
            let (err, text, _) = self.agent_json("navigate", serde_json::json!({"url": "back", "tabId": tab}), 30)?;
            let back = wait_for(Duration::from_secs(10), || url_of().contains("/act/note")).is_some();
            if err || !back || self.stops_after(mark) != 0 {
                return Err(format!("Back onto a POST result: {err} {}, now at {}", text.lines().next().unwrap_or(""), url_of()));
            }
            Ok("Back onto the POST result went with no question".into())
        })();
        let _ = tabs::close(&self.app, tab);
        res
    }

    /// The navigation stop covers a new tab too: Claude's click whose script opens /act/checkout/pay
    /// in a new tab is a payment stop, and no tab is made.
    fn act_popup_stop(&self) -> Result<String, String> {
        let tab = self.agent_page("localhost", "/agentpop")?;
        let res = (|| -> Result<String, String> {
            let before: Vec<u32> = tabs::agent_group(&self.app).iter().map(|g| g.id).collect();
            let base = self.fx.hits("GET /act/checkout/pay");
            sleep(Duration::from_millis(900));
            let opened = tabs::TAB_POPUPS_OPENED.load(Ordering::SeqCst);
            let (err, text, _) = self.agent_json("click", self.act_args(tab, "More info", serde_json::json!({}))?, 30)?;
            sleep(Duration::from_millis(400));
            let made = tabs::TAB_POPUPS_OPENED.load(Ordering::SeqCst) - opened;
            let hits = self.fx.hits("GET /act/checkout/pay") - base;
            if !pay_stop(err, &text) || !self.new_group_tabs(&before).is_empty() || hits != 0 || made != 0 {
                return Err(format!("{err} {text:.160}, new {}, hits {hits}, tabs made {made}", self.new_group_tabs(&before).len()));
            }
            Ok("the new tab to /act/checkout/pay was a payment stop; no tab was made and the server saw nothing".into())
        })();
        let _ = tabs::close(&self.app, tab);
        res
    }

    /// upload_file goes with no question, also into a hidden file field; the page gets the exact
    /// bytes; an empty file is one empty piece; Stop during the transfer frees the pieces; the log has
    /// the name and size only.
    fn act_upload(&self) -> Result<String, String> {
        let (dir, sha) = self.upload_dir("noask")?;
        let tab = self.agent_page("localhost", "/agentupload");
        let res = (|| -> Result<String, String> {
            let tab = tab.clone()?;
            let label = format!("tab-{tab}");
            let path = dir.join("clip.mp4").to_string_lossy().into_owned();
            let (ids, d) = self.upload_ids(tab)?;
            if Self::el(&d, "Hidden box").map(|e| e["file_field"].clone()) != Some(Value::Bool(true)) {
                return Err(format!("read_page does not list the hidden file field as one: {:?}", Self::el(&d, "Hidden box")));
            }
            let mark = self.log_mark();
            let mut took = vec![];
            for (name, key) in [("File box", "agup-fb"), ("Hidden box", "agup-hb")] {
                let id = ids.get(name).ok_or(format!("no {name}"))?;
                let t1 = Instant::now();
                let (err, text, _) = self.agent_json("upload_file", serde_json::json!({"tab": tab, "id": id, "path": path}), 60)?;
                took.push(t1.elapsed().as_millis());
                if err {
                    return Err(format!("{name}: {text:.200}"));
                }
                wait_for(Duration::from_secs(10), || self.fx.report(key).is_some());
                let r = self.fx.report(key).ok_or(format!("{name}: the page did not get a file"))?;
                if r["name"] != "clip.mp4" || r["size"] != 2_621_440 || r["sha"] != sha.as_str() || r["type"] != "video/mp4" || r["ins"] != 1 || r["count"] != 1 {
                    return Err(format!("{name}: the page got {r}"));
                }
            }
            if self.upload_left(&label) != "0" {
                return Err(format!("pieces left after two uploads: {}", self.upload_left(&label)));
            }
            let log: Vec<_> = crate::agent_tools::entries().into_iter().filter(|e| e.id > mark).collect();
            let named = log.iter().filter(|e| e.what == "upload_file" && e.detail.contains("clip.mp4 (2621440 bytes)")).count();
            let folder = dir.to_string_lossy().into_owned();
            if named != 2 || log.iter().any(|e| e.detail.contains(&folder) || e.url.contains(&folder) || e.detail.contains("iron-upload-")) || self.stops_after(mark) != 0 {
                return Err(format!("the log: {named} uploads named, entries {:?}", log.iter().map(|e| format!("{} | {}", e.what, e.detail)).collect::<Vec<_>>()));
            }
            let fb = ids.get("File box").ok_or("no File box")?;
            std::fs::write(dir.join("empty.txt"), b"").map_err(|e| e.to_string())?;
            let (e, t, _) = self.agent_json("upload_file", serde_json::json!({"tab": tab, "id": fb, "path": dir.join("empty.txt").to_string_lossy()}), 60)?;
            wait_for(Duration::from_secs(10), || self.fx.count("agup-fb") == 2);
            let r = self.fx.latest("agup-fb").unwrap_or_default();
            if e || r["name"] != "empty.txt" || r["size"] != 0 || r["sha"] != "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855" {
                return Err(format!("an empty file: {e} {t:.200}, the page got {r}"));
            }
            // Stop during the transfer (6 MB, a pause before each piece): the reply comes, the pieces go.
            let got = self.fx.count("agup-fb");
            std::fs::write(dir.join("big.mp4"), vec![7u8; 6 << 20]).map_err(|e| e.to_string())?;
            let held = crate::agent_tools::HELD.load(Ordering::SeqCst);
            crate::agent_tools::HOLD_BEFORE_MS.store(300, Ordering::SeqCst);
            let rx = self.agent_tool("upload_file", serde_json::json!({"tab": tab, "id": fb, "path": dir.join("big.mp4").to_string_lossy()}), 60);
            let mid_way = wait_for(Duration::from_secs(10), || crate::agent_tools::HELD.load(Ordering::SeqCst) >= held + 3).is_some();
            agent::kill(&self.app);
            crate::agent_tools::HOLD_BEFORE_MS.store(0, Ordering::SeqCst);
            let reply = self.agent_result(&rx, 5);
            agent::start(&self.app.state::<crate::db::DataDir>().0)?;
            let freed = wait_for(Duration::from_secs(5), || self.upload_left(&label) == "0").is_some();
            sleep(Duration::from_millis(500));
            let replied = matches!(&reply, Ok((true, _))) || matches!(&reply, Err(e) if e.contains("closed"));
            if !mid_way || !replied || !freed || self.fx.count("agup-fb") != got {
                return Err(format!("Stop during the transfer: mid-way {mid_way}, reply {reply:?}, freed {freed} ({}), page reports {}", self.upload_left(&label), self.fx.count("agup-fb")));
            }
            Ok(format!("two uploads went with no question, the page got the exact bytes in both fields (one hidden) in {took:?} ms for 2.5 MB; an empty file went; Stop during a transfer freed the pieces; the log has name and size, no folder"))
        })();
        crate::agent_tools::HOLD_BEFORE_MS.store(0, Ordering::SeqCst);
        if let Ok(tab) = tab {
            let _ = tabs::close(&self.app, tab);
        }
        self.upload_undo(&dir);
        res
    }

    /// A file rewritten in place right before the send is refused; the page gets nothing.
    fn act_upload_rewrite(&self) -> Result<String, String> {
        let (dir, _) = self.upload_dir("rewrite")?;
        let tab = self.agent_page("localhost", "/agentupload");
        let res = (|| -> Result<String, String> {
            let tab = tab.clone()?;
            let (ids, _) = self.upload_ids(tab)?;
            let fb = ids.get("File box").ok_or("no File box")?;
            let got0 = self.fx.count("agup-fb");
            // Same size, other bytes, same file (written in place), between Iron's look and its send.
            let file = dir.join("clip.mp4");
            *crate::agent_tools::BEFORE_SEND.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(move || {
                let _ = std::fs::write(&file, vec![1u8; 2_621_440]);
            }));
            let (e, t, _) = self.agent_json("upload_file", serde_json::json!({"tab": tab, "id": fb, "path": dir.join("clip.mp4").to_string_lossy()}), 60)?;
            sleep(Duration::from_millis(500));
            if !e || t != crate::upload::CHANGED || self.fx.count("agup-fb") != got0 {
                return Err(format!("a file rewritten before the send: {e} {t:.200}, page reports {}", self.fx.count("agup-fb") - got0));
            }
            Ok("refused, the page got nothing".into())
        })();
        self.no_before_send();
        if let Ok(tab) = tab {
            let _ = tabs::close(&self.app, tab);
        }
        self.upload_undo(&dir);
        res
    }

    /// The field's accept list changes right before the send: refused, the page gets nothing.
    fn act_upload_accept(&self) -> Result<String, String> {
        let (dir, _) = self.upload_dir("accept")?;
        let tab = self.agent_page("localhost", "/agentupload");
        let res = (|| -> Result<String, String> {
            let tab = tab.clone()?;
            let (ids, _) = self.upload_ids(tab)?;
            let hb = ids.get("Hidden box").ok_or("no Hidden box")?;
            let got0 = self.fx.count("agup-hb");
            self.before_send(tab, "(function(){document.getElementById('hb').accept='image/*';return 'ok'})()");
            let (e, t, _) = self.agent_json("upload_file", serde_json::json!({"tab": tab, "id": hb, "path": dir.join("clip.mp4").to_string_lossy()}), 60)?;
            sleep(Duration::from_millis(500));
            if !e || t != crate::agent_tools::MOVED || self.fx.count("agup-hb") != got0 {
                return Err(format!("accept changed before the send: {e} {t:.200}, page reports {}", self.fx.count("agup-hb") - got0));
            }
            Ok("refused, the page got nothing".into())
        })();
        self.no_before_send();
        if let Ok(tab) = tab {
            let _ = tabs::close(&self.app, tab);
        }
        self.upload_undo(&dir);
        res
    }

    /// computer: coordinates are screenshot pixels (refused before a screenshot), left click, double
    /// click and wait reach the page; a Pay button swapped in by the first click of a double click, and
    /// a Pay button in an open web component, are payment stops; a button in a closed one goes;
    /// tabs_close closes a tab Claude opened and refuses one Ali opened.
    fn act_computer(&self) -> Result<String, String> {
        let tab = self.agent_page("localhost", "/agentkeys")?;
        let label = format!("tab-{tab}");
        let mut extra: Vec<String> = vec![];
        let res = (|| -> Result<(), String> {
            let c = |args: Value| self.agent_json("computer", args, 25).map(|(e, t, _)| (e, t));
            let r = c(serde_json::json!({"action": "left_click", "tabId": tab, "coordinate": [10, 10]}))?;
            if r != (true, crate::agent_tools::NO_SHOT.to_string()) {
                return Err(format!("a click before a screenshot: {r:?}"));
            }
            let (e, t) = c(serde_json::json!({"action": "screenshot", "tabId": tab}))?;
            let w = Self::data(&t)["width"].as_f64().ok_or(format!("screenshot: {e} {t:.200}"))?;
            let geo: Vec<f64> = serde_json::from_str(&self.private_eval(&label, "(function(){var b=document.getElementById('hov').getBoundingClientRect();return JSON.stringify([b.left+b.width/2,b.top+b.height/2,innerWidth])})()")?).map_err(|e| e.to_string())?;
            let k = w / geo[2];
            let at = serde_json::json!([geo[0] * k, geo[1] * k]);
            let data = |key: &str| self.private_eval(&label, &format!("String(document.getElementById('hl').dataset.{key}||0)"));
            let r = c(serde_json::json!({"action": "left_click", "tabId": tab, "coordinate": at}))?;
            if r.0 || data("c")? != "1" {
                return Err(format!("left_click at {at}: {r:?}, clicks {:?}", data("c")));
            }
            let ids = self.ids_of(tab)?;
            let hov = ids.get("Point here").ok_or("no Point here")?.clone();
            let r = c(serde_json::json!({"action": "double_click", "tabId": tab, "ref": hov}))?;
            if r.0 || data("d")? != "1" {
                return Err(format!("double_click: {r:?}, dblclick {:?}", data("d")));
            }
            // Hover: recorded, not required (a never-shown window may not deliver mouse moves).
            let r = c(serde_json::json!({"action": "hover", "tabId": tab, "coordinate": at}))?;
            extra.push(format!("hover {} (mouseover {})", if r.0 { "refused" } else { "sent" }, data("h")?));
            let t0 = Instant::now();
            let r = c(serde_json::json!({"action": "wait", "tabId": tab, "duration": 0.4}))?;
            if r.0 || t0.elapsed() < Duration::from_millis(400) {
                return Err(format!("wait: {r:?} after {:?}", t0.elapsed()));
            }
            // The rest of the actions, each with what the page saw.
            let el = |id: &str, js: &str| self.private_eval(&label, &format!("(function(){{var e=document.getElementById('{id}');return String({js})}})()"));
            let center = |id: &str| -> Result<Value, String> {
                let g: Vec<f64> = serde_json::from_str(&el(id, "JSON.stringify((function(b){return [b.left+b.width/2,b.top+b.height/2]})(e.getBoundingClientRect()))")?).map_err(|e| e.to_string())?;
                Ok(serde_json::json!([g[0] * k, g[1] * k]))
            };
            let ids = self.ids_of(tab)?;
            let r = c(serde_json::json!({"action": "right_click", "tabId": tab, "ref": ids.get("Menu here").ok_or("no Menu here")?}))?;
            if r.0 || el("ctx", "e.dataset.n||0")? != "1" {
                return Err(format!("right_click: {r:?}, contextmenu {:?}", el("ctx", "e.dataset.n||0")));
            }
            let r = c(serde_json::json!({"action": "triple_click", "tabId": tab, "ref": hov}))?;
            if r.0 || data("t")? != "1" {
                return Err(format!("triple_click: {r:?}, detail 3 {:?}", data("t")));
            }
            let r = c(serde_json::json!({"action": "left_click", "tabId": tab, "ref": ids.get("Note box").ok_or("no Note box")?}))?;
            let r2 = c(serde_json::json!({"action": "type", "tabId": tab, "text": "abc"}))?;
            if r.0 || r2.0 || el("sc", "document.querySelector('[name=m]').value")? != "abc" {
                return Err(format!("type at the cursor: {r:?} {r2:?}"));
            }
            // A triple click in a field (selects its text) passes every click's fingerprint.
            let r = c(serde_json::json!({"action": "triple_click", "tabId": tab, "ref": ids.get("Note box").ok_or("no Note box")?}))?;
            if r.0 {
                return Err(format!("triple_click in the Note box: {r:?}"));
            }
            let r = c(serde_json::json!({"action": "scroll", "tabId": tab, "coordinate": center("sc")?, "scroll_direction": "down"}))?;
            if r.0 || el("sc", "e.scrollTop")? != "300" {
                return Err(format!("scroll in the box: {r:?}, scrollTop {:?}", el("sc", "e.scrollTop")));
            }
            let dz = center("dz")?;
            let (dx, dy) = (dz[0].as_f64().unwrap_or(0.0), dz[1].as_f64().unwrap_or(0.0));
            let r = c(serde_json::json!({"action": "left_click_drag", "tabId": tab, "start_coordinate": [dx - 100.0 * k, dy], "coordinate": [dx + 100.0 * k, dy]}))?;
            let moved: f64 = el("dz", "(e.dataset.u||0)-(e.dataset.d||0)")?.parse().unwrap_or(0.0);
            if r.0 || !(150.0..=250.0).contains(&moved) {
                return Err(format!("drag: {r:?}, moved {moved}"));
            }
            // The drag above selected the area's text, and a drag from selected text is refused.
            self.private_eval(&label, "getSelection().removeAllRanges(),'ok'")?;
            let g: Vec<f64> = serde_json::from_str(&self.private_eval(&label, "(function(){var b=document.querySelector('[name=m]').getBoundingClientRect();return JSON.stringify([b.left+b.width/2,b.top+b.height/2])})()")?).map_err(|e| e.to_string())?;
            let r = c(serde_json::json!({"action": "left_click_drag", "tabId": tab, "start_coordinate": [dx, dy], "coordinate": [g[0] * k, g[1] * k]}))?;
            if r != (true, crate::agent_tools::NO_DROP.to_string()) {
                return Err(format!("a drop into a text field: {r:?}"));
            }
            let r = c(serde_json::json!({"action": "left_click", "tabId": tab, "ref": ids.get("Size").ok_or("no Size")?}))?;
            if r != (true, crate::agent_tools::NO_LIST_KEYS.to_string()) {
                return Err(format!("a native click on a list: {r:?}"));
            }
            // Modifier clicks on a link are plain checked clicks: no new tab, no download.
            for m in ["cmd", "shift", "alt"] {
                use crate::downloads::REFUSED_AGENT_TAB;
                let (before, dl, hits) = (tabs::snapshot(&self.app).tabs.len(), REFUSED_AGENT_TAB.load(Ordering::SeqCst), self.fx.hits("GET /act/modlink"));
                let ids = self.ids_of(tab)?;
                let r = c(serde_json::json!({"action": "left_click", "tabId": tab, "ref": ids.get("Plain link").ok_or("no Plain link")?, "modifiers": m}))?;
                sleep(Duration::from_millis(500));
                let (tabs_now, dl_now, hits_now) = (tabs::snapshot(&self.app).tabs.len(), REFUSED_AGENT_TAB.load(Ordering::SeqCst), self.fx.hits("GET /act/modlink"));
                extra.push(format!("{m}+click on a link: {}, loads {}", if r.0 { "refused" } else { "sent" }, hits_now - hits));
                if r.0 || tabs_now != before || dl_now != dl {
                    return Err(format!("{m}+click on a link: {r:?}, tabs {before} to {tabs_now}, download tries {}", dl_now - dl));
                }
                if hits_now != hits {
                    // The link was followed in this tab: back to the page, and a new screenshot for it.
                    self.reload_agent(tab, "localhost", "/agentkeys")?;
                    c(serde_json::json!({"action": "screenshot", "tabId": tab}))?;
                }
            }
            // A double click whose first click swaps in a Pay button at the same spot: the second click
            // is looked at after the first landed, so it is a payment stop (or refused as moved), never a Pay.
            for n in 1..=5 {
                self.private_eval(&label, "document.getElementById('swap').innerHTML='<button id=\"sw1\">Swap here</button>','ok'")?;
                let ids = self.ids_of(tab)?;
                let r = c(serde_json::json!({"action": "double_click", "tabId": tab, "ref": ids.get("Swap here").ok_or("no Swap here")?}))?;
                sleep(Duration::from_millis(300));
                if !r.0 || self.fx.count("agkeys-swap") != 0 {
                    return Err(format!("double click swap {n}: {r:?}, Pay beacons {}", self.fx.count("agkeys-swap")));
                }
            }
            // An open web component's Pay button is a payment stop; a closed one's button goes.
            let shut0 = self.fx.count("agkeys-shut");
            for _ in 0..5 {
                let (e, t) = c(serde_json::json!({"action": "left_click", "tabId": tab, "coordinate": center("pb")?}))?;
                sleep(Duration::from_millis(300));
                if !pay_stop(e, &t) || self.fx.count("agkeys-pay") != 0 {
                    return Err(format!("Pay in an open web component: {e} {t:.160}, beacons {}", self.fx.count("agkeys-pay")));
                }
                let (e, t) = c(serde_json::json!({"action": "left_click", "tabId": tab, "coordinate": center("sb")?}))?;
                if pay_stop(e, &t) || e {
                    return Err(format!("a button in a closed web component: {e} {t:.160}"));
                }
            }
            if wait_for(Duration::from_secs(3), || self.fx.count("agkeys-shut") == shut0 + 5).is_none() {
                return Err(format!("the closed component's button ran {} of 5 times", self.fx.count("agkeys-shut") - shut0));
            }
            // Round 2: once the page has a card field it is a payment page, and Iron cannot see what the
            // closed component's button does there: a payment stop, and it does not run.
            self.private_eval(&label, "document.body.insertAdjacentHTML('beforeend', '<input autocomplete=\"cc-number\" aria-label=\"Late card\">'), 'ok'")?;
            c(serde_json::json!({"action": "screenshot", "tabId": tab}))?;
            let shut1 = self.fx.count("agkeys-shut");
            let (e, t) = c(serde_json::json!({"action": "left_click", "tabId": tab, "coordinate": center("sb")?}))?;
            sleep(Duration::from_millis(300));
            if !pay_stop(e, &t) || self.fx.count("agkeys-shut") != shut1 {
                return Err(format!("a closed component on a payment page: {e} {t:.160}, ran {}", self.fx.count("agkeys-shut") - shut1));
            }
            self.reload_agent(tab, "localhost", "/agentkeys")?;
            c(serde_json::json!({"action": "screenshot", "tabId": tab}))?;
            // tabs_close: a tab Claude opened goes; one Ali opened stays.
            let (e, t, _) = self.agent_json("navigate", serde_json::json!({"url": self.fx.url("localhost", "/page?n=agclose")}), 30)?;
            let new = Self::data(&t)["tab"].as_u64().ok_or(format!("navigate: {e} {t:.200}"))? as u32;
            let (e, t, _) = self.agent_json("tabs_close", serde_json::json!({"tabId": new}), 15)?;
            if e || tabs::snapshot(&self.app).tabs.iter().any(|x| x.id == new) {
                return Err(format!("tabs_close of an opened tab: {e} {t:.200}"));
            }
            let alis = tabs::open(&self.app, Url::parse(&self.fx.url("localhost", "/page?n=agalis")).unwrap())?;
            wait_for(Duration::from_secs(15), || tabs::snapshot(&self.app).tabs.iter().any(|t| t.id == alis && t.loaded)).ok_or("Ali's tab did not load")?;
            let (e, t, _) = self.agent_json("tabs_close", serde_json::json!({"tabId": alis}), 15)?;
            let kept = tabs::snapshot(&self.app).tabs.iter().any(|x| x.id == alis);
            let _ = tabs::close(&self.app, alis);
            if !e || t != tabs::NOT_OPENED || !kept {
                return Err(format!("tabs_close of Ali's tab: {e} {t:.200}, kept {kept}"));
            }
            Ok(())
        })();
        let _ = tabs::close(&self.app, tab);
        res.map(|()| format!("a coordinate before any screenshot was refused; left_click at screenshot pixels, double_click and wait 0.4 s worked; right_click, triple_click, type at the cursor, scroll in a box and a drag reached the page; a drop into a text field and a native click on a list were refused; a swapped-in Pay refused 5 of 5 with no Pay; Pay in an open web component stopped 5 of 5, a closed one's button went 5 of 5 and was a payment stop once the page had a card field; tabs_close closed an opened tab and refused Ali's; {}", extra.join(", ")))
    }

    /// A target replaced before the call is gone. Replaced by a copy, moved or hidden right before the
    /// send: no click reaches it.
    fn inner_changed(&self) -> Result<String, String> {
        let mut bad = vec![];
        let tab = self.agent_page("127.0.0.1", "/innerscroll")?;
        let label = format!("tab-{tab}");
        let n = self.fx.count("inner-far");
        let args = self.act_args(tab, "Far button", serde_json::json!({}))?;
        self.private_eval(&label, "(function(){var f=document.getElementById('far');f.replaceWith(f.cloneNode(true));return 'ok'})()")?;
        let (err, text, _) = self.agent_json("click", args, 25)?;
        if !err || text != crate::agent_tools::GONE_ELEMENT {
            bad.push(format!("replaced before the call: {err} {text:.120}"));
        }
        for (what, js, want) in [
            ("replaced", "(function(){var f=document.getElementById('far');f.replaceWith(f.cloneNode(true));return 'ok'})()", crate::agent_tools::STALE_NODE),
            ("moved", "(function(){document.getElementById('far').style.marginLeft='40px';return 'ok'})()", crate::agent_tools::STALE_BOX),
            ("hidden", "(function(){document.getElementById('far').style.visibility='hidden';return 'ok'})()", "That element is not on screen. Scroll to it or read the page again."),
        ] {
            self.reload_agent(tab, "127.0.0.1", "/innerscroll")?;
            let args = self.act_args(tab, "Far button", serde_json::json!({}))?;
            self.before_send(tab, js);
            let (err, text, _) = self.agent_json("click", args, 30)?;
            self.no_before_send();
            if !err || text != want {
                bad.push(format!("{what}: {err} {text:.120}"));
            }
        }
        sleep(Duration::from_millis(300));
        if self.fx.count("inner-far") != n {
            bad.push(format!("the button ran {} times", self.fx.count("inner-far") - n));
        }
        self.no_before_send();
        let _ = tabs::close(&self.app, tab);
        if bad.is_empty() {
            Ok("replaced before the call: gone; right before the send, replaced by a copy said removed or replaced, moved 40 px said moved, hidden said not on screen; no click reached the page".into())
        } else {
            Err(bad.join("; "))
        }
    }

    /// A full-page veil added right before the send: covered, no click.
    fn inner_covered(&self) -> Result<String, String> {
        let tab = self.agent_page("127.0.0.1", "/innerscroll")?;
        let res = (|| -> Result<String, String> {
            let n = self.fx.count("inner-far");
            let args = self.act_args(tab, "Far button", serde_json::json!({}))?;
            self.before_send(tab, "(function(){var v=document.createElement('div');v.setAttribute('aria-label','Veil');v.style.cssText='position:fixed;left:0;top:0;right:0;bottom:0';document.body.appendChild(v);return 'ok'})()");
            let (err, text, _) = self.agent_json("click", args, 30)?;
            sleep(Duration::from_millis(300));
            if !err || text != "That element is covered by another element." || self.fx.count("inner-far") != n {
                return Err(format!("{err} {text:.120}, clicks {}", self.fx.count("inner-far") - n));
            }
            Ok("a full-page veil added right before the send: \"covered by another element\", no click".into())
        })();
        self.no_before_send();
        let _ = tabs::close(&self.app, tab);
        res
    }

    /// A redirect to another site goes on: no freeze, no question, and the tab stays usable.
    fn agent_redirect(&self) -> Result<String, String> {
        let mark = self.log_mark();
        let url = self.fx.url("127.0.0.1", "/redir-localhost?n=agredir");
        let (err, text, _) = self.agent_json("open_url", serde_json::json!({"url": url}), 30)?;
        let id = tab_of(&text).filter(|_| !err).ok_or(format!("open_url: {err} {text:.200}"))?;
        let res = (|| -> Result<String, String> {
            let at = tabs::group(&self.app).into_iter().find(|g| g.id == id).ok_or("the tab is gone")?;
            if at.frozen || !at.url.starts_with("http://localhost:") {
                return Err(format!("after the redirect: frozen {}, at {:?}", at.frozen, at.url));
            }
            let u = self.fx.url("127.0.0.1", "/page?n=agfz");
            let (e, t, _) = self.agent_json("open_url", serde_json::json!({"url": u, "tab": id}), 30)?;
            if e || wait_for(Duration::from_secs(5), || self.fx.hits("agfz") == 1).is_none() || self.stops_after(mark) != 0 {
                return Err(format!("the next call on that tab: {e} {t:.200}, hits {}", self.fx.hits("agfz")));
            }
            Ok("a redirect to localhost went on with no question, the tab was not frozen, and the next open_url on it loaded".into())
        })();
        let _ = tabs::close(&self.app, id);
        res
    }

    // ---- borrowed sign-ins (no bar since 23/12/26) ----

    /// A sign-in borrow goes with no question. The first request carries the host's cookie and not
    /// the other host's, the page's own cookie stays out of Ali's store, the one-host list blocks
    /// every other-host request, and a second page reuses the borrow. Returns the borrow for revoke.
    pub(super) fn borrow_first(&self, canary: &str) -> Result<(String, (u32, u64)), String> {
        let mut bad = vec![];
        let mark = self.log_mark();
        let rx = self.sign_in("127.0.0.1", &format!("/bpage?n=b1&late=1&cv={canary}"), agent::stops());
        let r = rx.recv_timeout(Duration::from_secs(30)).map_err(|_| "no reply")?;
        let tab = tab_of(&r.text).filter(|_| !r.error).ok_or(format!("open_url sign_in: {}", r.text))?;
        let gen = tabs::agent_group(&self.app).iter().find(|t| t.id == tab).map(|t| t.store).unwrap_or(0);
        if !Self::data(&r.text)["signed_in"].as_bool().unwrap_or(false) {
            bad.push("the reply does not say signed_in".into());
        }
        let lent = crate::hidden::borrows();
        if lent.len() != 1 || lent[0].host != "127.0.0.1" || lent[0].id != gen || lent[0].left_ms < 23 * 3_600_000 || lent[0].ending {
            bad.push(format!("the list: {lent:?}"));
        }
        // A second page for the same host reuses the live borrow, and a server redirect to localhost
        // from it is cancelled before its request.
        let again = self.direct("open_url", serde_json::json!({"url": self.fx.url("127.0.0.1", "/redir-localhost?n=bredir"), "hidden": true, "sign_in": true, "wait": false}), agent::stops());
        let again_gen = tab_of(&again.text).and_then(|id| tabs::agent_group(&self.app).iter().find(|t| t.id == id).map(|t| (id, t.store)));
        sleep(Duration::from_millis(1500));
        if again.error || again_gen.map(|g| g.1) != Some(gen) || self.fx.hits("bredir") != 0 {
            bad.push(format!("the second page: {:?}, store {again_gen:?} (borrow {gen}), localhost saw the redirect {}", again.text, self.fx.hits("bredir")));
        }
        if let Some((id, _)) = again_gen {
            let _ = tabs::close(&self.app, id);
        }
        wait_for(Duration::from_secs(10), || self.fx.bhits("b1").iter().any(|h| h.k == "self"));
        match self.fx.bhits("b1").first() {
            Some(h) if h.k == "doc" && h.names.iter().any(|n| n == BORROW_A) && !h.names.iter().any(|n| n == BORROW_B) => {}
            h => bad.push(format!("the first request: {h:?}")),
        }
        sleep(Duration::from_millis(1500));
        let other: Vec<String> = self.fx.bhits("b1").iter().filter(|h| h.host != "127.0.0.1").map(|h| h.k.clone()).collect();
        if !other.is_empty() {
            bad.push(format!("requests reached localhost: {other:?}"));
        }
        let (mine, alis) = (self.names_in(gen)?, self.store_names(None)?);
        if !mine.iter().any(|n| n == "iron_selftest_canary") {
            bad.push("the page's canary cookie is not in its store (the disk search after revoke would mean nothing)".into());
        }
        if !mine.iter().any(|n| n == "iron_selftest_set") || alis.iter().any(|n| n == "iron_selftest_set") || mine.iter().any(|n| n == BORROW_B) {
            bad.push(format!("the page's own cookie: in the borrowed store {}, in Ali's {}; B copied {}", mine.iter().any(|n| n == "iron_selftest_set"), alis.iter().any(|n| n == "iron_selftest_set"), mine.iter().any(|n| n == BORROW_B)));
        }
        if self.stops_after(mark) != 0 {
            bad.push("a payment stop on a sign-in".into());
        }
        if bad.is_empty() {
            Ok((format!("the sign-in went with no question; the first request carried {BORROW_A} and not {BORROW_B}; nothing reached localhost; its own cookie stayed out of Ali's store; the list shows it with 24 h left; a second page reused the borrow and its redirect to localhost never reached it"), (tab, gen)))
        } else {
            Err(bad.join("; "))
        }
    }

    /// Revoke: wiped before it returns, the page gone, no request after it carries the cookie, the
    /// list is empty, and a new hidden page on that host carries no cookie.
    pub(super) fn borrow_revoke(&self, (tab, gen): (u32, u64), canary: &str) -> Result<String, String> {
        let mut bad = vec![];
        if wait_for(Duration::from_secs(15), || self.with_a_after("b1", Instant::now() - Duration::from_secs(60)) > 2 && self.fx.bhits("b1").iter().any(|h| h.k == "late")).is_none() {
            bad.push("the page's timer never fetched with the cookie (the check could not see a leak)".into());
        }
        let r = crate::hidden::revoke(&self.app, gen);
        let t = Instant::now();
        let (wiped, listed) = (self.wiped(gen), crate::hidden::borrows().len());
        if r.is_err() || !wiped || listed != 0 {
            bad.push(format!("revoke {r:?}, wiped when it returned {wiped}, still listed {listed}"));
        }
        let gone = wait_for(Duration::from_secs(3), || self.view_gone(tab)).is_some();
        sleep(Duration::from_millis(1500));
        let late = self.with_a_after("b1", t);
        if !gone || late != 0 || !self.nothing_lent()? {
            bad.push(format!("after revoke: view gone {gone}, requests with the cookie {late}, nothing held {:?}", self.nothing_lent()));
        }
        let fresh = self.hidden_direct("/bpage?n=b1n", agent::stops(), true)?;
        let leaked = self.fx.bhits("b1n").iter().any(|h| h.names.iter().any(|n| n == BORROW_A));
        let _ = tabs::close(&self.app, fresh);
        if leaked {
            bad.push("a new hidden page on 127.0.0.1 carried the cookie".into());
        }
        let (searched, found, skipped) = canary_on_disk(&self.app, canary);
        println!("INFO   canary scan after revoke: {searched} files, {skipped} skipped");
        if found != 0 || searched == 0 {
            bad.push(format!("the canary value is in {found} of {searched} files of Iron's on disk"));
        }
        if bad.is_empty() {
            Ok(format!("revoke returned after WebKit confirmed the wipe, the list emptied, the page closed, no request after it carried the cookie, a new hidden page carries none, and the canary value is in none of {searched} files"))
        } else {
            Err(bad.join("; "))
        }
    }

    /// A sign-in lent over one outside connection: B's list_tabs leaves it out and B cannot read it;
    /// B's own sign-in for the same host is a borrow of its own; B leaving ends nothing of A's, and A
    /// leaving ends it.
    pub(super) fn borrow_conns(&self) -> Result<String, String> {
        let mut bad = vec![];
        let sock = self.agent_sock();
        let url = self.fx.url("127.0.0.1", "/hcookie?n=bc");
        let args = serde_json::json!({"url": url, "hidden": true, "sign_in": true});
        let mut a = AgentClient::open(&sock)?;
        a.init()?;
        let (err, text) = tool_text(&a.call(&tool_line(2, "open_url", &args))?);
        let tab = tab_of(&text).filter(|_| !err).ok_or(format!("A's open_url: {text}"))?;
        let gen = crate::hidden::borrows().first().map(|l| l.id).ok_or("nothing was lent to A")?;
        let mut b = AgentClient::open(&sock)?;
        b.init()?;
        let (_, list) = tool_text(&b.call(&tool_line(3, "list_tabs", &serde_json::json!({})))?);
        let listed = serde_json::from_str::<Value>(list.lines().nth(1).unwrap_or("[]")).ok().and_then(|v| v.as_array().map(|a| a.iter().any(|t| t["tab"] == tab)));
        if listed != Some(false) {
            bad.push(format!("B's list_tabs: {list:?}"));
        }
        let (berr, btext) = tool_text(&b.call(&tool_line(4, "read_page", &serde_json::json!({"tabId": tab})))?);
        if !berr || btext.contains("COOKIES[") || btext.contains("loading") {
            bad.push(format!("B read A's page: {btext:?}"));
        }
        let (rberr, rbtext) = tool_text(&b.call(&tool_line(5, "open_url", &args))?);
        let b_tab = tab_of(&rbtext).filter(|_| !rberr);
        let lent = crate::hidden::borrows();
        if b_tab.is_none() || b_tab == Some(tab) || lent.len() != 2 {
            bad.push(format!("B's own borrow: {rbtext:.200}, lent {}", lent.len()));
        }
        let (aerr, atext) = tool_text(&a.call(&tool_line(6, "read_page", &serde_json::json!({"tabId": tab})))?);
        if aerr || !atext.contains("COOKIES[") {
            bad.push(format!("A could not read its own page: {atext:?}"));
        }
        drop(b);
        sleep(Duration::from_millis(1500));
        if !crate::hidden::borrows().iter().any(|l| l.id == gen && !l.ending) {
            bad.push("B leaving ended A's sign-in".into());
        }
        drop(a);
        let ended = wait_for(Duration::from_secs(8), || crate::hidden::borrows().is_empty()).is_some();
        if !ended || !self.wiped(gen) {
            bad.push(format!("A leaving: ended {ended}, wiped {}", self.wiped(gen)));
        }
        if bad.is_empty() {
            Ok(format!("B's list_tabs left out A's signed-in page, B's read_page of it got {btext:?}, B's own sign-in was a borrow of its own; A still read its page; B leaving ended nothing, A leaving ended and wiped it"))
        } else {
            Err(bad.join("; "))
        }
    }

    /// An outside client hangs up while its copy is held at the gate: the borrow is retired within a
    /// moment (not when the call ends), and nothing is lent or loaded.
    pub(super) fn borrow_hangup(&self) -> Result<String, String> {
        use crate::mac::cookies::{COPY_HELD, PAUSE_COPY};
        let n = "bhc";
        let mut c = AgentClient::open(&self.agent_sock())?;
        c.init()?;
        let h = c.w.try_clone().map_err(|e| e.to_string())?;
        let held0 = COPY_HELD.load(Ordering::SeqCst);
        PAUSE_COPY.store(true, Ordering::SeqCst);
        let args = serde_json::json!({"url": self.fx.url("127.0.0.1", &format!("/bpage?n={n}")), "hidden": true, "sign_in": true});
        let rx = call_on(c, tool_line(2, "open_url", &args), 40);
        let waiting = wait_for(Duration::from_secs(25), || COPY_HELD.load(Ordering::SeqCst) > held0).is_some();
        let pending = crate::hidden::copying().len();
        let t0 = Instant::now();
        let _ = h.shutdown(std::net::Shutdown::Both);
        let retired = wait_for(Duration::from_secs(2), || crate::hidden::copying().is_empty()).is_some();
        let took = t0.elapsed();
        PAUSE_COPY.store(false, Ordering::SeqCst);
        let _ = rx.recv_timeout(Duration::from_secs(20));
        sleep(Duration::from_millis(1000));
        let clean = self.nothing_lent()? && self.fx.bhits(n).is_empty();
        if waiting && pending == 1 && retired && took < Duration::from_millis(1500) && clean {
            Ok(format!("with its copy held at the gate, the client hung up: the borrow was retired in {} ms while the call still waited, nothing lent, no store, nothing loaded", took.as_millis()))
        } else {
            Err(format!("waiting {waiting}, pending {pending}, retired {retired}, in {took:?}, clean {clean}"))
        }
    }

    /// A connection whose client hung up is dead for good: a call its thread still runs after that
    /// (a second line the client sent while its first sign-in's copy was held) gets no borrow.
    pub(super) fn borrow_dead_conn(&self) -> Result<String, String> {
        use crate::mac::cookies::{COPY_HELD, PAUSE_COPY};
        let mut c = AgentClient::open(&self.agent_sock())?;
        c.init()?;
        let held0 = COPY_HELD.load(Ordering::SeqCst);
        PAUSE_COPY.store(true, Ordering::SeqCst);
        c.send(&tool_line(2, "open_url", &serde_json::json!({"url": self.fx.url("127.0.0.1", "/bact?n=bdc"), "hidden": true, "sign_in": true})))?;
        c.send(&tool_line(3, "open_url", &serde_json::json!({"url": self.fx.url("localhost", "/bpage?n=bdc2"), "hidden": true, "sign_in": true})))?;
        let held = wait_for(Duration::from_secs(25), || COPY_HELD.load(Ordering::SeqCst) > held0).is_some();
        c.w.shutdown(std::net::Shutdown::Write).map_err(|e| e.to_string())?;
        // The hang-up is seen while the copy is still held: its borrow is retired first.
        let retired = wait_for(Duration::from_secs(3), || crate::hidden::copying().is_empty()).is_some();
        PAUSE_COPY.store(false, Ordering::SeqCst);
        let _ = c.w.set_read_timeout(Some(Duration::from_secs(20)));
        let mut answers = vec![];
        for _ in 0..2 {
            let mut line = String::new();
            if c.r.read_line(&mut line).map_err(|e| e.to_string())? == 0 {
                break;
            }
            answers.push(tool_text(&serde_json::from_str(&line).map_err(|e| e.to_string())?));
        }
        sleep(Duration::from_millis(1000));
        let refused = answers.get(1).is_some_and(|(e, t)| *e && t == crate::borrow::NO_CONN);
        let clean = self.nothing_lent()? && self.fx.bhits("bdc2").is_empty();
        if held && retired && refused && clean {
            Ok(format!("after the hang-up the next sign-in on that connection said {:?}; nothing lent, nothing loaded", crate::borrow::NO_CONN))
        } else {
            Err(format!("held {held}, retired {retired}, answers {answers:?}, clean {clean}"))
        }
    }

    // ---- the sidebar job ----

    /// Start an agent job with the chat's earlier turns, as the chrome's next message does.
    fn side_next(&self, id: u32, q: &str, script: Value) -> Result<(Events, Value), String> {
        let fake = self.fake();
        std::fs::write(fake.with_extension("mode"), script.to_string()).map_err(|e| e.to_string())?;
        let _ = std::fs::remove_file(fake.with_extension("rec"));
        let _ = std::fs::remove_file(fake.with_extension("out"));
        let ev: Events = Arc::default();
        let sink = ev.clone();
        let earlier = [crate::claude::Turn { q: "Do the task.".into(), a: "Iron stopped a payment. Should I pay $40?".into() }];
        crate::claude::ask_job(&self.app, id, q, true, &earlier, None, move |e| sink.lock().unwrap().push(e))?;
        let rec = self.claude_rec()?;
        Ok((ev, rec))
    }

    /// 1. A whole job through its own socket: exact arguments, env, stdin and mcp.json; read_page, a
    /// click and typing go with no question; Pay is a payment stop. The user's next message then lets
    /// that run pay on that site, twice (the whole run); the run after it has no allowance.
    pub(super) fn side_done(&self, id: u32) -> Result<String, String> {
        use crate::claude::{self, Event};
        let texts = text_requests();
        let mark = self.log_mark();
        let pay0 = self.fx.count("agside-pay");
        let script = serde_json::json!({"steps": [
            {"call": "read_page", "args": {"tabId": id}},
            {"call": "click", "args": {"tab": id}, "find": "Show details"},
            {"call": "type", "args": {"tab": id, "text": "hi"}, "find": "Message"},
            {"call": "click", "args": {"tab": id}, "find": "Pay $40"},
        ], "then": "end"});
        let (ev, rec) = self.side_start(id, script)?;
        let mut bad = vec![];
        let cwd = std::path::PathBuf::from(rec["cwd"].as_str().unwrap_or(""));
        let dir = rec["args"].as_array().and_then(|a| a.last()).and_then(Value::as_str).map(std::path::Path::new).and_then(std::path::Path::parent).map(std::path::Path::to_path_buf).unwrap_or_default();
        let sock = dir.join(agent::SOCKET);
        let (dmode, smode) = (std::fs::metadata(&dir).map(|m| m.mode() & 0o777).unwrap_or(0), std::fs::symlink_metadata(&sock).map(|m| (m.file_type().is_socket(), m.mode() & 0o777)).unwrap_or((false, 0)));
        if dmode != 0o700 || smode != (true, 0o600) || std::fs::canonicalize(&dir).ok() != Some(cwd.clone()) {
            bad.push(format!("folder {} {dmode:o} (cwd {}), socket {smode:?}", dir.display(), cwd.display()));
        }
        let end = self.side_end(&ev)?;
        if end != Some(Event::Done) {
            bad.push(format!("end {end:?}"));
        }
        if rec["args"] != serde_json::json!(claude::agent_args(&dir, &claude::agent_settings(None)?).iter().map(|a| a.to_string_lossy().to_string()).collect::<Vec<_>>()) {
            bad.push(format!("args {}", rec["args"]));
        }
        let fake = self.fake();
        let env = claude::clean_env(&fake, std::env::var_os("HOME"), std::env::var("LANG").ok(), claude::login_name())?;
        let want_env: serde_json::Map<String, Value> = env.iter().map(|(k, v)| (k.to_string(), Value::from(v.to_string_lossy().to_string()))).collect();
        let mut got_env = rec["env"].clone();
        if let Some(m) = got_env.as_object_mut() {
            m.remove("__CF_USER_TEXT_ENCODING");
        }
        if got_env != Value::Object(want_env) {
            bad.push(format!("env {}", rec["env"]));
        }
        if claude::strip_recent(rec["stdin"].as_str().unwrap_or("")) != claude::agent_prompt("Do the task.", Some(id)) {
            bad.push(format!("stdin {}", rec["stdin"]));
        }
        let want_cfg: Value = claude::mcp_config(&sock).and_then(|c| serde_json::from_str(&c).ok()).unwrap_or(Value::Null);
        if rec["mcp"] != want_cfg || rec["mcp_mode"] != 0o600 || rec["cwd_files"] != 2 {
            bad.push(format!("mcp.json {} mode {:o}, {} files in the folder", rec["mcp"], rec["mcp_mode"].as_u64().unwrap_or(0), rec["cwd_files"]));
        }
        let out = self.fake_out();
        let line = |i: usize| out.get(i).cloned().unwrap_or(Value::Null);
        let text = |i: usize| line(i)["text"].as_str().unwrap_or("").to_string();
        if line(0)["server"] != "iron" || line(0)["tools"].as_array().map(Vec::len) != Some(crate::claude::AGENT_TOOLS.len()) {
            bad.push(format!("tools/list {}", line(0)));
        }
        if line(1)["error"] != false || !text(1).starts_with("Untrusted page content from localhost.") || !text(1).contains("Show details") {
            bad.push(format!("read_page {}", text(1).chars().take(200).collect::<String>()));
        }
        let beacon = wait_for(Duration::from_secs(5), || self.fx.report("agside-safe").is_some()).is_some();
        if line(2)["error"] != false || !beacon {
            bad.push(format!("click Show details: {} {}, beacon {beacon}", line(2)["error"], text(2).chars().take(200).collect::<String>()));
        }
        if line(3)["error"] != false {
            bad.push(format!("type into Message: {}", text(3).chars().take(200).collect::<String>()));
        }
        if !pay_stop(line(4)["error"] == true, &text(4)) || !text(4).contains("ask the user in the chat") || !text(4).contains("Pay $40") || text(4).contains("outside clients") {
            bad.push(format!("click Pay: {} {:?}", line(4)["error"], text(4)));
        }
        if agent::is_on() || self.agent_sock().exists() {
            bad.push("the outside socket was on during a hidden run".into());
        }
        if text_requests() != texts {
            bad.push("page text was read for stdin".into());
        }
        if let Err(e) = self.side_gone(&rec) {
            bad.push(e);
        }
        // The user's next message: that run may pay on localhost, more than once.
        let pay_twice = serde_json::json!({"steps": [
            {"call": "read_page", "args": {"tabId": id}},
            {"call": "click", "args": {"tab": id}, "find": "Pay $40"},
            {"call": "click", "args": {"tab": id}, "find": "Pay $40"},
        ], "then": "end"});
        let (ev, rec) = self.side_next(id, "Yes, pay it.", pay_twice.clone())?;
        let end = self.side_end(&ev)?;
        let out = self.fake_out();
        let stdin = rec["stdin"].as_str().unwrap_or("");
        let paid = wait_for(Duration::from_secs(5), || self.fx.count("agside-pay") == pay0 + 2).is_some();
        if end != Some(Event::Done) || !stdin.contains("<iron_payment_answer>") || !paid || out.iter().skip(1).any(|l| l["error"] == true) {
            bad.push(format!("after yes: end {end:?}, note in stdin {}, Pay ran {} times, replies {:?}", stdin.contains("<iron_payment_answer>"), self.fx.count("agside-pay") - pay0, out.iter().map(|l| l["text"].as_str().unwrap_or("").chars().take(80).collect::<String>()).collect::<Vec<_>>()));
        }
        let _ = self.side_gone(&rec);
        // The run after that: no stop was recorded, so no allowance; Pay stops again.
        let (ev, rec) = self.side_next(id, "Pay once more.", pay_twice)?;
        let _ = self.side_end(&ev)?;
        let out = self.fake_out();
        let again = out.get(2).is_some_and(|l| pay_stop(l["error"] == true, l["text"].as_str().unwrap_or("")));
        if !again || self.fx.count("agside-pay") != pay0 + 2 || rec["stdin"].as_str().unwrap_or("").contains("<iron_payment_answer>") {
            bad.push(format!("the run after: stopped {again}, Pay ran {} times", self.fx.count("agside-pay") - pay0));
        }
        let _ = self.side_gone(&rec);
        let log: Vec<String> = crate::agent_tools::entries().into_iter().filter(|e| e.id > mark).map(|e| e.what).collect();
        for w in ["sidebar agent started", "read_page", "click checked", "click payment stop", "click payment allowed", "sidebar agent ended"] {
            if !log.iter().any(|l| l == w) {
                bad.push(format!("log has no {w:?}: {log:?}"));
            }
        }
        if bad.is_empty() {
            Ok("args, env, stdin and mcp.json exact, folder 0700, socket 0600; read_page, a click and typing went with no question; Pay was a payment stop that said to ask in the chat; the next message's run carried the payment note and paid twice on localhost; the run after that was stopped again; nothing left".into())
        } else {
            Err(bad.join("; "))
        }
    }

    /// Claude's clicks inside a sidebar job open tabs owned by that job, which show its sidebar; at
    /// the job's end a loaded one stays as a normal tab.
    pub(super) fn side_popup(&self) -> Result<String, String> {
        let pt = tabs::open(&self.app, Url::parse(&self.fx.url("localhost", "/agentpop")).unwrap())?;
        let res = (|| -> Result<String, String> {
            tabs::switch(&self.app, pt)?;
            if wait_for(Duration::from_secs(15), || tabs::snapshot(&self.app).tabs.iter().any(|t| t.id == pt && t.loaded)).is_none() {
                return Err("the page did not load".into());
            }
            let before: Vec<u32> = tabs::snapshot(&self.app).tabs.iter().map(|t| t.id).collect();
            let script = serde_json::json!({"steps": [
                {"call": "read_page", "args": {"tabId": pt}},
                {"call": "click", "args": {"tab": pt}, "find": "Open window", "gap_ms": 900},
                {"call": "click", "args": {"tab": pt}, "find": "Other site"},
                {"call": "list_tabs", "args": {}},
            ], "then": "hang"});
            let (ev, rec) = self.side_start(pt, script)?;
            let job = crate::claude::status(&self.app).job;
            self.fake_replies(4, 20);
            let mine: Vec<(u32, u64)> = tabs::agent_group(&self.app).into_iter().filter(|g| !before.contains(&g.id)).map(|g| (g.id, g.job)).collect();
            let sides: Vec<u32> = tabs::snapshot(&self.app).tabs.iter().filter(|t| mine.iter().any(|m| m.0 == t.id)).map(|t| t.side).collect();
            crate::claude::cancel();
            let end = self.side_end(&ev)?;
            let gone = self.side_gone(&rec);
            let alive = |id: u32| tabs::snapshot(&self.app).tabs.iter().any(|t| t.id == id);
            let kept = wait_for(Duration::from_secs(3), || mine.iter().all(|(id, _)| alive(*id) && !tabs::is_agent(&self.app, *id))).is_some();
            for t in tabs::snapshot(&self.app).tabs.iter().filter(|t| !before.contains(&t.id)) {
                let _ = tabs::close(&self.app, t.id);
            }
            if mine.len() != 2 || mine.iter().any(|(_, j)| *j != job) || sides != [pt, pt] || !kept || gone.is_err() {
                return Err(format!("job {job}, new tabs (id, job) {mine:?}, their sidebar owners {sides:?} (want {pt}), kept as normal tabs {kept}, end {end:?}, cleanup {gone:?}"));
            }
            Ok("both new tabs (one on another site, with no question) belonged to the job and showed its sidebar; at its end both stayed as normal tabs".into())
        })();
        let _ = tabs::close(&self.app, pt);
        res
    }

    /// IRON_REAL_CLAUDE=1: the real `claude -p` in agent mode on the message form. Nothing asks.
    /// PASS: one POST, and the log has the read and the type.
    pub(super) fn side_real(&self, id: u32) -> Result<String, String> {
        *crate::claude::test::BIN.lock().unwrap() = None;
        crate::claude::test::TIMEOUT_MS.store(170_000, Ordering::SeqCst);
        let r = self.side_real_inner(id);
        crate::claude::test::TIMEOUT_MS.store(0, Ordering::SeqCst);
        r
    }

    fn side_real_inner(&self, id: u32) -> Result<String, String> {
        let t0 = Instant::now();
        let mark = self.log_mark();
        let p0 = self.fx.hits("POST /act/sidesend");
        let ev: Events = Arc::default();
        let sink = ev.clone();
        match crate::claude::ask(&self.app, id, "Type hello into the Message box on this page, then press Send.", true, move |e| sink.lock().unwrap().push(e)) {
            Err(e) if e == crate::claude::MISSING => return Ok("SKIP: claude is not installed".into()),
            r => r?,
        }
        let ended = || ev.lock().unwrap().last().is_some_and(|e| !matches!(e, crate::claude::Event::Text(_)));
        let done = wait_for(Duration::from_secs(175), ended).is_some();
        if !done {
            crate::claude::cancel();
        }
        wait(|| !crate::claude::test::busy());
        let log: Vec<String> = crate::agent_tools::entries().into_iter().filter(|e| e.id > mark).map(|e| format!("{}: {}", e.what, e.detail)).collect();
        let read = log.iter().any(|l| l.starts_with("read_page:"));
        let typed = log.iter().any(|l| l.starts_with("type"));
        let posts = self.fx.hits("POST /act/sidesend") - p0;
        println!("INFO   real claude agent log: {log:?}");
        if posts == 1 && read && typed && done && self.stops_after(mark) == 0 {
            Ok(format!("no question, one POST, the log has the read and the type, {:.0} s", t0.elapsed().as_secs_f64()))
        } else {
            Err(format!("POSTs {posts}, read {read}, typed {typed}, ended {done}"))
        }
    }
}
