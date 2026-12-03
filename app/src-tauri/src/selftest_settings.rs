// IRON_ONLY_SETTINGS: the Settings pane (settings.rs, SettingsView.svelte). Hidden: the chrome webview
// is called through IPC and the menu's check marks are read, so nothing is shown and no focus is taken.
// The page-cannot-call-it side is in the ACL attack group (IRON_ONLY_ATTACK).
use super::*;

impl Run {
    pub(super) fn settings_group(&mut self) {
        // Put every switch back as it was, even if a line fails (the selftest data folder, but still tidy).
        let before = (crate::dark::is_on(), crate::sleep::is_on(), crate::downloads::ask_on(), crate::websuggest::decided(), crate::websuggest::is_on());
        let bm_before = crate::bmbar::is_on();
        let r = self.set_toggles();
        self.report("settings: each switch flipped by IPC from the chrome (dark, sleep, ask, suggest) changes the same state and menu check mark the View menu uses, on and off; an unknown name is refused", r);
        let r = self.set_pane();
        self.report("settings: the pane lists six boxes that match the state, and the Settings menu item opens it", r);
        let r = self.set_menu_side();
        self.report("settings: a change made from the View menu while the pane is open is shown in the pane (the event fires and the pane re-reads)", r);
        let _ = crate::dark::set_enabled(&self.app, before.0);
        let _ = crate::sleep::set(&self.app, before.1);
        let _ = crate::downloads::ask_set(&self.app, before.2);
        if before.3 {
            let _ = crate::websuggest::set(&self.app, before.4);
        } else {
            crate::websuggest::reset_for_test(&self.app); // never decided: no marker either way
        }
        let _ = crate::bmbar::set(&self.app, bm_before);
        crate::menu::sync_bmbar(&self.app);
        crate::menu::sync_dark(&self.app);
        crate::menu::sync_sleep(&self.app);
        crate::menu::sync_ask(&self.app);
        crate::menu::sync_suggest(&self.app);
    }

    /// (name, menu id, read state, read menu mark)
    fn set_state(&self, name: &str) -> (bool, Option<bool>) {
        let menu = |id: &str| crate::menu::check_item(&self.app, id).and_then(|c| c.is_checked().ok());
        match name {
            "dark" => (crate::dark::is_on(), menu(crate::menu::DARK_PAGES)),
            "sleep" => (crate::sleep::is_on(), menu(crate::menu::SLEEP_TABS)),
            "ask" => (crate::downloads::ask_on(), menu(crate::menu::ASK_SAVE)),
            "bmbar" => (crate::bmbar::is_on(), menu(crate::menu::BMBAR)),
            _ => (crate::websuggest::is_on(), menu(crate::menu::WEB_SUGGEST)),
        }
    }

    fn set_toggles(&self) -> Result<String, String> {
        for name in ["dark", "sleep", "ask", "suggest", "bmbar"] {
            let first = self.set_state(name).0;
            for want in [!first, first] {
                self.chrome_eval(&format!("window.__TAURI_INTERNALS__.invoke('set_setting', {{ name: '{name}', on: {want} }})"))?;
                if !wait(|| self.set_state(name) == (want, Some(want))) {
                    return Err(format!("{name} to {want}: state and menu mark read {:?}", self.set_state(name)));
                }
            }
        }
        if crate::settings::set(&self.app, "nope", true).is_ok() {
            return Err("an unknown name was accepted".into());
        }
        Ok("four switches flipped on and off, state and menu mark agree each time; unknown name refused".into())
    }

    fn set_menu_side(&self) -> Result<String, String> {
        crate::menu::run(&self.app, "settings")?;
        let js = "[...document.querySelectorAll('.settings input[type=checkbox]')][1]?.checked ? '1' : '0'";
        let was = u8::from(crate::sleep::is_on()).to_string();
        if !wait(|| self.chrome_read(js).is_ok_and(|s| s == was)) {
            return Err("the pane did not open with the sleep box in step".into());
        }
        crate::menu::run(&self.app, crate::menu::SLEEP_TABS)?; // the menu click
        let now = u8::from(crate::sleep::is_on()).to_string();
        if now == was || !wait(|| self.chrome_read(js).is_ok_and(|s| s == now)) {
            return Err(format!("menu flipped sleep {was} to {now}, the pane box reads {:?}", self.chrome_read(js)));
        }
        Ok(format!("sleep box followed the menu {was} to {now}"))
    }

    fn set_pane(&self) -> Result<String, String> {
        crate::menu::run(&self.app, "settings")?;
        let want = (crate::dark::is_on(), crate::sleep::is_on(), crate::downloads::ask_on(), crate::websuggest::is_on(), crate::bmbar::is_on(), crate::mac::pinch::is_on());
        let js = "[...document.querySelectorAll('.settings input[type=checkbox]')].map((c) => (c.checked ? 1 : 0)).join('')";
        let b = |x: bool| u8::from(x).to_string();
        let expect = format!("{}{}{}{}{}{}", b(want.0), b(want.1), b(want.2), b(want.3), b(want.4), b(want.5));
        if !wait(|| self.chrome_read(js).is_ok_and(|s| s == expect)) {
            return Err(format!("pane boxes read {:?}, expected {expect}", self.chrome_read(js)));
        }
        Ok(format!("pane boxes read {expect}"))
    }
}
