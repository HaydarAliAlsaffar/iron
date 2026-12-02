// IRON_ONLY_SITEINFO: the connection line, the cookie count and Delete site data of the site info panel
// (siteinfo.rs, mac/trust.rs, mac/cookies.rs `count_site`, mac/sitedata.rs `clear_tab`). Hidden: local
// fixture pages in the selftest's own store, never a real site. A page cannot call the two commands:
// IRON_ONLY_ATTACK has both on its attack list (ATTACK_JS and ATTACKED).
use super::*;

impl Run {
    pub(super) fn siteinfo_group(&mut self) {
        let r = self.si_connection();
        self.report("siteinfo: an http page says Not secure with no certificate line; the view answers (no crash reading serverTrust); a tab that does not exist has no line", r);
        let r = self.si_count_and_delete();
        self.report("siteinfo: the cookie count is this site's only; Delete site data removes that site's cookie and storage and reloads, while another host, a subdomain host and their cookies survive", r);
        let r = self.si_moved_during_read();
        self.report("siteinfo: a tab that navigates while the panel reads its cookie count gets no token (never the new page's token under the old page's text)", r);
        let r = self.si_stale_token();
        self.report("siteinfo: the panel's token is bound to its page: after the tab goes to another site, the old token deletes nothing there (control: the current token does delete, and only that site)", r);
    }

    /// The page moves while info_for waits for the cookie count: the token must not be the new page's.
    fn si_moved_during_read(&self) -> Result<String, String> {
        let result = (|| {
            let (id, _) = self.cs_open("127.0.0.1", "sim0", false)?;
            let app = self.app.clone();
            let moved = Url::parse(&self.fx.url("localhost", "/cspage?n=sim1")).unwrap();
            let hook: std::sync::Arc<dyn Fn() + Send + Sync> = std::sync::Arc::new(move || {
                let _ = tabs::navigate(&app, id, moved.clone());
                let end = std::time::Instant::now() + Duration::from_secs(10);
                while std::time::Instant::now() < end && !crate::mac::sitedata::site_and_token(&app, id).is_some_and(|s| s.0 == "localhost") {
                    std::thread::sleep(Duration::from_millis(20));
                }
            });
            *crate::siteinfo::AFTER_COUNT.lock().unwrap() = Some(hook);
            let torn = crate::siteinfo::info_for(&self.app, id);
            *crate::siteinfo::AFTER_COUNT.lock().unwrap() = None;
            let now = crate::siteinfo::info_for(&self.app, id);
            let _ = tabs::close(&self.app, id);
            if torn.site.as_deref() != Some("127.0.0.1") || torn.token.is_some() {
                return Err(format!("moved during the read: site {:?}, token {:?}", torn.site, torn.token));
            }
            if now.site.as_deref() != Some("localhost") || now.token.is_none() {
                return Err(format!("control: site {:?}, token {:?}", now.site, now.token));
            }
            Ok("127.0.0.1 shown, the tab moved to localhost during the count: no token; a fresh read gives localhost with its token".to_string())
        })();
        *crate::siteinfo::AFTER_COUNT.lock().unwrap() = None;
        result
    }

    fn si_stale_token(&self) -> Result<String, String> {
        let cookies = |d: &str| crate::mac::cookies::list_for_test(&self.app, &[(d, "iron_selftest_cs")]).len();
        let result = (|| {
            // Both hosts have a cookie and storage.
            let (idb, _) = self.cs_open("localhost", "sit0", true)?;
            let _ = tabs::close(&self.app, idb);
            let (id, _) = self.cs_open("127.0.0.1", "sit1", true)?;
            let old = crate::siteinfo::info_for(&self.app, id).token.ok_or("no token for 127.0.0.1")?;
            let moved = Url::parse(&self.fx.url("localhost", "/cspage?n=sit2")).unwrap();
            tabs::navigate(&self.app, id, moved)?;
            if !wait(|| self.fx.count("sit2") >= 1 && crate::mac::sitedata::token_of(&self.app, id).is_some_and(|t| t != old)) {
                return Err("the tab did not move to localhost".into());
            }
            let e = crate::mac::sitedata::clear_tab(&self.app, id, &old).err().ok_or("the old token was accepted")?;
            if !e.contains("page changed") || cookies("localhost") != 1 || cookies("127.0.0.1") != 1 {
                return Err(format!("refused with {e:?}; cookies localhost {}, 127.0.0.1 {}", cookies("localhost"), cookies("127.0.0.1")));
            }
            let now = crate::mac::sitedata::token_of(&self.app, id).ok_or("no current token")?;
            crate::mac::sitedata::clear_tab(&self.app, id, &now)?;
            if !wait(|| cookies("localhost") == 0) || cookies("127.0.0.1") != 1 {
                return Err(format!("control: localhost {}, 127.0.0.1 {}", cookies("localhost"), cookies("127.0.0.1")));
            }
            let _ = tabs::close(&self.app, id);
            Ok("old token refused with the page-changed text and both cookies kept; the current token deleted localhost only".to_string())
        })();
        crate::mac::cookies::delete_for_test(&self.app, &[("localhost", "iron_selftest_cs"), ("127.0.0.1", "iron_selftest_cs")]);
        result
    }

    fn si_connection(&self) -> Result<String, String> {
        let (id, _) = self.cs_open("127.0.0.1", "sicon0", false)?;
        let seen = tabs::security_of(&self.app, id);
        let info = crate::siteinfo::info_for(&self.app, id);
        let _ = tabs::close(&self.app, id);
        if seen.is_none() {
            return Err("the view gave no answer for hasOnlySecureContent".into());
        }
        if info.connection != Some("Not secure") || info.issuer.is_some() {
            return Err(format!("http page says {:?}, issuer {:?}", info.connection, info.issuer));
        }
        let none = crate::siteinfo::info_for(&self.app, 999_999);
        if none.connection.is_some() || none.site.is_some() || none.cookies.is_some() {
            return Err("a tab that does not exist has a line".into());
        }
        Ok("http: Not secure, no issuer; no such tab: nothing (https lines are unit tested: a trusted https fixture is not possible here)".into())
    }

    fn si_count_and_delete(&self) -> Result<String, String> {
        let hosts = [("127.0.0.1", "sia"), ("localhost", "sib"), ("a.localhost", "sic")];
        let cookies = |d: &str| crate::mac::cookies::list_for_test(&self.app, &[(d, "iron_selftest_cs")]).len();
        let result = (|| {
            for (host, n) in hosts {
                let (id, r) = self.cs_open(host, &format!("{n}0"), true)?;
                let _ = tabs::close(&self.app, id);
                if r["ls"] != "1" {
                    return Err(format!("{host}: storage did not take ({r})"));
                }
            }
            let (ida, _) = self.cs_open("127.0.0.1", "sia1", false)?;
            let info = crate::siteinfo::info_for(&self.app, ida);
            if info.site.as_deref() != Some("127.0.0.1") || info.cookies != Some(1) {
                return Err(format!("count for 127.0.0.1: site {:?}, cookies {:?}", info.site, info.cookies));
            }
            // localhost has a.localhost's cookie beside it in the store: the count must not include it.
            let (idb, _) = self.cs_open("localhost", "sib1", false)?;
            let infob = crate::siteinfo::info_for(&self.app, idb);
            let _ = tabs::close(&self.app, idb);
            if infob.site.as_deref() != Some("localhost") || infob.cookies != Some(1) {
                return Err(format!("count for localhost: site {:?}, cookies {:?}", infob.site, infob.cookies));
            }
            let n = crate::mac::sitedata::clear_tab(&self.app, ida, info.token.as_deref().ok_or("no token for 127.0.0.1")?)?;
            if n == 0 {
                return Err("nothing was removed for 127.0.0.1".into());
            }
            if !wait(|| self.fx.count("sia1") >= 2) {
                return Err("the tab did not reload".into());
            }
            let ra = self.fx.latest("sia1").unwrap_or_default();
            let after = crate::siteinfo::info_for(&self.app, ida);
            let _ = tabs::close(&self.app, ida);
            if !ra["ls"].is_null() || ra["ck"] != "" || !wait(|| cookies("127.0.0.1") == 0) {
                return Err(format!("127.0.0.1 still has data: {ra}"));
            }
            // The reloaded page set nothing (no set=1), so the count is 0 now.
            if after.cookies != Some(0) {
                return Err(format!("count after delete {:?}", after.cookies));
            }
            if cookies("localhost") != 1 || cookies("a.localhost") != 1 {
                return Err("another host's cookie is gone".into());
            }
            for (host, n) in [("localhost", "sib2"), ("a.localhost", "sic2")] {
                let (id, r) = self.cs_open(host, n, false)?;
                let _ = tabs::close(&self.app, id);
                if r["ls"] != "1" || r["ck"] != "iron_selftest_cs=1" {
                    return Err(format!("{host} lost data: {r}"));
                }
            }
            Ok("count 1 for 127.0.0.1 and for localhost (a.localhost's cookie not counted); delete emptied 127.0.0.1 (store and page), reloaded it, count 0; localhost and a.localhost kept cookie and storage".to_string())
        })();
        crate::mac::cookies::delete_for_test(&self.app, &[("localhost", "iron_selftest_cs"), ("a.localhost", "iron_selftest_cs"), ("127.0.0.1", "iron_selftest_cs")]);
        result
    }
}
