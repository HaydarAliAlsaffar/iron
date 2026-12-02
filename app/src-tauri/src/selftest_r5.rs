// IRON_ONLY_CIC_R5 (02/12/26): CiC round 5's resize_window, browser_batch and gif_creator. Hidden:
// the window stays hidden and unfocused, bars are answered in the chrome's own page (as in
// `cic_dev`), GIFs go to a temp folder, never Ali's Downloads. Batches go through agent.rs `handle`
// (the socket's own path: rate tokens, the screenshot gap, the stop mark), not a direct tool call.
// IRON_GIF_CONTROL=keeprec (recordings outlive a close and a Stop) fails the gif and Stop lines.
use super::*;

const INIT: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"r5","version":"1"}}}"#;

impl Run {
    pub(super) fn cic_r5(&mut self) {
        let dir = self.app.state::<crate::db::DataDir>().0.clone();
        if let Err(e) = agent::start(&dir) {
            self.report("cic r5: the server starts", Err(e));
            return;
        }
        let origin = grants::origin_key(&Url::parse(&self.fx.url("localhost", "/")).unwrap()).unwrap_or_default();
        // A fresh store of the group's own (a selftest bundle's default store is Ali's).
        let mut store = [0u8; 16];
        if std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut store)).is_err() || store == [0; 16] {
            self.report("cic r5: a fresh store for the group", Err("no random id".into()));
            return;
        }
        *crate::profiles::test::STORE.lock().unwrap() = Some(Some(store));
        grants::TEST_LEVELS.lock().unwrap().push((origin.clone(), grants::Level::Act));
        let gifs = std::env::temp_dir().join(format!("iron-r5-gif-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&gifs);
        let _ = std::fs::create_dir_all(&gifs);
        *crate::agent_tools::GIF_TEST_DIR.lock().unwrap() = Some(gifs.clone());
        let mut made = vec![];
        let r = self.r5_resize(&mut made);
        self.report("cic r5: resize_window sets the window's inner size, clamps to 640 x 400 and to its screen, and refuses a tab that is not shared", r);
        self.dev_close(&mut made);
        let r = self.r5_resize_shots(&mut made);
        self.report("cic r5: after a resize (height only) no tab's earlier screenshot counts for coordinates: a hover on either of two tabs asks for a new screenshot (IRON_ACT_CONTROL=resizekeep fails it)", r);
        self.dev_close(&mut made);
        let r = self.r5_batch_shots(&mut made);
        self.report("cic r5: a batch runs in order and gives each screenshot between the results; the second screenshot waits out the 1 s gap instead of failing", r);
        self.dev_close(&mut made);
        let r = self.r5_batch_errors(&mut made);
        self.report("cic r5: a batch stops at the first error (later actions do not run); a nested batch or 51 actions run nothing", r);
        self.dev_close(&mut made);
        let r = self.r5_batch_asks(&mut made);
        self.report("cic r5: an action that asks alone asks inside a batch: Deny stops the batch there, Allow runs the rest", r);
        self.dev_close(&mut made);
        let r = self.r5_gif(&mut made, &gifs);
        self.report("cic r5: gif_creator keeps only full screenshots of the recorded tab as frames, exports a looping GIF as a new file (never over one), refuses odd names, and a closed tab's recording goes (keeprec fails it)", r);
        self.dev_close(&mut made);
        let r = self.r5_blind(&mut made);
        self.report("cic r5: in a batch, a coordinate action after a screenshot of its tab or a navigate is refused (Claude has not seen that picture); one aimed at a screenshot from before the batch, and a dy scroll after it, still run (IRON_BATCH_CONTROL=blind fails it)", r);
        self.dev_close(&mut made);
        let r = self.r5_budget(&mut made);
        self.report("cic r5: a batch reply holds at most 2 pictures: the third screenshot's result is cut, the action still counts as done, and the cut picture neither counts for coordinates (a hover after it asks for a new screenshot) nor stays a GIF frame (IRON_BATCH_CONTROL=nobudget or cutkeeps fails it)", r);
        self.dev_close(&mut made);
        let r = self.r5_owner(&mut made);
        self.report("cic r5: a recording belongs to the connection that started it: another connection cannot start, stop, export or clear it and its screenshots are no frames; the owner's connection closing drops it (IRON_GIF_CONTROL=anyowner fails it)", r);
        self.dev_close(&mut made);
        let r = self.r5_publish(&mut made, &gifs);
        self.report("cic r5: an export held before its publish saves when nothing happens, and saves nothing (no GIF, no temp file) when the recording is started again or the tab is unshared during the hold (IRON_GIF_CONTROL=publishany fails it)", r);
        self.dev_close(&mut made);
        self.r5_idle_cost();
        // Last: its Stop ends the agent server.
        let r = self.r5_stop(&mut made, &gifs);
        self.report("cic r5: a Stop during a batch ends it at once (the rest does not run), drops every recording, and an export held before its publish saves nothing (keeprec fails it)", r);
        self.dev_close(&mut made);
        grants::TEST_LEVELS.lock().unwrap().retain(|(o, l)| !(*o == origin && *l == grants::Level::Act));
        agent::stop();
        *crate::agent_tools::GIF_TEST_DIR.lock().unwrap() = None;
        let _ = std::fs::remove_dir_all(&gifs);
        *crate::profiles::test::STORE.lock().unwrap() = None;
        sleep(Duration::from_secs(1)); // the closed views let go of the store
        if let Err(e) = crate::mac::stores::remove_profile_store(&self.app, store) {
            println!("INFO cic r5: the group's store could not be removed: {e}");
        }
    }

    /// A batch (or any line) through the socket's own handler, on its own thread with a session of
    /// its own; every bar that shows is allowed or denied. (questions, the MCP result)
    fn r5_line(&self, name: &str, args: Value, allow: bool) -> Result<(usize, Value), String> {
        let (tx, rx) = channel();
        let line = serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": name, "arguments": args}}).to_string();
        thread::spawn(move || {
            let mut s = agent::Session::new(Instant::now());
            let _ = agent::handle(&mut s, INIT.as_bytes(), Instant::now());
            let _ = tx.send(agent::handle(&mut s, line.as_bytes(), Instant::now()));
        });
        let (mut asked, mut last) = (0, None);
        let start = Instant::now();
        loop {
            if confirm::head_id().is_some_and(|h| Some(h) != last) {
                asked += 1;
                last = Some(if allow { self.allow_next(last)? } else { self.deny_next(last)? });
            }
            match rx.recv_timeout(Duration::from_millis(20)) {
                Ok(Some(v)) => return Ok((asked, v["result"].clone())),
                Ok(None) => return Err("no answer to the line".into()),
                Err(_) if start.elapsed() < Duration::from_secs(60) => {}
                Err(e) => return Err(format!("no reply: {e}")),
            }
        }
    }

    fn r5_tab(&self, made: &mut Vec<u32>, n: &str) -> Result<u32, String> {
        let id = self.agent_page("localhost", &format!("/page?n={n}"))?;
        made.push(id);
        Ok(id)
    }

    fn r5_inner(&self) -> Result<(f64, f64), String> {
        let w = self.app.get_window("main").ok_or("no window")?;
        let s = w.inner_size().map_err(|e| e.to_string())?.to_logical::<f64>(w.scale_factor().map_err(|e| e.to_string())?);
        Ok((s.width.round(), s.height.round()))
    }

    fn r5_resize(&self, made: &mut Vec<u32>) -> Result<String, String> {
        let a = self.r5_tab(made, "r5resize")?;
        let before = self.r5_inner()?;
        let seen = agent::mark(0);
        let call = |w: f64, h: f64, tab: u32| crate::agent_tools::call("resize_window", Some(&serde_json::json!({"width": w, "height": h, "tabId": tab})), seen);
        let r1 = call(900.0, 600.0, a);
        let s1 = self.r5_inner()?;
        let r2 = call(100.0, 50.0, a);
        let s2 = self.r5_inner()?;
        let r3 = call(90_000.0, 90_000.0, a);
        let s3 = self.r5_inner()?;
        let screen = self.app.get_window("main").and_then(|w| w.current_monitor().ok().flatten()).map(|m| m.work_area().size.to_logical::<f64>(m.scale_factor()));
        let r4 = call(900.0, 600.0, 987_654);
        let visible = self.app.get_window("main").and_then(|w| w.is_visible().ok());
        // Back to the size it had.
        let _ = call(before.0, before.1, a);
        let mut bad = vec![];
        if r1.error || s1 != (900.0, 600.0) || !r1.text.contains("900 x 600") {
            bad.push(format!("900 x 600 gave {s1:?}: {}", r1.text));
        }
        if r2.error || s2 != (MIN_W, MIN_H) || !r2.text.contains("as close as") {
            bad.push(format!("100 x 50 gave {s2:?}: {}", r2.text));
        }
        match screen {
            Some(sc) if !r3.error && s3.0 <= sc.width.round() + 1.0 && s3.1 <= sc.height.round() + 1.0 && s3.0 > 900.0 => {}
            _ => bad.push(format!("90000 x 90000 gave {s3:?} on a screen of {screen:?}: {}", r3.text)),
        }
        if !r4.error || r4.text != crate::agent_tools::NOT_SHARED {
            bad.push(format!("a tab not shared: {}", r4.text));
        }
        if visible != Some(false) {
            bad.push(format!("the window became visible: {visible:?}"));
        }
        if bad.is_empty() {
            Ok(format!("900 x 600 exact; 100 x 50 became {s2:?}; 90000 became {s3:?} (screen {screen:?}); not shared refused; still hidden"))
        } else {
            Err(bad.join("; "))
        }
    }

    /// A hover at (20, 20) in tab `t`, aimed by the latest screenshot.
    fn r5_hover(t: u32) -> crate::agent_tools::Reply {
        crate::agent_tools::call("computer", Some(&serde_json::json!({"action": "hover", "coordinate": [20, 20], "tabId": t})), agent::mark(0))
    }

    fn r5_resize_shots(&self, made: &mut Vec<u32>) -> Result<String, String> {
        let a = self.r5_tab(made, "r5rsa")?;
        let b = self.r5_tab(made, "r5rsb")?;
        let seen = agent::mark(0);
        let call = |name: &str, args: Value| crate::agent_tools::call(name, Some(&args), seen);
        for t in [a, b] {
            let r = call("screenshot", serde_json::json!({"tab": t}));
            if r.error {
                return Err(format!("screenshot of tab {t}: {}", r.text));
            }
        }
        // The control: a fresh screenshot counts.
        let before = Self::r5_hover(a);
        let (w, h) = self.r5_inner()?;
        let r = call("resize_window", serde_json::json!({"width": w, "height": h - 40.0, "tabId": a}));
        let (ha, hb) = (Self::r5_hover(a), Self::r5_hover(b));
        let _ = call("resize_window", serde_json::json!({"width": w, "height": h, "tabId": a}));
        let old = |x: &crate::agent_tools::Reply| x.error && x.text == crate::agent_tools::NO_SHOT;
        if before.error || r.error || !old(&ha) || !old(&hb) {
            return Err(format!("hover before: {}; resize: {}; hover after on {a}: {}; on {b}: {}", before.text, r.text, ha.text, hb.text));
        }
        Ok(format!("hover ran before; {w} x {h} to {w} x {} made both tabs ask for a new screenshot", h - 40.0))
    }

    fn r5_batch_shots(&self, made: &mut Vec<u32>) -> Result<String, String> {
        let a = self.r5_tab(made, "r5shots")?;
        let shot = serde_json::json!({"name": "screenshot", "input": {"tab": a}});
        let start = Instant::now();
        let (asked, r) = self.r5_line("browser_batch", serde_json::json!({"actions": [shot.clone(), {"name": "list_tabs", "input": {}}, shot]}), false)?;
        let took = start.elapsed();
        let c = r["content"].as_array().cloned().unwrap_or_default();
        let kinds: Vec<&str> = c.iter().filter_map(|i| i["type"].as_str()).collect();
        let heads = c.iter().filter_map(|i| i["text"].as_str()).filter(|t| t.starts_with("Iron batch ")).count();
        if asked != 0 || r["isError"] != false || kinds != ["text", "text", "image", "text", "text", "text", "text", "image"] || heads != 3 || took < Duration::from_millis(900) {
            return Err(format!("asked {asked}, error {}, items {kinds:?}, {heads} heads, {took:?}: {:.300}", r["isError"], c.first().map(|i| i.to_string()).unwrap_or_default()));
        }
        Ok(format!("3 actions, 2 pictures in place, {} ms (the gap waited)", took.as_millis()))
    }

    fn r5_batch_errors(&self, made: &mut Vec<u32>) -> Result<String, String> {
        let a = self.r5_tab(made, "r5err")?;
        let title = |s: &Run| s.private_eval(&format!("tab-{a}"), "document.title").unwrap_or_default();
        let set = |t: &str| serde_json::json!({"name": "javascript_tool", "input": {"action": "javascript_exec", "text": format!("document.title = '{t}'; 1"), "tabId": a}});
        // The second action names a tab that is not shared: the third never runs.
        let (asked, r) = self.r5_line("browser_batch", serde_json::json!({"actions": [{"name": "list_tabs", "input": {}}, {"name": "screenshot", "input": {"tab": 987_654}}, set("X5third")]}), true)?;
        let c = r["content"].as_array().cloned().unwrap_or_default();
        let texts: Vec<String> = c.iter().filter_map(|i| i["text"].as_str().map(str::to_string)).collect();
        let stopped_at = texts.last().is_some_and(|t| t.ends_with("stopped at action 2 of 3; the 1 after it did not run."));
        if asked != 0 || r["isError"] != true || !stopped_at || !texts.iter().any(|t| t == crate::agent_tools::NOT_SHARED) || title(self) == "X5third" {
            return Err(format!("asked {asked}: {texts:?}"));
        }
        // A nested batch, and 51 actions: nothing runs, nothing asks.
        let nested = serde_json::json!({"actions": [set("X5nested"), {"name": "browser_batch", "input": {"actions": [set("X5inner")]}}]});
        let (asked2, r2) = self.r5_line("browser_batch", nested, true)?;
        let many = serde_json::json!({"actions": vec![set("X5many"); 51]});
        let (asked3, r3) = self.r5_line("browser_batch", many, true)?;
        let one_item = |r: &Value| r["isError"] == true && r["content"].as_array().map(Vec::len) == Some(1);
        let t = title(self);
        if asked2 + asked3 != 0 || !one_item(&r2) || !one_item(&r3) || t.starts_with("X5") {
            return Err(format!("nested or 51: asked {asked2} {asked3}, title {t:?}: {:.200} / {:.200}", r2.to_string(), r3.to_string()));
        }
        Ok("stopped at action 2 (not shared), the 3rd did not run; nested and 51 refused before running".into())
    }

    fn r5_batch_asks(&self, made: &mut Vec<u32>) -> Result<String, String> {
        let a = self.r5_tab(made, "r5ask")?;
        let title = |s: &Run| s.private_eval(&format!("tab-{a}"), "document.title").unwrap_or_default();
        let set = |t: &str| serde_json::json!({"name": "javascript_tool", "input": {"action": "javascript_exec", "text": format!("document.title = '{t}'; 1"), "tabId": a}});
        let raised = confirm::raised();
        let (asked, r) = self.r5_line("browser_batch", serde_json::json!({"actions": [set("X5denied"), set("X5after")]}), false)?;
        let t1 = title(self);
        let texts: Vec<String> = r["content"].as_array().cloned().unwrap_or_default().iter().filter_map(|i| i["text"].as_str().map(str::to_string)).collect();
        if asked != 1 || confirm::raised() - raised != 1 || r["isError"] != true || t1.starts_with("X5") || !texts.iter().any(|t| t == confirm::DENIED) {
            return Err(format!("deny: asked {asked}, title {t1:?}: {texts:?}"));
        }
        let (asked2, r2) = self.r5_line("browser_batch", serde_json::json!({"actions": [set("X5one"), set("X5two")]}), true)?;
        let t2 = title(self);
        if asked2 != 1 || r2["isError"] != false || t2 != "X5two" {
            return Err(format!("allow: asked {asked2}, title {t2:?}: {:.300}", r2.to_string()));
        }
        Ok("Deny: one question, nothing ran after it; Allow: one question for the site, both ran".into())
    }

    fn r5_gif(&self, made: &mut Vec<u32>, dir: &std::path::Path) -> Result<String, String> {
        let a = self.r5_tab(made, "r5gif")?;
        let b = self.r5_tab(made, "r5gifb")?;
        let seen = agent::mark(0);
        let call = |name: &str, args: Value| crate::agent_tools::call(name, Some(&args), seen);
        let gif = |action: &str, more: Value| {
            let mut v = serde_json::json!({"action": action, "tabId": a});
            if let (Some(m), Some(o)) = (v.as_object_mut(), more.as_object()) {
                m.extend(o.clone());
            }
            call("gif_creator", v)
        };
        let mut bad = vec![];
        let none = gif("export", serde_json::json!({}));
        if !none.error {
            bad.push(format!("export with no recording: {}", none.text));
        }
        let start = gif("start_recording", serde_json::json!({}));
        for _ in 0..3 {
            let r = call("screenshot", serde_json::json!({"tab": a}));
            if r.error {
                bad.push(format!("screenshot: {}", r.text));
            }
            sleep(Duration::from_millis(250));
        }
        // Not frames: a smaller picture, a zoom and another tab's screenshot.
        let _ = call("computer", serde_json::json!({"action": "screenshot", "tabId": a, "scale": 0.5}));
        let _ = call("computer", serde_json::json!({"action": "zoom", "tabId": a, "region": [0, 0, 100, 100]}));
        let _ = call("screenshot", serde_json::json!({"tab": b}));
        let frames = crate::agent_tools::frames_of(a);
        let stop = gif("stop_recording", serde_json::json!({}));
        let _ = call("screenshot", serde_json::json!({"tab": a}));
        let after_stop = crate::agent_tools::frames_of(a);
        let odd = gif("export", serde_json::json!({"filename": "../escape"}));
        let e1 = gif("export", serde_json::json!({"download": true, "filename": "r5 demo.gif"}));
        let e2 = gif("export", serde_json::json!({"filename": "r5 demo"}));
        if start.error || stop.error || frames != Some(3) || after_stop != Some(3) {
            bad.push(format!("frames {frames:?} then {after_stop:?}: {} / {}", start.text, stop.text));
        }
        if !odd.error || std::fs::read_dir(dir).map(|d| d.count()).unwrap_or(0) != 2 {
            bad.push(format!("../escape: {}", odd.text));
        }
        let file = std::fs::read(dir.join("r5 demo.gif")).unwrap_or_default();
        let counted = crate::mac::gif::count_frames(&file);
        if e1.error || e2.error || !e1.text.contains("r5 demo.gif") || !e2.text.contains("r5 demo (2).gif") || !dir.join("r5 demo (2).gif").exists() || counted.map(|c| c.0) != Some(3) {
            bad.push(format!("export: {} / {} / frames in the file {counted:?}", e1.text, e2.text));
        }
        // The view closes: the recording goes.
        let _ = tabs::close(&self.app, a);
        sleep(Duration::from_millis(300));
        let gone = crate::agent_tools::frames_of(a);
        if gone.is_some() {
            bad.push(format!("the closed tab's recording is still there: {gone:?} frames"));
        }
        if bad.is_empty() {
            Ok(format!("3 frames (scale 0.5, zoom and tab {b} left out), none after stop; saved \"r5 demo.gif\" ({} bytes, {:?}) and \"r5 demo (2).gif\"; ../escape refused; gone after the close", file.len(), counted))
        } else {
            Err(bad.join("; "))
        }
    }

    /// The texts of a batch result's content items.
    fn r5_texts(r: &Value) -> Vec<String> {
        r["content"].as_array().cloned().unwrap_or_default().iter().filter_map(|i| i["text"].as_str().map(str::to_string)).collect()
    }

    fn r5_blind(&self, made: &mut Vec<u32>) -> Result<String, String> {
        let a = self.r5_tab(made, "r5blind")?;
        // The screenshot Claude saw, before any batch.
        let first = crate::agent_tools::call("screenshot", Some(&serde_json::json!({"tab": a})), agent::mark(0));
        if first.error {
            return Err(format!("screenshot: {}", first.text));
        }
        let hover = serde_json::json!({"name": "computer", "input": {"action": "hover", "coordinate": [20, 20], "tabId": a}});
        let shot = serde_json::json!({"name": "screenshot", "input": {"tab": a}});
        let (_, ok) = self.r5_line("browser_batch", serde_json::json!({"actions": [hover.clone(), {"name": "scroll", "input": {"tab": a, "dy": 10}}]}), false)?;
        let (_, after_shot) = self.r5_line("browser_batch", serde_json::json!({"actions": [shot, {"name": "scroll", "input": {"tab": a, "dy": 10}}, hover.clone()]}), false)?;
        let url = self.fx.url("localhost", "/page?n=r5blind2");
        let (_, after_nav) = self.r5_line("browser_batch", serde_json::json!({"actions": [{"name": "navigate", "input": {"url": url, "tabId": a}}, hover]}), false)?;
        let (t1, t2, t3) = (Self::r5_texts(&ok), Self::r5_texts(&after_shot), Self::r5_texts(&after_nav));
        let blind = |t: &[String]| t.iter().any(|x| x == agent::BLIND);
        let mut bad = vec![];
        if ok["isError"] != false {
            bad.push(format!("a hover aimed at the earlier screenshot: {t1:?}"));
        }
        if after_shot["isError"] != true || !blind(&t2) || !t2.iter().any(|x| x.ends_with("action 2 of 3 (scroll): done")) {
            bad.push(format!("after an in-batch screenshot: {:?}", t2.iter().map(|x| x.chars().take(120).collect::<String>()).collect::<Vec<_>>()));
        }
        if after_nav["isError"] != true || !blind(&t3) {
            bad.push(format!("after an in-batch navigate: {:?}", t3.iter().map(|x| x.chars().take(120).collect::<String>()).collect::<Vec<_>>()));
        }
        if bad.is_empty() {
            Ok("hover on the old screenshot ran; after an in-batch screenshot the scroll ran and the hover was refused; after a navigate the hover was refused".into())
        } else {
            Err(bad.join("; "))
        }
    }

    fn r5_budget(&self, made: &mut Vec<u32>) -> Result<String, String> {
        let a = self.r5_tab(made, "r5budget")?;
        let rec = crate::agent_tools::call("gif_creator", Some(&serde_json::json!({"action": "start_recording", "tabId": a})), agent::mark(0));
        if rec.error {
            return Err(format!("start_recording: {}", rec.text));
        }
        let shot = serde_json::json!({"name": "screenshot", "input": {"tab": a}});
        let (_, r) = self.r5_line("browser_batch", serde_json::json!({"actions": [shot.clone(), shot.clone(), shot]}), false)?;
        let c = r["content"].as_array().cloned().unwrap_or_default();
        let pics = c.iter().filter(|i| i["type"] == "image").count();
        let texts = Self::r5_texts(&r);
        let cut = texts.iter().any(|t| t.contains("the result of action 3 was cut"));
        if r["isError"] != false || pics != 2 || !cut || !texts.iter().any(|t| t.ends_with("action 3 of 3 (screenshot): done")) {
            return Err(format!("error {}, {pics} pictures, cut {cut}: {:?}", r["isError"], texts.iter().map(|x| x.chars().take(100).collect::<String>()).collect::<Vec<_>>()));
        }
        // Claude never saw the 3rd picture: coordinates need a new screenshot.
        let h = Self::r5_hover(a);
        if !h.error || h.text != crate::agent_tools::NO_SHOT {
            return Err(format!("a hover after the cut picture: {} {}", h.error, h.text));
        }
        // Nor is it a GIF frame.
        let frames = crate::agent_tools::frames_of(a);
        if frames != Some(2) {
            return Err(format!("the recording kept {frames:?} frames, not the 2 Claude saw"));
        }
        Ok(format!("2 pictures, the 3rd cut, not usable for coordinates and not a GIF frame (2 kept); the reply is {} KB", r.to_string().len() / 1024))
    }

    fn r5_owner(&self, made: &mut Vec<u32>) -> Result<String, String> {
        let x = self.r5_tab(made, "r5owner")?;
        let sock = self.agent_sock();
        let mut a = AgentClient::open(&sock)?;
        a.init()?;
        let mut b = AgentClient::open(&sock)?;
        b.init()?;
        for c in [&mut a, &mut b] {
            c.w.set_read_timeout(Some(Duration::from_secs(30))).map_err(|e| e.to_string())?;
        }
        let call = |c: &mut AgentClient, name: &str, args: Value| -> Result<(bool, String), String> {
            let line = serde_json::json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": name, "arguments": args}}).to_string();
            c.call(&line).map(|v| tool_text(&v))
        };
        let gif = |action: &str| serde_json::json!({"action": action, "tabId": x});
        let shot = serde_json::json!({"tab": x});
        let mut bad = vec![];
        let start_a = call(&mut a, "gif_creator", gif("start_recording"))?;
        let start_b = call(&mut b, "gif_creator", gif("start_recording"))?;
        let _ = call(&mut b, "screenshot", shot.clone())?;
        let after_b = crate::agent_tools::frames_of(x);
        let others: Vec<(bool, String)> = ["stop_recording", "export", "clear"].iter().map(|act| call(&mut b, "gif_creator", gif(act))).collect::<Result<_, _>>()?;
        sleep(Duration::from_millis(1100)); // A's own screenshot gap is per connection; B's did not use it
        let _ = call(&mut a, "screenshot", shot)?;
        let after_a = crate::agent_tools::frames_of(x);
        if start_a.0 || !start_b.0 || start_b.1 != crate::agent_tools::GIF_BUSY {
            bad.push(format!("starts: A {start_a:?}, B {start_b:?}"));
        }
        if after_b != Some(0) || after_a != Some(1) {
            bad.push(format!("frames after B's screenshot {after_b:?}, after A's {after_a:?}"));
        }
        if !others.iter().all(|(e, t)| *e && t.starts_with("No recording for that tab")) {
            bad.push(format!("B's stop, export, clear: {others:?}"));
        }
        drop(a);
        let gone = wait_for(Duration::from_secs(3), || crate::agent_tools::frames_of(x).is_none()).is_some();
        if !gone {
            bad.push(format!("A closed, the recording is still there ({:?} frames)", crate::agent_tools::frames_of(x)));
        }
        drop(b);
        if bad.is_empty() {
            Ok("B was refused (busy), its screenshot was no frame, its stop/export/clear found no recording; A's screenshot was frame 1; A's close dropped it".into())
        } else {
            Err(bad.join("; "))
        }
    }

    /// The file names in the GIF folder, sorted.
    fn r5_list(dir: &std::path::Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir).map(|d| d.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
        v.sort();
        v
    }

    /// An export of tab `tab` named `name`, held 1.5 s before its publish, on its own thread; `during`
    /// runs once the temp file is there. (the temp file was seen, the reply)
    fn r5_held_export(&self, tab: u32, name: &str, dir: &std::path::Path, during: impl FnOnce() -> Result<(), String>) -> Result<(bool, crate::agent_tools::Reply), String> {
        let (tx, rx) = channel();
        let args = serde_json::json!({"action": "export", "tabId": tab, "filename": name});
        crate::agent_tools::GIF_HOLD_MS.store(1500, std::sync::atomic::Ordering::SeqCst);
        thread::spawn(move || {
            let _ = tx.send(crate::agent_tools::call("gif_creator", Some(&args), agent::mark(0)));
        });
        // The temp file waits in the private staging folder, never in Downloads (one volume here).
        let staging = crate::downloads::staging_dir(&self.app.state::<crate::db::DataDir>().0).map_err(|e| e.to_string())?;
        let temp = |d: &std::path::Path| Self::r5_list(d).iter().any(|n| n.starts_with(".iron-gif-") && n.ends_with(".tmp"));
        let held = wait_for(Duration::from_secs(5), || temp(&staging)).is_some() && !temp(dir);
        let d = during();
        let r = rx.recv_timeout(Duration::from_secs(15)).map_err(|e| format!("no reply: {e}"));
        crate::agent_tools::GIF_HOLD_MS.store(0, std::sync::atomic::Ordering::SeqCst);
        d?;
        if temp(&staging) || temp(dir) {
            return Err("a GIF temp file was left behind".into());
        }
        Ok((held, r?))
    }

    fn r5_publish(&self, made: &mut Vec<u32>, dir: &std::path::Path) -> Result<String, String> {
        let a = self.r5_tab(made, "r5pub")?;
        let seen = agent::mark(0);
        let start = crate::agent_tools::call("gif_creator", Some(&serde_json::json!({"action": "start_recording", "tabId": a})), seen);
        let shot = crate::agent_tools::call("screenshot", Some(&serde_json::json!({"tab": a})), seen);
        if start.error || shot.error {
            return Err(format!("start: {}; screenshot: {}", start.text, shot.text));
        }
        let mut bad = vec![];
        // The control: nothing in the way, the held export saves.
        let (held1, r1) = self.r5_held_export(a, "r5 held", dir, || Ok(()))?;
        let list1 = Self::r5_list(dir);
        if !held1 || r1.error || !r1.text.contains("r5 held.gif") || !list1.iter().any(|n| n == "r5 held.gif") || list1.iter().any(|n| n.ends_with(".tmp")) {
            bad.push(format!("held export, nothing in the way (temp seen {held1}): {}; files {list1:?}", r1.text));
        }
        // A new start_recording during the hold: a new recording, so the held export saves nothing.
        let restart = || {
            let r = crate::agent_tools::call("gif_creator", Some(&serde_json::json!({"action": "start_recording", "tabId": a})), agent::mark(0));
            if r.error { Err(format!("restart: {}", r.text)) } else { Ok(()) }
        };
        let (held3, r3) = self.r5_held_export(a, "r5 restarted", dir, restart)?;
        let list3 = Self::r5_list(dir);
        if !held3 || !r3.error || r3.text != crate::agent_tools::REC_ENDED || list3 != list1 {
            bad.push(format!("restarted during the hold (temp seen {held3}): {} {}; files {list1:?} became {list3:?}", r3.error, r3.text));
        }
        // The new recording needs a frame before the next export.
        let shot2 = crate::agent_tools::call("screenshot", Some(&serde_json::json!({"tab": a})), seen);
        if shot2.error {
            bad.push(format!("screenshot after the restart: {}", shot2.text));
        }
        // Unshared during the hold.
        let app = self.app.clone();
        let (held2, r2) = self.r5_held_export(a, "r5 unshared", dir, || tabs::share(&app, a, false))?;
        let list2 = Self::r5_list(dir);
        if !held2 || !r2.error || r2.text != crate::agent_tools::REC_ENDED || list2 != list1 {
            bad.push(format!("unshared during the hold (temp seen {held2}): {} {}; files {list1:?} became {list2:?}", r2.error, r2.text));
        }
        if bad.is_empty() {
            Ok("held export saved \"r5 held.gif\" with no temp left; restarted or unshared during the hold: refused, the folder unchanged".into())
        } else {
            Err(bad.join("; "))
        }
    }

    /// The light-browser check: what a screenshot pays for gif_creator when nothing records.
    fn r5_idle_cost(&self) {
        let n = 100_000u32;
        let t = Instant::now();
        for i in 0..n {
            crate::agent_tools::drop_recordings(&[]);
            std::hint::black_box(crate::agent_tools::frames_of(i));
        }
        println!("INFO cic r5: with nothing recording, the per-screenshot lookup costs about {} ns (no threads, timers or page scripts added)", t.elapsed().as_nanos() / u128::from(n));
    }

    fn r5_stop(&self, made: &mut Vec<u32>, dir: &std::path::Path) -> Result<String, String> {
        let a = self.r5_tab(made, "r5stop")?;
        let seen = agent::mark(0);
        let _ = crate::agent_tools::call("gif_creator", Some(&serde_json::json!({"action": "start_recording", "tabId": a})), seen);
        let _ = crate::agent_tools::call("screenshot", Some(&serde_json::json!({"tab": a})), seen);
        let had = crate::agent_tools::frames_of(a);
        // The same Stop also lands while an export waits before its publish: nothing may appear.
        let files = Self::r5_list(dir);
        let mut batch = None;
        let (held, er) = self.r5_held_export(a, "r5 stopped", dir, || {
            batch = Some(self.r5_stop_batch(a)?);
            Ok(())
        })?;
        let after = Self::r5_list(dir);
        if !held || !er.error || er.text != confirm::STOPPED || after != files {
            return Err(format!("export held over the Stop (temp seen {held}): {} {}; files {files:?} became {after:?}", er.error, er.text));
        }
        let (v, took) = batch.ok_or("no batch")?;
        let texts: Vec<String> = v["result"]["content"].as_array().cloned().unwrap_or_default().iter().filter_map(|i| i["text"].as_str().map(str::to_string)).collect();
        sleep(Duration::from_millis(300));
        let left = crate::agent_tools::frames_of(a);
        if had != Some(1) || v["result"]["isError"] != true || !texts.iter().any(|t| t == confirm::STOPPED) || !texts.last().is_some_and(|t| t.ends_with("stopped at action 1 of 2; the 1 after it did not run.")) || took > Duration::from_secs(3) || left.is_some() {
            return Err(format!("had {had:?}, left {left:?}, {took:?}: {texts:?}"));
        }
        Ok(format!("stopped after {} ms, the list_tabs did not run, the recording went, the held export saved nothing", took.as_millis()))
    }

    /// A batch (an 8 s wait, then list_tabs) Stopped 0.7 s in. (the reply, how long it took)
    fn r5_stop_batch(&self, a: u32) -> Result<(Value, Duration), String> {
        let (tx, rx) = channel();
        let line = serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "browser_batch", "arguments": {"actions": [{"name": "computer", "input": {"action": "wait", "duration": 8, "tabId": a}}, {"name": "list_tabs", "input": {}}]}}}).to_string();
        let start = Instant::now();
        thread::spawn(move || {
            let mut s = agent::Session::new(Instant::now());
            let _ = agent::handle(&mut s, INIT.as_bytes(), Instant::now());
            let _ = tx.send(agent::handle(&mut s, line.as_bytes(), Instant::now()));
        });
        sleep(Duration::from_millis(700));
        let app = self.app.clone();
        self.on_main(move || agent::kill(&app))?;
        let v = rx.recv_timeout(Duration::from_secs(5)).map_err(|e| format!("no reply: {e}"))?.ok_or("no answer")?;
        Ok((v, start.elapsed()))
    }
}

const MIN_W: f64 = 640.0;
const MIN_H: f64 = 400.0;
