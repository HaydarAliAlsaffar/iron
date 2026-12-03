// IRON_ONLY_QOL5: comfort batch 5: "Always open files like this" (autoopen.rs, downloads.rs) and unit
// conversions in the address bar calculator (calc.rs). Hidden: no window shown. The open is counted at the
// same seam as the Open button (downloads::OPENED), so no app is launched.
use super::*;
use downloads::OPENED;

impl Run {
    pub(super) fn qol5_group(&mut self) {
        tabs::GESTURE_FOR_TESTS.store(true, Ordering::SeqCst);
        let r = self.qol5_units();
        self.report("units: \"5 km in mi\" gives a top calc row near 3.107; \"100 f to c\" and \"12 in to cm\" work; a mixed kind, a currency and plain words give none", r);
        let r = self.qol5_open_when_done();
        self.report("open when done: a listed pdf opens by itself through the Open path once; an unlisted pdf, a .bin, x.pdf.app and a .dmg do not; the menu refuses to list .bin, .dmg and x.pdf.app; removing the kind stops it", r);
        let r = self.qol5_confirm();
        self.report("opt-in: the list question names the kind and \"any site\"; Cancel (and no answer) adds nothing; Always open adds it; an unsafe kind is refused without asking", r);
        let r = self.qol5_fixed_app();
        self.report("fixed app: a pdf goes to Preview, an mp4 to QuickTime Player, a txt to TextEdit (never Ali's default); with the app hidden nothing opens", r);
        let r = self.qol5_rate_limit();
        self.report("rate limit: four listed pdfs in a minute open three, the fourth stays in the list", r);
        println!("NEEDS ALI Finish a PDF download, press \"Always open files like this\" on its row, then download another PDF: it opens by itself. Settings (Cmd+,) lists .pdf with Remove. Type 5 km in mi in the address bar: the top row says = 3.106856 mi.");
    }

    fn qol5_units(&self) -> Result<String, String> {
        let top = |q: &str| -> Result<Option<String>, String> { Ok(crate::suggest::run(&self.app, q)?.into_iter().find(|s| s.kind == "calc").map(|s| s.title)) };
        let km = top("5 km in mi")?.ok_or("5 km in mi gave no row")?;
        let v: f64 = km.trim_start_matches("= ").trim_end_matches(" mi").parse().map_err(|_| format!("row {km:?}"))?;
        if (v - 3.107).abs() > 0.001 {
            return Err(format!("5 km in mi gave {km:?}"));
        }
        for (q, want) in [("100 f to c", "= 37.777778 c"), ("12 in to cm", "= 30.48 cm")] {
            let got = top(q)?;
            if got.as_deref() != Some(want) {
                return Err(format!("{q:?} gave {got:?}"));
            }
        }
        for q in ["5 km in kg", "100 usd to eur", "5 km to", "km in mi"] {
            if let Some(t) = top(q)? {
                return Err(format!("{q:?} gave a calc row {t:?}"));
            }
        }
        Ok(format!("5 km in mi gave {km}; 100 f to c and 12 in to cm right; 4 non-conversions gave no row"))
    }

    /// Download `/dl?n=q5-<name>`, wait for its row, and say whether the Open seam counted one more.
    fn q5_get(&self, name: &str) -> Result<(crate::downloads::Download, bool), String> {
        let before = OPENED.load(Ordering::SeqCst);
        let (row, _) = self.one_download(&format!("q5-{name}"))?;
        let opened = wait(|| OPENED.load(Ordering::SeqCst) > before);
        if !opened {
            sleep(Duration::from_millis(400));
        }
        let extra = OPENED.load(Ordering::SeqCst) - before;
        if extra > 1 {
            return Err(format!("{name} was opened {extra} times"));
        }
        Ok((row, opened))
    }

    /// The selftest's own data folder, never Ali's: this test deletes the list file in it.
    fn q5_dir(&self) -> Result<std::path::PathBuf, String> {
        let dir = self.app.state::<crate::db::DataDir>().0.clone();
        if !dir.file_name().is_some_and(|n| n.to_string_lossy().starts_with("iron-selftest-")) {
            return Err(format!("{} is not a selftest data folder", dir.display()));
        }
        Ok(dir)
    }

    fn qol5_confirm(&self) -> Result<String, String> {
        use crate::autoopen::{ANSWERS, ASKED};
        let dir = self.q5_dir()?;
        let _ = std::fs::remove_file(dir.join("auto-open"));
        ASKED.lock().unwrap().clear();
        ANSWERS.lock().unwrap().clear();
        let result = (|| {
            let (pdf, _) = self.q5_get("g.pdf")?;
            // No answer queued means Cancel.
            let cancelled = downloads::auto_open_add(&self.app, pdf.id)?;
            let after_cancel = crate::autoopen::read(&dir);
            let asked = ASKED.lock().unwrap().clone();
            if !cancelled.is_empty() || !after_cancel.is_empty() || asked.len() != 1 || !asked[0].contains(".pdf files from any site") {
                return Err(format!("cancel: returned {cancelled:?}, list {after_cancel:?}, asked {asked:?}"));
            }
            ANSWERS.lock().unwrap().push_back(true);
            let yes = downloads::auto_open_add(&self.app, pdf.id)?;
            if yes != "pdf" || crate::autoopen::read(&dir) != ["pdf"] {
                return Err(format!("yes: returned {yes:?}, list {:?}", crate::autoopen::read(&dir)));
            }
            // Already listed: no second question. An unsafe kind: refused, no question.
            let again = downloads::auto_open_add(&self.app, pdf.id)?;
            let (bin, _) = self.q5_get("h.bin")?;
            let refused = downloads::auto_open_add(&self.app, bin.id);
            if again != "pdf" || refused.is_ok() || ASKED.lock().unwrap().len() != 2 {
                return Err(format!("again {again:?}, bin {refused:?}, questions {}", ASKED.lock().unwrap().len()));
            }
            Ok("Cancel added nothing; Always open added pdf; a repeat and a .bin asked nothing more (2 questions in all)".to_string())
        })();
        let _ = std::fs::remove_file(dir.join("auto-open"));
        ANSWERS.lock().unwrap().clear();
        result
    }

    fn qol5_fixed_app(&self) -> Result<String, String> {
        use crate::autoopen::{HIDE_APPS, LAST_APP};
        let dir = self.q5_dir()?;
        std::fs::write(dir.join("auto-open"), "pdf\nmp4\ntxt\n").map_err(|e| e.to_string())?;
        let result = (|| {
            let mut seen = vec![];
            for (name, want) in [("i.pdf", "/System/Applications/Preview.app"), ("j.mp4", "/System/Applications/QuickTime Player.app"), ("k.txt", "/System/Applications/TextEdit.app")] {
                crate::autoopen::reset_limit();
                *LAST_APP.lock().unwrap() = None;
                let (_, opened) = self.q5_get(name)?;
                let app = LAST_APP.lock().unwrap().clone();
                if !opened || app.as_deref() != Some(want) {
                    return Err(format!("{name}: opened {opened}, app {app:?}"));
                }
                seen.push(want.rsplit('/').next().unwrap_or("").to_string());
            }
            crate::autoopen::reset_limit();
            HIDE_APPS.store(true, Ordering::SeqCst);
            let hidden = self.q5_get("l.pdf");
            HIDE_APPS.store(false, Ordering::SeqCst);
            if hidden?.1 {
                return Err("a pdf opened with its fixed app missing".into());
            }
            Ok(format!("{}; with the app hidden a pdf stayed shut", seen.join(", ")))
        })();
        HIDE_APPS.store(false, Ordering::SeqCst);
        let _ = std::fs::remove_file(dir.join("auto-open"));
        result
    }

    fn qol5_rate_limit(&self) -> Result<String, String> {
        let dir = self.q5_dir()?;
        std::fs::write(dir.join("auto-open"), "pdf\n").map_err(|e| e.to_string())?;
        crate::autoopen::reset_limit();
        let result = (|| {
            let mut opened = vec![];
            for n in ["m1.pdf", "m2.pdf", "m3.pdf", "m4.pdf"] {
                opened.push(self.q5_get(n)?.1);
            }
            if opened != [true, true, true, false] {
                return Err(format!("opened {opened:?}"));
            }
            Ok("opened, opened, opened, then the fourth stayed in the list".to_string())
        })();
        crate::autoopen::reset_limit();
        let _ = std::fs::remove_file(dir.join("auto-open"));
        result
    }

    fn qol5_open_when_done(&self) -> Result<String, String> {
        let dir = self.q5_dir()?;
        crate::autoopen::reset_limit();
        crate::autoopen::ANSWERS.lock().unwrap().push_back(true);
        let _ = std::fs::remove_file(dir.join("auto-open"));
        let db = self.app.state::<crate::db::Db>();
        let result = (|| {
            let (first, opened) = self.q5_get("a.pdf")?;
            if opened || !first.autoable {
                return Err(format!("an unlisted pdf: opened {opened}, autoable {}", first.autoable));
            }
            let added = downloads::auto_open_add(&self.app, first.id)?;
            let (_, opened) = self.q5_get("b.pdf")?;
            if added != "pdf" || !opened {
                return Err(format!("listed pdf: added {added:?}, opened {opened}"));
            }
            // Never opened: another kind, a double extension, a risky kind. The menu refuses to list them.
            for name in ["c.bin", "d.pdf.app", "e.dmg"] {
                let (row, opened) = self.q5_get(name)?;
                let refused = downloads::auto_open_add(&self.app, row.id);
                if opened || row.autoable || refused.is_ok() {
                    return Err(format!("{name}: opened {opened}, autoable {}, add {refused:?}", row.autoable));
                }
            }
            if crate::autoopen::read(&dir) != ["pdf"] {
                return Err(format!("the list is {:?}", crate::autoopen::read(&dir)));
            }
            crate::autoopen::remove(&dir, "pdf")?;
            let (_, opened) = self.q5_get("f.pdf")?;
            if opened {
                return Err("a pdf opened after its kind was removed".into());
            }
            Ok("an unlisted pdf stayed shut; a listed pdf opened once; .bin, x.pdf.app and .dmg never opened and the menu refused them; after Remove a pdf stayed shut".to_string())
        })();
        let _ = std::fs::remove_file(dir.join("auto-open"));
        let _ = db.run(|c| c.execute("DELETE FROM downloads WHERE url LIKE '%n=q5-%'", []));
        result
    }
}
