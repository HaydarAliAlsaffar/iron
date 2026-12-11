// IRON_ONLY_SEND_MOVED (11/12/26): a click on a contact form's Send was refused with "The element
// moved or changed" after Allow (support.sheerid.com, by ref and by point). The last look compared
// the button's class and data-* tokens, its box in the window, and insisted the page get back to the
// first look's size. Now: the same node with the same words and target (tokens only through the risk
// rules) and, by ref, its top left corner on the page (the document's scroll added). A size that never
// came back is still refused, with a message that names it (or the other open question). The fixture /sendform re-renders the button on every blur, as
// React forms do.
// IRON_ACT_CONTROL=oldstale brings the old last look back: line 1 must FAIL, the rest PASS.
use super::*;

impl Run {
    pub(super) fn send_group(&mut self) {
        let dir = self.app.state::<crate::db::DataDir>().0.clone();
        if let Err(e) = agent::start(&dir) {
            self.report("send moved: the server starts", Err(e));
            return;
        }
        let r = self.sm_rerender();
        self.report("send moved: Send on a form whose button re-renders (new class, data-state, text node) when the typed-in box blurs, with the page scrolled during the question, goes once after one Allow and says the user allowed it (IRON_ACT_CONTROL=oldstale fails it)", r);
        let r = self.sm_resized();
        self.report("send moved: Send after Allow while a second question's bar keeps the page short says another question is open, and sends nothing", r);
        let r = self.sm_really_moved();
        self.report("send moved: Send replaced, removed, renamed, moved 46 px, given another data-recipient or grown during the question is refused after Allow with a message naming the change, and the form is never sent", r);
        let r = self.sm_fixed();
        self.report("send moved: a fixed Send bar (same place in the window) goes after Allow while the page scrolls under it", r);
        let r = self.sm_denied();
        self.report("send moved: Deny answers that the user said no, and the form is not sent", r);
        agent::stop();
    }

    /// Type into Comments (asks on 127.0.0.1; Allow), so the box keeps the focus as in the report.
    fn sm_page(&self) -> Result<(u32, String), String> {
        let tab = self.agent_page("127.0.0.1", "/sendform")?;
        let rx = self.agent_tool("type", self.act_args(tab, "Comments", serde_json::json!({"text": "Just a test"}))?, 30);
        self.allow_next(None).map_err(|e| format!("type: {e}"))?;
        let (err, text) = self.agent_result(&rx, 20)?;
        let label = format!("tab-{tab}");
        let v = self.private_eval(&label, "document.getElementById('c').value + '|' + (document.activeElement && document.activeElement.id)")?;
        if err || v != "Just a test|c" {
            let _ = tabs::close(&self.app, tab);
            return Err(format!("type: {err} {text:.120}, box {v:?}"));
        }
        Ok((tab, label))
    }

    /// Click Send; `during` runs while the bar is up; Allow. The answer, and the submits it made.
    fn sm_click(&self, tab: u32, during: &dyn Fn() -> Result<(), String>) -> Result<(bool, String, usize), String> {
        let n = self.fx.count("sendform-submit");
        let rx = self.agent_tool("click", self.act_args(tab, "Send", serde_json::json!({}))?, 40);
        let (_, b, _, t) = self.shown_after(None)?;
        during()?;
        self.armed(t);
        let (x, y) = mid(&b, "allow");
        click_at(x, y);
        let (err, text) = self.agent_result(&rx, 35)?;
        let _ = wait_for(Duration::from_secs(3), || self.fx.count("sendform-submit") > n);
        sleep(Duration::from_millis(700));
        Ok((err, text, self.fx.count("sendform-submit") - n))
    }

    fn sm_rerender(&self) -> Result<String, String> {
        let (tab, label) = self.sm_page()?;
        let res = (|| {
            let before = self.private_eval(&label, "document.getElementById('send').className")?;
            let (err, text, sent) = self.sm_click(tab, &|| {
                let r = self.private_eval(&label, "(function(){document.getElementById('c').blur();scrollBy(0,40);return 'ok'})()")?;
                (r == "ok").then_some(()).ok_or(r)
            })?;
            let after = self.private_eval(&label, "document.getElementById('send').className + ' ' + scrollY")?;
            if err || sent != 1 || !text.contains("\"user\":\"allowed\"") {
                return Err(format!("{err} {:.160}, submits {sent}, class {before:?} then {after:?}", text.lines().last().unwrap_or("")));
            }
            Ok(format!("class {before:?} became {after:?} (with scrollY) during the question; one submit, result says the user allowed it"))
        })();
        confirm::deny_all();
        let _ = tabs::close(&self.app, tab);
        res
    }

    fn sm_resized(&self) -> Result<String, String> {
        let (tab, label) = self.sm_page()?;
        let size = "innerWidth + 'x' + innerHeight";
        let before = self.private_eval(&label, size)?;
        // A second question raised during the first one (as a retried call leaves behind): after
        // Allow its bar shows next and the page keeps the bar's shorter size. Measured 11/12/26: a
        // press sent then reaches Send (pointerup and mouseup fire) but WebKit makes no click, so
        // Iron must not report it as done.
        let queued = std::cell::RefCell::new(None);
        let res = self.sm_click(tab, &|| {
            *queued.borrow_mut() = Some(self.raise("https://queued.test/", confirm::Kind::Once, false, Duration::from_secs(60)));
            Ok(())
        });
        let after = self.private_eval(&label, size).unwrap_or_default();
        confirm::deny_all();
        drop(queued);
        let _ = tabs::close(&self.app, tab);
        let (err, text, sent) = res?;
        let log = crate::agent_tools::entries().iter().rev().find(|e| e.what == "last look").map(|e| e.detail.clone()).unwrap_or_default();
        if !err || text != crate::agent_tools::ALLOWED_OTHER || sent != 0 || before == after || log != "another question is open" {
            return Err(format!("{err} {:.160}, submits {sent}, page {before} then {after}, log {log:?}", text.lines().last().unwrap_or("")));
        }
        Ok(format!("page {before} stayed {after} after Allow under a second question's bar: \"another Iron question is still open\", no submit"))
    }

    fn sm_really_moved(&self) -> Result<String, String> {
        use crate::agent_tools::{ALLOWED_BOX, ALLOWED_FACTS, ALLOWED_NODE};
        let mut bad = vec![];
        for (what, js, want) in [
            ("replaced", "var f=document.getElementById('send');f.replaceWith(f.cloneNode(true))", ALLOWED_NODE),
            ("removed", "document.getElementById('send').remove()", ALLOWED_NODE),
            ("renamed", "document.getElementById('send').lastChild.textContent='Send all'", ALLOWED_FACTS),
            ("moved", "document.getElementById('send').style.marginLeft='46px'", ALLOWED_BOX),
            // Codex review: a handler may read a data-* value (who gets the message).
            ("recipient", "document.getElementById('send').dataset.recipient='someone-else'", ALLOWED_FACTS),
            // Codex review: a grown box puts its center elsewhere (maybe on a child control).
            ("grown", "document.getElementById('send').style.width='400px'", ALLOWED_BOX),
            // Opus review: a toggle flipped during the question would be clicked back the other way.
            ("toggled", "document.getElementById('send').setAttribute('aria-checked','true')", ALLOWED_FACTS),
        ] {
            let (tab, label) = self.sm_page()?;
            let js = format!("(function(){{{js};return 'ok'}})()");
            let r = self.sm_click(tab, &|| self.private_eval(&label, &js).map(|_| ()));
            confirm::deny_all();
            let _ = tabs::close(&self.app, tab);
            match r {
                Ok((true, text, 0)) if text == want => {}
                other => bad.push(format!("{what}: {other:?}")),
            }
        }
        if bad.is_empty() {
            Ok("replaced and removed: \"removed or replaced\"; renamed and new data-recipient: \"words or what it does changed\"; moved 46 px and grown to 400 px: \"moved\"; all start with \"The user allowed it\"; no submit".into())
        } else {
            Err(bad.join("; "))
        }
    }

    fn sm_fixed(&self) -> Result<String, String> {
        let (tab, label) = self.sm_page()?;
        // The box blurs during the question, as in line 1: a fixture re-render on mousedown swaps
        // the text node under the press and WebKit then makes no click (measured 11/12/26).
        let res = (|| {
            self.private_eval(&label, "(function(){var b=document.getElementById('send');b.style.position='fixed';b.style.bottom='30px';return 'ok'})()")?;
            let (err, text, sent) = self.sm_click(tab, &|| self.private_eval(&label, "(function(){document.getElementById('c').blur();scrollBy(0,60);return String(scrollY)})()").map(|_| ()))?;
            if err || sent != 1 {
                return Err(format!("{err} {text:.2500}, submits {sent}"));
            }
            Ok("the page scrolled 60 px under a fixed Send bar during the question; one submit".into())
        })();
        confirm::deny_all();
        let _ = tabs::close(&self.app, tab);
        res
    }

    fn sm_denied(&self) -> Result<String, String> {
        let (tab, _) = self.sm_page()?;
        let n = self.fx.count("sendform-submit");
        let res = (|| {
            let rx = self.agent_tool("click", self.act_args(tab, "Send", serde_json::json!({}))?, 40);
            self.deny_next(None)?;
            let (err, text) = self.agent_result(&rx, 20)?;
            sleep(Duration::from_millis(500));
            let sent = self.fx.count("sendform-submit") - n;
            if !err || text != confirm::DENIED || sent != 0 {
                return Err(format!("{err} {text:.120}, submits {sent}"));
            }
            Ok(format!("{text:?}, no submit"))
        })();
        confirm::deny_all();
        let _ = tabs::close(&self.app, tab);
        res
    }
}
