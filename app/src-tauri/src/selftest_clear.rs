// IRON_ONLY_CLEAR: Clear Browsing Data (cleardata.rs) and the find count and Cmd+E (mac.rs, tabs.rs).
// Everything runs on the selftest's own data folder and its own WebKit store. Nothing is shown and no
// panel opens, so no focus is taken (the find bar line only reads the hidden chrome).
use super::*;

const FRESH: &str = "https://selftest-clear.example/fresh";
const OLD: &str = "https://selftest-clear.example/old";

impl Run {
    pub(super) fn clear_group(&mut self) {
        let r = self.clr_history();
        self.report("clear: Last hour removes a fresh history row and keeps a 3 day old one; Last 24 hours keeps it; Last 7 days removes it; bad range and nothing ticked are refused", r);
        let r = self.clr_cookies();
        self.report("clear: Cached files only keeps a cookie and its local storage (cookies unticked); ticking Cookies and site data removes both", r);
        let r = self.clr_find();
        self.report("clear: find reads 1 of 2, then 2 of 2 on a page with two matches; a miss reads Not found", r);
        let r = self.clr_find_bar();
        self.report("clear: the find bar shows \"1 of 2\" after typing, and the page's selection is read and kept as the find text (what Cmd+E does before it opens the bar)", r);
        println!("NEEDS ALI press Cmd+Shift+Delete: the side panel Clear Browsing Data opens with History and Cached files ticked. Search a word on a long page: the bar shows 3 of 12 style counts. Select a word and press Cmd+E: it is searched.");
    }

    fn clr_rows(&self) -> Vec<String> {
        let all = self.app.state::<crate::db::Db>().run(|c| crate::history::list(c, "selftest-clear.example")).unwrap_or_default();
        all.into_iter().map(|e| e.url).collect()
    }

    fn clr_history(&self) -> Result<String, String> {
        let now = crate::db::now_ms();
        let day = 86_400_000;
        let put = || {
            self.app.state::<crate::db::Db>().run(|c| {
                crate::history::record(c, FRESH, "fresh", now)?;
                crate::history::record(c, OLD, "old", now - 3 * day)
            })
        };
        let _ = self.app.state::<crate::db::Db>().run(|c| crate::history::delete_range(c, 0, i64::MAX).map(|_| ()));
        put()?;
        crate::cleardata::run(&self.app, "hour", true, false, false)?;
        let after_hour = self.clr_rows();
        if after_hour != [OLD] {
            return Err(format!("after Last hour: {after_hour:?}"));
        }
        crate::cleardata::run(&self.app, "day", true, false, false)?;
        if self.clr_rows() != [OLD] {
            return Err("Last 24 hours removed the 3 day old row".into());
        }
        crate::cleardata::run(&self.app, "week", true, false, false)?;
        if !self.clr_rows().is_empty() {
            return Err("Last 7 days kept the 3 day old row".into());
        }
        put()?;
        crate::cleardata::run(&self.app, "all", true, false, false)?;
        if !self.clr_rows().is_empty() {
            return Err("All time kept rows".into());
        }
        if crate::cleardata::run(&self.app, "forever", true, true, true).is_ok() || crate::cleardata::run(&self.app, "all", false, false, false).is_ok() {
            return Err("a bad range or nothing ticked was accepted".into());
        }
        Ok("hour removed the fresh row only, day kept the old one, week and all removed it; bad input refused".into())
    }

    fn clr_cookies(&self) -> Result<String, String> {
        let cookies = || crate::mac::cookies::list_for_test(&self.app, &[("127.0.0.1", "iron_selftest_cs")]).len();
        let (id, r) = self.cs_open("127.0.0.1", "clr0", true)?;
        let _ = tabs::close(&self.app, id);
        if r["ls"] != "1" || cookies() != 1 {
            return Err(format!("the cookie and storage did not take ({r}, {} cookies)", cookies()));
        }
        // Cookies unticked: only cached files go.
        crate::cleardata::run(&self.app, "hour", false, false, true)?;
        let (id, r) = self.cs_open("127.0.0.1", "clr1", false)?;
        let _ = tabs::close(&self.app, id);
        if cookies() != 1 || r["ls"] != "1" || r["ck"] != "iron_selftest_cs=1" {
            return Err(format!("cached-only clear touched the cookie or storage ({r}, {} cookies)", cookies()));
        }
        crate::cleardata::run(&self.app, "hour", false, true, false)?;
        if !wait(|| cookies() == 0) {
            return Err("the cookie is still in the store".into());
        }
        let (id, r) = self.cs_open("127.0.0.1", "clr2", false)?;
        let _ = tabs::close(&self.app, id);
        if !r["ls"].is_null() || r["ck"] != "" {
            return Err(format!("the page still sees data: {r}"));
        }
        Ok("cookie and local storage kept by a cached-only clear, both gone after ticking Cookies and site data".into())
    }

    fn clr_find(&self) -> Result<String, String> {
        let id = self.basics_tab("clrfind", "/findcount")?;
        let (a, b, miss) = (tabs::find_counted(&self.app, 1u8.into(), "beta", false, true)?, tabs::find_counted(&self.app, 1u8.into(), "beta", false, true)?, tabs::find_counted(&self.app, 1u8.into(), "zebra", false, true)?);
        let _ = tabs::find(&self.app, "", false);
        let _ = tabs::close(&self.app, id);
        let got = ((a.found, a.index, a.total), (b.found, b.index, b.total), miss.found);
        if got == ((true, 1, 2), (true, 2, 2), false) {
            Ok("beta reads 1 of 2, next 2 of 2, zebra not found".into())
        } else {
            Err(format!("{got:?}"))
        }
    }

    fn clr_find_bar(&self) -> Result<String, String> {
        let id = self.basics_tab("clrbar", "/findcount")?;
        crate::menu::run(&self.app, "find")?;
        let shown = wait(|| self.chrome_read("document.querySelector('.find input') ? 'bar' : 'none'").is_ok_and(|s| s == "bar"));
        if !shown {
            let _ = tabs::close(&self.app, id);
            return Err("Cmd+F did not show the find bar".into());
        }
        self.chrome_eval("{ const i = document.querySelector('.find input'); i.value = 'beta'; i.dispatchEvent(new Event('input', { bubbles: true })); }")?;
        let counted = wait(|| self.chrome_read("document.querySelector('.find .st')?.textContent").is_ok_and(|s| s == "1 of 2"));
        let _ = tabs::find_close(&self.app, 1u8.into());
        // Cmd+E: select "gamma" in the page, then ask for the selection.
        self.private_eval(&format!("tab-{id}"), "(function(){var w=document.createTreeWalker(document.body,4),n;while((n=w.nextNode())){var i=n.data.indexOf('gamma');if(i>=0){var r=document.createRange();r.setStart(n,i);r.setEnd(n,i+5);var s=getSelection();s.removeAllRanges();s.addRange(r);return 'ok'}}return 'none'})()")?;
        let picked = tabs::selection_text(&self.app)?;
        let kept = tabs::last_find();
        let _ = tabs::close(&self.app, id);
        if counted && picked == "gamma" && kept == "gamma" {
            Ok("the bar shows 1 of 2; the selection \"gamma\" is read and kept as the find text".into())
        } else {
            Err(format!("counted {counted}, selection {picked:?}, last find {kept:?}"))
        }
    }
}
