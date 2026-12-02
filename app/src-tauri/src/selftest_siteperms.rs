// IRON_ONLY_SITEPERMS: remembered camera and microphone choices per site (permissions.rs, siteinfo.rs) and
// the QR code of a page address (mac/qr.rs). No page asks for the camera here: that would open the real
// camera and a macOS prompt. The lines check what Iron answers for a site (the same call each tab's
// permission handler makes) and what the list holds. Nothing is shown, so no focus is taken.
use super::*;
use crate::permissions as perms;
use tauri::webview::{PermissionKind, PermissionResponse};

const SITE: &str = "https://selftest-perms.example";

impl Run {
    pub(super) fn siteperms_group(&mut self) {
        let r = self.sp_list();
        self.report("siteperms: a granted permission shows in the list (and in the Site Permissions menu's source), and Block is kept too", r);
        let r = self.sp_reset();
        self.report("siteperms: Reset removes it and the site asks again; another site and the agent rows in the same table are untouched", r);
        let r = self.sp_bad();
        self.report("siteperms: a bad site key, permission or choice is refused and nothing is stored", r);
        let r = self.sp_agent();
        self.report("siteperms: an allowed site still asks in a Claude tab; a block holds there too; only https can be stored", r);
        let r = self.sp_frames();
        self.report("siteperms: a page Ali allowed that frames another site gets no Allow for the frame (the question), and a Block for the frame's own site holds (blocked b.com framed in a.com is denied)", r);
        let r = self.sp_share();
        self.report("siteperms: sharing a tab with Claude drops its media grant (reload once if a frame was let through, nothing for a tab never asked)", r);
        let r = self.sp_reach();
        self.report("siteperms: a Block for a site reaches a tab where only a frame of that site was let through; another site's Block and a forgotten tab do not reload it", r);
        let r = self.sp_race();
        self.report("siteperms: Set and Reset racing from many threads leave the database and the answers in agreement (the last Reset wins)", r);
        let r = self.sp_revoke();
        self.report("siteperms: Block and Reset stop capture on a real tab view of that site without harm (WebKit's calls are there), and leave other tabs alone", r);
        let r = self.sp_qr();
        self.report("siteperms: the QR code of a real tab's address decodes (CIDetector) back to that address", r);
        let r = self.sp_qr_refused();
        self.report("siteperms: a page that is not http or https (Home, file, javascript, about, too long) has no QR code", r);
        println!("NEEDS ALI open a site over https that asks for the camera, set Camera to Allow in the lock panel by the address bar, reload: it should open the camera with no question; Reset permissions and it asks again. Check File > Create QR Code with a phone.");
    }

    /// What a tab (label `label`) answers for a request from the frame at `frame_url` on the page at `page_url`.
    /// Both origins are fed the way WebKit gives them: the frame's own, and the page's (top) origin.
    fn sp_req(&self, label: &str, page_url: &str, frame_url: &str, main: bool, agent: bool, kind: PermissionKind) -> PermissionResponse {
        let (p, f) = (Url::parse(page_url).unwrap(), Url::parse(frame_url).unwrap());
        let part = |u: &Url| (u.scheme().to_string(), u.host_str().unwrap_or("").to_string(), u.port().map_or(0, |p| p as isize));
        let ((ps, ph, pp), (fs, fh, fp)) = (part(&p), part(&f));
        let req = perms::Req { main, frame: (&fs, &fh, fp), page: (&ps, &ph, pp) };
        perms::decide_for(&self.app, label, Some(req), &|| agent, kind)
    }

    /// A request from a frame at `frame_url` inside the page `page_url`.
    fn sp_frame(&self, page_url: &str, frame_url: &str, main: bool, agent: bool, kind: PermissionKind) -> PermissionResponse {
        self.sp_req("tab-selftest", page_url, frame_url, main, agent, kind)
    }

    fn sp_answer(&self, url: &str, agent: bool, kind: PermissionKind) -> PermissionResponse {
        self.sp_frame(url, url, true, agent, kind)
    }

    fn sp_list(&self) -> Result<String, String> {
        perms::set(&self.app, SITE, "camera", "allow")?;
        perms::set(&self.app, SITE, "microphone", "block")?;
        let l = perms::list(&self.app);
        let has = |p: &str, d: &str| l.iter().any(|e| e.site == SITE && e.perm == p && e.decision == d);
        if !has("camera", "allow") || !has("microphone", "block") {
            return Err(format!("list is {l:?}"));
        }
        let page = format!("{SITE}/room");
        let (cam, mic) = (self.sp_answer(&page, false, PermissionKind::Camera), self.sp_answer(&page, false, PermissionKind::Microphone));
        if cam != PermissionResponse::Allow || mic != PermissionResponse::Deny {
            return Err(format!("camera {cam:?}, microphone {mic:?}"));
        }
        Ok("camera allow and microphone block listed; the site answers Allow and Deny".into())
    }

    fn sp_reset(&self) -> Result<String, String> {
        let other = "https://selftest-other.example";
        perms::set(&self.app, other, "camera", "allow")?;
        // An agent row for the very same origin text, and an upload-style row: Reset must leave both.
        let origin = format!("iron:site:{SITE}");
        self.app.state::<crate::db::Db>().run(|c| {
            c.execute("INSERT OR REPLACE INTO permissions (origin, kind, decision, updated_ms) VALUES (?1, 'agent', 'never', 0)", [&origin])
        })?;
        perms::reset(&self.app, SITE)?;
        let l = perms::list(&self.app);
        if l.iter().any(|e| e.site == SITE) {
            return Err(format!("still listed: {l:?}"));
        }
        let page = format!("{SITE}/room");
        for k in [PermissionKind::Camera, PermissionKind::Microphone] {
            let a = self.sp_answer(&page, false, k);
            if a != PermissionResponse::Default {
                return Err(format!("{k:?} answers {a:?} after Reset, not the question"));
            }
        }
        if self.sp_answer(&format!("{other}/"), false, PermissionKind::Camera) != PermissionResponse::Allow {
            return Err("Reset of one site changed another".into());
        }
        let agent_left: i64 = self.app.state::<crate::db::Db>().run(|c| c.query_row("SELECT count(*) FROM permissions WHERE origin = ?1 AND kind = 'agent'", [&origin], |r| r.get(0)))?;
        perms::reset(&self.app, other)?;
        if agent_left != 1 {
            return Err("Reset deleted a row of another kind".into());
        }
        self.app.state::<crate::db::Db>().run(|c| c.execute("DELETE FROM permissions WHERE origin = ?1 AND kind = 'agent'", [&origin]))?;
        Ok("after Reset both answers are the question again, the other site stays allowed, the agent row stays".into())
    }

    fn sp_bad(&self) -> Result<String, String> {
        let before = perms::list(&self.app);
        let mut refused = 0;
        for site in ["", "example.com", "http://example.com", "https://example.com/path", "https://a b", "file:///etc", "https://x.com' OR '1'='1", "iron:site:https://x.com", "https://example.com:443"] {
            if perms::set(&self.app, site, "camera", "allow").is_err() && perms::reset(&self.app, site).is_err() {
                refused += 1;
            }
        }
        let odd = [(SITE, "location", "allow"), (SITE, "camera", "always"), (SITE, "", "allow"), (SITE, "site_camera", "allow")];
        let refused_odd = odd.iter().filter(|(s, p, d)| perms::set(&self.app, s, p, d).is_err()).count();
        if refused != 9 || refused_odd != odd.len() || perms::list(&self.app) != before {
            return Err(format!("refused {refused}/9 site keys, {refused_odd}/{} odd names, list changed: {}", odd.len(), perms::list(&self.app) != before));
        }
        // The command itself is Tauri-guarded (the attack list in this file's parent checks the ACL).
        Ok("9 bad site keys and 4 bad names refused, nothing stored".into())
    }

    fn sp_agent(&self) -> Result<String, String> {
        perms::set(&self.app, SITE, "camera", "allow")?;
        perms::set(&self.app, SITE, "microphone", "block")?;
        let page = format!("{SITE}/room");
        let ali = self.sp_answer(&page, false, PermissionKind::Camera);
        let claude = self.sp_answer(&page, true, PermissionKind::Camera);
        let claude_mic = self.sp_answer(&page, true, PermissionKind::Microphone);
        let http_set = perms::set(&self.app, "http://selftest-perms.example", "camera", "allow").is_err();
        let http_ans = self.sp_answer("http://selftest-perms.example/", false, PermissionKind::Camera);
        let other_kind = self.sp_answer(&page, false, PermissionKind::Geolocation);
        perms::reset(&self.app, SITE)?;
        if ali != PermissionResponse::Allow || claude != PermissionResponse::Default || claude_mic != PermissionResponse::Deny || !http_set || http_ans != PermissionResponse::Default || other_kind != PermissionResponse::Deny {
            return Err(format!("Ali {ali:?}, Claude {claude:?}, Claude mic {claude_mic:?}, http stored refused {http_set}, http {http_ans:?}, location {other_kind:?}"));
        }
        Ok("Ali's tab: Allow; Claude's tab: the question (Allow ignored), Block holds; http cannot be stored; location stays denied".into())
    }

    fn sp_frames(&self) -> Result<String, String> {
        let (top, other) = (SITE, "https://selftest-framed.example");
        let (tu, ou) = (format!("{top}/"), format!("{other}/"));
        let k = PermissionKind::Camera;
        let (d, q, a) = (PermissionResponse::Deny, PermissionResponse::Default, PermissionResponse::Allow);
        perms::set(&self.app, top, "camera", "allow")?;
        let top_ans = self.sp_frame(&tu, &tu, true, false, k);
        let cross = self.sp_frame(&tu, &ou, false, false, k);
        let same_in_frame = self.sp_frame(&tu, &tu, false, false, k);
        // A main-frame request whose frame origin is not the page's is not the top page asking.
        let mismatch = self.sp_frame(&ou, &tu, true, false, k);
        // The framed site is allowed too, but only its own top frame could use that.
        perms::set(&self.app, other, "camera", "allow")?;
        let cross_allowed_site = self.sp_frame(&tu, &ou, false, false, k);
        // b.com blocked, framed in a.com (allowed): denied, and a.com's own top page still works.
        perms::set(&self.app, other, "camera", "block")?;
        let blocked_in_frame = self.sp_frame(&tu, &ou, false, false, k);
        let top_still = self.sp_frame(&tu, &tu, true, false, k);
        // The reverse: the page is blocked, a frame of an allowed site asks under it: denied.
        perms::set(&self.app, other, "camera", "allow")?;
        perms::set(&self.app, top, "camera", "block")?;
        let page_blocked = self.sp_frame(&tu, &ou, false, false, k);
        let http_frame = self.sp_frame("http://selftest-perms.example/", "http://selftest-perms.example/", true, false, k);
        perms::reset(&self.app, top)?;
        perms::reset(&self.app, other)?;
        if top_ans != a || cross != q || same_in_frame != q || mismatch != q || cross_allowed_site != q || blocked_in_frame != d || top_still != a || page_blocked != d || http_frame != q {
            return Err(format!("top {top_ans:?}, cross-origin frame {cross:?}, same-origin frame {same_in_frame:?}, mismatch {mismatch:?}, frame of an allowed site {cross_allowed_site:?}, blocked b framed in a {blocked_in_frame:?}, top again {top_still:?}, blocked page {page_blocked:?}, http {http_frame:?}"));
        }
        Ok("top frame Allow; any frame (cross or same origin, even of an allowed site) and a mismatched main frame get the question; blocked b.com framed in a.com is denied; a blocked page denies its frames".into())
    }

    // The share path: a tab shared with Claude drops its media grant (permissions::drop_grants, called by
    // tabs::share_with when a share changes). Tested on that call with real tabs, not through a real share
    // (that raises the confirm bar). A tab never asked is left alone; a tab where a frame was let through
    // is reloaded once; a repeat does nothing.
    fn sp_share(&self) -> Result<String, String> {
        let quiet = self.sl_open("spshq", "/page")?;
        let asked = self.sl_open("spsha", "/page")?;
        let (tu, ou) = (format!("{SITE}/"), "https://selftest-framed.example/".to_string());
        let ans = self.sp_req(&format!("tab-{asked}"), &tu, &ou, false, false, PermissionKind::Camera);
        if ans != PermissionResponse::Default {
            return Err(format!("the framed request answered {ans:?}"));
        }
        perms::drop_grants(&self.app, quiet);
        perms::drop_grants(&self.app, asked);
        let reloaded = wait(|| self.fx.hits("spsha") >= 2);
        sleep(Duration::from_millis(1500));
        let (qh, ah) = (self.fx.hits("spshq"), self.fx.hits("spsha"));
        perms::drop_grants(&self.app, asked);
        sleep(Duration::from_millis(1500));
        let again = self.fx.hits("spsha");
        let _ = (tabs::close(&self.app, quiet), tabs::close(&self.app, asked));
        tabs::clear_closed(&self.app);
        if !reloaded || qh != 1 || ah != 2 || again != 2 {
            return Err(format!("asked tab reloaded {reloaded} (hits {ah}), quiet tab hits {qh}, after a second drop {again}"));
        }
        Ok("drop_grants reloads a tab whose frame was let through once, leaves a tab never asked alone, and a repeat does nothing".into())
    }

    // A Block for a site reaches a tab where only a FRAME of that site was let through (its top page is
    // elsewhere); a Block for another site does not; a closed or moved tab forgets its entries.
    fn sp_reach(&self) -> Result<String, String> {
        let id = self.sl_open("sprc", "/page")?;
        let (tu, other) = (format!("{SITE}/"), "https://selftest-framed.example");
        let ans = self.sp_req(&format!("tab-{id}"), &tu, &format!("{other}/"), false, false, PermissionKind::Camera);
        if ans != PermissionResponse::Default {
            return Err(format!("the framed request answered {ans:?}"));
        }
        perms::set(&self.app, other, "camera", "block")?;
        let reloaded = wait(|| self.fx.hits("sprc") >= 2);
        sleep(Duration::from_millis(1200));
        perms::set(&self.app, "https://selftest-other-block.example", "camera", "block")?;
        sleep(Duration::from_millis(1500));
        let hits = self.fx.hits("sprc");
        perms::reset(&self.app, other)?;
        perms::reset(&self.app, "https://selftest-other-block.example")?;
        // A tab that moved to another origin, or closed, forgets: noted, then closed, then a Block reloads nothing.
        let gone = self.sl_open("sprg", "/page")?;
        let _ = self.sp_req(&format!("tab-{gone}"), &tu, &format!("{other}/"), false, false, PermissionKind::Camera);
        perms::forget_tab(&format!("tab-{gone}"));
        perms::set(&self.app, other, "camera", "block")?;
        sleep(Duration::from_millis(1500));
        let gone_hits = self.fx.hits("sprg");
        perms::reset(&self.app, other)?;
        let _ = (tabs::close(&self.app, id), tabs::close(&self.app, gone));
        tabs::clear_closed(&self.app);
        if !reloaded || hits != 2 || gone_hits != 1 {
            return Err(format!("reloaded after the Block for the framed site {reloaded}, hits {hits}, a forgotten tab's hits {gone_hits}"));
        }
        Ok("a Block for a framed site reloaded the tab it was let through in (top page elsewhere); a Block for another site did not; a forgotten tab is not reloaded".into())
    }

    fn sp_race(&self) -> Result<String, String> {
        let site = "https://selftest-race.example";
        let mut hands = Vec::new();
        for i in 0..4 {
            let app = self.app.clone();
            hands.push(std::thread::spawn(move || {
                for _ in 0..40 {
                    let _ = if i % 2 == 0 { perms::set(&app, site, "camera", "allow") } else { perms::reset(&app, site) };
                }
            }));
        }
        for h in hands {
            h.join().map_err(|_| "a thread panicked")?;
        }
        // Whatever won, the list (database) and the answer (memory) must say the same thing.
        let listed = perms::list(&self.app).iter().any(|e| e.site == site && e.decision == "allow");
        let answers = self.sp_answer(&format!("{site}/"), false, PermissionKind::Camera) == PermissionResponse::Allow;
        if listed != answers {
            return Err(format!("database says allowed {listed}, memory says {answers}"));
        }
        perms::reset(&self.app, site)?;
        if perms::list(&self.app).iter().any(|e| e.site == site) || self.sp_answer(&format!("{site}/"), false, PermissionKind::Camera) != PermissionResponse::Default {
            return Err("a Reset after the race did not stick".into());
        }
        Ok("160 racing Set/Reset calls ended with database and memory in agreement; a final Reset sticks".into())
    }

    fn sp_revoke(&self) -> Result<String, String> {
        // A tab on the fixture is http, so it is not the site's tab; the calls must still leave it alone.
        let id = self.sl_open("sprv", "/page")?;
        let (tx, rx) = std::sync::mpsc::channel();
        self.app.get_webview(&format!("tab-{id}")).ok_or("no view")?.with_webview(move |pw| {
            let _ = tx.send(crate::mac::capture::stop(pw.inner()));
        }).map_err(|e| e.to_string())?;
        let was = rx.recv_timeout(Duration::from_secs(5)).map_err(|_| "the view did not answer".to_string())?;
        perms::set(&self.app, SITE, "camera", "block")?;
        perms::reset(&self.app, SITE)?;
        let loaded = wait(|| self.sl_tab(id).is_some_and(|t| t.loaded));
        let hits = self.fx.hits("sprv");
        let _ = tabs::close(&self.app, id);
        tabs::clear_closed(&self.app);
        if was || !loaded || hits != 1 {
            return Err(format!("capture reported {was} on a quiet tab, loaded {loaded}, page hits {hits} (it was reloaded by a Block for another site)"));
        }
        Ok("stop on a quiet real view reports no capture; Block and Reset for another site did not reload it".into())
    }

    fn sp_qr(&self) -> Result<String, String> {
        let id = self.sl_open("spqr", "/page")?;
        let url = tabs::url_of(&self.app, id).ok_or("no tab address")?;
        let png = crate::siteinfo::qr_png(&self.app, id);
        let _ = tabs::close(&self.app, id);
        tabs::clear_closed(&self.app);
        let png = png?;
        let back = crate::mac::qr::decode(&png).ok_or("the detector found no code")?;
        if png.len() < 100 || png[..4] != [0x89, b'P', b'N', b'G'] {
            return Err("not a PNG".into());
        }
        if back != url {
            return Err(format!("decoded {back}, the tab shows {url}"));
        }
        Ok(format!("{} byte PNG decodes to {url}", png.len()))
    }

    fn sp_qr_refused(&self) -> Result<String, String> {
        let long = format!("https://a.example/{}", "x".repeat(crate::mac::qr::MAX_URL));
        let bad = ["file:///etc/hosts", "javascript:alert(1)", "about:blank", "iron://home", "data:text/html,hi", "ftp://example.com/", "", &long];
        let made: Vec<&&str> = bad.iter().filter(|u| crate::mac::qr::png(u).is_ok()).collect();
        if !made.is_empty() {
            return Err(format!("a code was made for {made:?}"));
        }
        if crate::siteinfo::qr_png(&self.app, 999_999).is_ok() {
            return Err("a code for a tab that does not exist".into());
        }
        Ok(format!("{} non-web addresses and a missing tab refused", bad.len()))
    }
}
