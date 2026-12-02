// IRON_ONLY_MUTE: tab audio (mac/audio.rs, tabs.rs): the speaker, Mute Tab in the tab menu, the page mute
// kept across sleep, and the fail-safe when WebKit lacks the private calls.
// The playing page is /sleepmedia: a looping WAV of pure silence (sample value 128) at volume 0.01, so
// nothing can be heard even though WebKit counts it as playing. Pages are hidden like all selftest pages.
// IRON_MUTE_CONTROL=nospi runs the whole group as if WebKit lacked the calls: the lines that need them must FAIL.
// IRON_MUTE_CONTROL=leaveopen ends the run with a playing, observed tab still open (the exit must stay clean).
use super::*;

impl Run {
    pub(super) fn mute_group(&mut self) {
        let control = std::env::var("IRON_MUTE_CONTROL").unwrap_or_default();
        if !control.is_empty() {
            println!("INFO negative control IRON_MUTE_CONTROL={control}: the lines that need the private calls must FAIL");
        }
        if !crate::mac::audio::supported() {
            println!("INFO this WebKit has no page mute or audio state: the lines below must fail except the fail-safe one");
        }
        crate::mac::audio::FORCE_OFF.store(control == "nospi", Ordering::SeqCst);
        crate::sleep::set_idle_for_tests(2);
        if let Ok(id) = self.sl_open("mtmin", "/page") {
            let _ = tabs::close(&self.app, id);
            tabs::clear_closed(&self.app);
            tabs::SLEEP_MIN_ID.store(id + 1, Ordering::SeqCst);
        }
        let base = self.mt_watched();
        let r = self.mt_icon();
        self.report("mute: a page playing sound shows the speaker, a quiet tab beside it does not, and the speaker goes when the sound stops", r);
        let r = self.mt_toggle();
        self.report("mute: the speaker's click mutes (WebKit reports the page muted, the icon changes) and a second click unmutes", r);
        let r = self.mt_menu();
        self.report("mute: Mute Tab and Unmute Tab in the tab menu work, and only for the tab the menu was opened on", r);
        let r = self.mt_sleep();
        self.report("mute: a muted tab stays muted when it sleeps and wakes; a playing tab is never put to sleep, muted or not", r);
        let r = self.mt_close(base);
        self.report("mute: closing tabs removes their sound observers (WebKit never frees an observed view)", r);
        crate::mac::audio::FORCE_OFF.store(false, Ordering::SeqCst);
        let r = self.mt_failsafe();
        self.report("mute: with no private call in WebKit, mute is refused and no tab ever shows a speaker (fail safe)", r);
        let r = self.mt_cost();
        self.report("mute: idle cost with ten quiet tabs, observers off and on (printed: CPU time over 8 s, resident memory)", r);
        let r = self.mt_exit();
        self.report("mute: quit and profile switch take every sound observer off its view first (detach_all, called from RunEvent::Exit)", r);
        let r = self.mt_close_fails();
        self.report("mute: a tab view whose close fails is watched again (still shows sound), and closes normally once the failure is gone", r);
        let r = self.mt_killtabs(base);
        self.report("mute: closing every tab view behind the tab list's back (IRON_WINDOW_CONTROL=killtabs path) leaves no observer", r);
        if control == "leaveopen" {
            let _ = self.mt_play("mtleave");
        }
        crate::sleep::set_idle_for_tests(0);
        tabs::SLEEP_MIN_ID.store(0, Ordering::SeqCst);
        crate::mac::audio::FORCE_OFF.store(false, Ordering::SeqCst);
        println!("NEEDS ALI play a video in a tab, check the speaker appears on its tab, click it (the sound stops, the icon crosses out), and use right-click > Mute Tab");
    }

    fn mt_watched(&self) -> usize {
        let (tx, rx) = std::sync::mpsc::channel();
        let _ = self.app.run_on_main_thread(move || {
            let _ = tx.send(crate::mac::audio::watched());
        });
        rx.recv_timeout(Duration::from_secs(5)).unwrap_or(usize::MAX)
    }

    // WebKit's own answer for a tab's view: is the page muted?
    fn mt_spi_muted(&self, id: u32) -> Result<bool, String> {
        let (tx, rx) = std::sync::mpsc::channel();
        self.app.get_webview(&format!("tab-{id}")).ok_or("no view")?.with_webview(move |pw| {
            let _ = tx.send(crate::mac::audio::is_muted(pw.inner()));
        }).map_err(|e| e.to_string())?;
        rx.recv_timeout(Duration::from_secs(5)).map_err(|_| "the view did not answer".to_string())
    }

    fn mt_audible(&self, id: u32) -> Option<bool> {
        self.sl_tab(id).map(|t| t.audible)
    }

    // A tab playing the silent loop, and the first report that it plays.
    fn mt_play(&self, n: &str) -> Result<u32, String> {
        let id = self.sl_open(n, "/sleepmedia")?;
        if !wait(|| self.fx.latest(n).is_some_and(|r| r["playing"] == true)) {
            return Err(format!("{n} never played: {:?}", self.fx.latest(n)));
        }
        Ok(id)
    }

    fn mt_pause(&self, id: u32) -> Result<(), String> {
        self.app.get_webview(&format!("tab-{id}")).ok_or("no view")?.eval("document.querySelector('audio').pause()").map_err(|e| e.to_string())
    }

    // Ask the chrome's own page about the speaker of the tab whose address has `n=<n>`. `body` runs with `b` = its .spk button (or null).
    fn mt_chrome(&self, n: &str, body: &str) -> Result<bool, String> {
        let cond = format!("(() => {{ const t = [...document.querySelectorAll('.tabbar .tab')].find((e) => e.title.includes('n={n}')); const b = t && t.querySelector('.spk'); {body} }})()");
        self.qolc_probe(&format!("mt-{n}"), &cond)
    }

    const SPK_ON: &'static str = "return !!b && !b.classList.contains('off') && b.getAttribute('aria-label') === 'Mute tab';";
    const SPK_OFF: &'static str = "return !!b && b.classList.contains('off') && b.getAttribute('aria-label') === 'Unmute tab';";
    const SPK_NONE: &'static str = "return !b;";
    const SPK_CLICK: &'static str = "if (!b) return false; b.click(); return true;";

    fn mt_icon(&self) -> Result<String, String> {
        let quiet = self.sl_open("mtq", "/page")?;
        let a = self.mt_play("mta")?;
        let shown = wait(|| self.mt_audible(a) == Some(true)) && self.mt_chrome("mta", Self::SPK_ON)?;
        let quiet_ok = self.mt_audible(quiet) == Some(false) && self.sl_tab(quiet).is_some_and(|t| !t.muted) && self.mt_chrome("mtq", Self::SPK_NONE)?;
        self.mt_pause(a)?;
        let gone = wait(|| self.mt_audible(a) == Some(false)) && self.mt_chrome("mta", Self::SPK_NONE)?;
        let _ = (tabs::close(&self.app, a), tabs::close(&self.app, quiet));
        tabs::clear_closed(&self.app);
        if shown && quiet_ok && gone {
            Ok("playing tab: a .spk button in the chrome; quiet tab: none; after pause: it is gone".into())
        } else {
            Err(format!("speaker drawn for the playing tab {shown}, none on the quiet tab {quiet_ok}, gone after pause {gone}"))
        }
    }

    fn mt_toggle(&self) -> Result<String, String> {
        let a = self.mt_play("mtb")?;
        if !wait(|| self.mt_audible(a) == Some(true)) || !self.mt_chrome("mtb", Self::SPK_ON)? {
            return Err("no speaker in the chrome before the click".into());
        }
        // The real click: the chrome's own button calls the `toggle_mute` command.
        let click1 = self.mt_chrome("mtb", Self::SPK_CLICK)?;
        let on = wait(|| self.sl_tab(a).is_some_and(|t| t.muted));
        let spi_on = self.mt_spi_muted(a)?;
        let icon_on = self.mt_chrome("mtb", Self::SPK_OFF)?;
        let click2 = self.mt_chrome("mtb", Self::SPK_CLICK)?;
        let off = wait(|| self.sl_tab(a).is_some_and(|t| !t.muted));
        let spi_off = !self.mt_spi_muted(a)?;
        let back = wait(|| self.mt_audible(a) == Some(true)) && self.mt_chrome("mtb", Self::SPK_ON)?;
        // A muted page whose sound then stops keeps its crossed-out speaker (like Chrome), until unmuted.
        tabs::toggle_muted(&self.app, a)?;
        self.mt_pause(a)?;
        let kept = wait(|| self.mt_audible(a) == Some(false)) && self.sl_tab(a).is_some_and(|t| t.muted) && self.mt_chrome("mtb", Self::SPK_OFF)?;
        let _ = tabs::close(&self.app, a);
        tabs::clear_closed(&self.app);
        if click1 && on && spi_on && icon_on && click2 && off && spi_off && back && kept {
            Ok("click 1 on the speaker: tab muted, WebKit says muted, the speaker is crossed out; click 2: unmuted in both, speaker plain; muted then silent: crossed-out speaker stays".into())
        } else {
            Err(format!("click {click1}, muted {on}, WebKit muted {spi_on}, crossed out {icon_on}; click {click2}, unmuted {off}, WebKit unmuted {spi_off}, plain speaker back {back}; crossed out kept while muted and silent {kept}"))
        }
    }

    fn mt_menu(&self) -> Result<String, String> {
        let a = self.mt_play("mtc")?;
        let b = self.sl_open("mtd", "/page")?;
        let act = |tab: u32, popup: u32, action: &str| -> Result<(), String> {
            let seq = crate::menu::arm_tab_popup(popup);
            crate::menu::run(&self.app, &format!("tabact:{seq}:{tab}:{action}"))
        };
        // The menu was opened on b, the id names a: nothing happens.
        act(a, b, "mute")?;
        let wrong = self.sl_tab(a).is_some_and(|t| t.muted) || self.mt_spi_muted(a)?;
        act(a, a, "mute")?;
        let muted = wait(|| self.sl_tab(a).is_some_and(|t| t.muted)) && self.mt_spi_muted(a)?;
        act(a, a, "unmute")?;
        let unmuted = wait(|| self.sl_tab(a).is_some_and(|t| !t.muted)) && !self.mt_spi_muted(a)?;
        let other = self.sl_tab(b).is_some_and(|t| !t.muted);
        let _ = (tabs::close(&self.app, a), tabs::close(&self.app, b));
        tabs::clear_closed(&self.app);
        if !wrong && muted && unmuted && other {
            Ok("a menu id for another tab did nothing; Mute Tab muted it (WebKit agrees); Unmute Tab unmuted it; the other tab never changed".into())
        } else {
            Err(format!("wrong-tab id acted {wrong}, muted {muted}, unmuted {unmuted}, other tab untouched {other}"))
        }
    }

    fn mt_sleep(&self) -> Result<String, String> {
        let q = self.sl_open("mte", "/page")?;
        let m = self.mt_play("mtf")?;
        tabs::toggle_muted(&self.app, q)?;
        tabs::toggle_muted(&self.app, m)?;
        let spare = self.sl_open("mtg", "/page")?;
        self.sl_age();
        let n = crate::sleep::round_for_tests(&self.app, false);
        let (qs, ms) = (self.sl_tab(q).map(|t| t.asleep), self.sl_tab(m).map(|t| t.asleep));
        let muted_kept = self.sl_tab(q).is_some_and(|t| t.muted && !t.audible);
        tabs::switch(&self.app, q)?;
        let woke = wait(|| self.sl_tab(q).is_some_and(|t| t.loaded && !t.asleep));
        let spi = self.mt_spi_muted(q).unwrap_or(false);
        let icon = self.sl_tab(q).is_some_and(|t| t.muted);
        for id in [q, m, spare] {
            let _ = tabs::close(&self.app, id);
        }
        tabs::clear_closed(&self.app);
        if n == 1 && qs == Some(true) && ms == Some(false) && muted_kept && woke && spi && icon {
            Ok("muted quiet tab slept (still marked muted), woke muted in WebKit; the muted playing tab did not sleep".into())
        } else {
            Err(format!("slept {n} (want 1), quiet asleep {qs:?}, playing asleep {ms:?}, mute kept while asleep {muted_kept}, woke {woke}, WebKit muted after wake {spi}, icon {icon}"))
        }
    }

    fn mt_close(&self, base: usize) -> Result<String, String> {
        // Open and close tabs the ways tabs close, then count the observers.
        let a = self.mt_play("mth")?;
        let b = self.sl_open("mti", "/page")?;
        let during = self.mt_watched();
        let _ = (tabs::close(&self.app, a), tabs::close(&self.app, b));
        tabs::clear_closed(&self.app);
        let after = wait(|| self.mt_watched() == base);
        if crate::mac::audio::supported() && during >= base + 2 && after {
            Ok(format!("{base} observers before, {during} with two tabs, {} after closing them", self.mt_watched()))
        } else {
            Err(format!("before {base}, with two tabs {during}, after {}", self.mt_watched()))
        }
    }

    fn mt_failsafe(&self) -> Result<String, String> {
        crate::mac::audio::FORCE_OFF.store(true, Ordering::SeqCst);
        let r = (|| {
            let a = self.mt_play("mtj")?;
            sleep(Duration::from_millis(800));
            let audible = self.mt_audible(a);
            let refused = tabs::set_muted(&self.app, a, true).is_err() && self.sl_tab(a).is_some_and(|t| !t.muted);
            let _ = tabs::close(&self.app, a);
            tabs::clear_closed(&self.app);
            if audible == Some(false) && refused && !crate::mac::audio::supported() {
                Ok("WebKit without the calls: the playing tab shows no speaker and Mute is refused".to_string())
            } else {
                Err(format!("audible {audible:?}, mute refused {refused}"))
            }
        })();
        crate::mac::audio::FORCE_OFF.store(false, Ordering::SeqCst);
        r
    }

    // This process's own CPU seconds (user + system) and resident memory in MB. WebContent processes are separate; the observers live here.
    fn mt_usage() -> (f64, f64) {
        let pid = std::process::id().to_string();
        let ps = |f: &str| std::process::Command::new("/bin/ps").args(["-o", f, "-p", &pid]).output().ok().map(|o| String::from_utf8_lossy(&o.stdout).lines().next().unwrap_or("").trim().to_string()).unwrap_or_default();
        let rss = ps("rss=").parse::<f64>().unwrap_or(0.0) / 1024.0;
        let cpu = ps("time=").rsplit(':').enumerate().map(|(i, p)| p.parse::<f64>().unwrap_or(0.0) * [1.0, 60.0, 3600.0].get(i).copied().unwrap_or(0.0)).sum::<f64>();
        (cpu, rss)
    }

    fn mt_round(&self, off: bool) -> Result<(f64, f64), String> {
        crate::mac::audio::FORCE_OFF.store(off, Ordering::SeqCst);
        let (_, rss0) = Self::mt_usage();
        let mut ids = vec![];
        for k in 0..10 {
            ids.push(self.sl_open(&format!("mtcost{}{k}", u8::from(off)), "/page")?);
        }
        sleep(Duration::from_secs(2));
        let (cpu1, rss1) = Self::mt_usage();
        sleep(Duration::from_secs(8));
        let (cpu2, _) = Self::mt_usage();
        for id in ids {
            let _ = tabs::close(&self.app, id);
        }
        tabs::clear_closed(&self.app);
        sleep(Duration::from_millis(500));
        Ok((cpu2 - cpu1, rss1 - rss0))
    }

    fn mt_cost(&self) -> Result<String, String> {
        let off = self.mt_round(true)?;
        let on = self.mt_round(false)?;
        crate::mac::audio::FORCE_OFF.store(false, Ordering::SeqCst);
        Ok(format!("observers off: {:.2} s CPU in 8 s, +{:.1} MB for ten tabs; observers on: {:.2} s CPU, +{:.1} MB (ps has 10 ms CPU and 1 KB memory steps; main process only)", off.0, off.1, on.0, on.1))
    }

    fn mt_on_main<T: Send + 'static>(&self, f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
        let (tx, rx) = std::sync::mpsc::channel();
        self.app.run_on_main_thread(move || {
            let _ = tx.send(f());
        }).map_err(|e| e.to_string())?;
        rx.recv_timeout(Duration::from_secs(5)).map_err(|_| "the main thread did not answer".to_string())
    }

    fn mt_exit(&self) -> Result<String, String> {
        let base = self.mt_watched();
        let a = self.mt_play("mtx")?;
        let during = self.mt_watched();
        // The exit path itself: main.rs must call it inside the RunEvent::Exit branch.
        let src = include_str!("main.rs");
        let wired = src.find("matches!(event, tauri::RunEvent::Exit)").is_some_and(|i| src[i..(i + 400).min(src.len())].contains("mac::audio::detach_all()"));
        self.mt_on_main(crate::mac::audio::detach_all)?;
        let after = self.mt_watched();
        let alive = self.sl_alive(a);
        let _ = tabs::close(&self.app, a);
        tabs::clear_closed(&self.app);
        if wired && alive && during == base + 1 && after == 0 {
            Ok(format!("{during} observed with a playing tab, {after} after detach_all, the view untouched; the Exit branch calls it"))
        } else {
            Err(format!("wired in the Exit branch {wired}, view alive {alive}, observers: before {base}, with the tab {during}, after {after}"))
        }
    }

    fn mt_close_fails(&self) -> Result<String, String> {
        let base = self.mt_watched();
        let a = self.mt_play("mty")?;
        if !wait(|| self.mt_audible(a) == Some(true)) {
            return Err("no speaker before the failed close".into());
        }
        crate::mac::audio::CLOSE_FAIL.store(true, Ordering::SeqCst);
        let refused = tabs::close(&self.app, a).is_err();
        crate::mac::audio::CLOSE_FAIL.store(false, Ordering::SeqCst);
        let kept = self.sl_tab(a).is_some() && self.sl_alive(a);
        let watched = wait(|| self.mt_watched() == base + 1);
        // Still live: the sound state follows the page after the failure.
        self.mt_pause(a)?;
        let follows = wait(|| self.mt_audible(a) == Some(false));
        let closed = tabs::close(&self.app, a).is_ok() && wait(|| self.mt_watched() == base);
        tabs::clear_closed(&self.app);
        if refused && kept && watched && follows && closed {
            Ok("the close failed, the tab and view stayed, the observer was back, the speaker followed the pause; a later close removed it".into())
        } else {
            Err(format!("close refused {refused}, tab and view kept {kept}, observer back {watched}, speaker follows {follows}, closed later and unwatched {closed}"))
        }
    }

    fn mt_killtabs(&self, base: usize) -> Result<String, String> {
        let a = self.mt_play("mtk")?;
        let b = self.sl_open("mtl", "/page")?;
        let during = self.mt_watched();
        let app = self.app.clone();
        self.mt_on_main(move || crate::mac::window::kill_tabs(&app))?;
        let gone = wait(|| !self.sl_alive(a) && !self.sl_alive(b));
        let after = wait(|| self.mt_watched() == base);
        let _ = (tabs::close(&self.app, a), tabs::close(&self.app, b));
        tabs::clear_closed(&self.app);
        if gone && after && during >= base + 2 {
            Ok(format!("{during} observed, all tab views closed behind the list, {} observers left", self.mt_watched()))
        } else {
            Err(format!("views gone {gone}, observers: before {base}, with two tabs {during}, after {}", self.mt_watched()))
        }
    }
}
