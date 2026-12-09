// IRON_ONLY_AUTOFILL: address autofill (plan 2026-12-03-autofill). Hidden: no window and no panel is
// shown; `mac::autofill::test::press` stands in for Ali's press in the preview. The store is the
// in-memory fake (autofill.rs `backend`), never the Keychain. The fixture is http://127.0.0.1, which
// counts as an origin only while passwords::TEST_HTTP is set. Fixture data only: no real person.
// Controls (IRON_DEV_CONTROL), each failing only its own line: noafcheck (no check before each
// write), noaftag (a Claude-tagged trigger passes), noafpanel (a Claude-tagged press counts),
// noafmark (filled fields are not marked for agent.js), fillscripted (a scripted page is filled),
// afclip (the preview's text is cut at the old 600 px cap), noafbind (targets bound by tag, type, name
// and autocomplete only, as before fix round 1), noafstyle (no filter, mask or ink test), noaftouch (no
// Touch ID before the fill).
use super::*;
use crate::autofill::{self as store, Address};
use crate::mac::autofill as af;

/// The fixture form. Base fields: given, family, street (a street-address textarea), city, state (a
/// select), zip; #note matches no kind. __EXTRA__ and __CSS__ and the K handlers make the kinds.
const AF_PAGE: &str = r#"<!doctype html><meta charset="utf-8"><meta name="viewport" content="width=device-width"><title>afform</title>
<style>body{margin:0;height:2000px;font:14px sans-serif}.f{position:absolute;left:40px;width:300px;height:28px;box-sizing:border-box}#ov{position:absolute;left:30px;top:516px;width:330px;height:40px;background:#fff;z-index:5}#clip{position:absolute;left:40px;top:580px;width:300px;height:6px;overflow:hidden}#clip input{position:static}__CSS__</style>
<form id="f" action="/afsubmit" method="post">
<label for="given">First name</label><input class="f" id="given" name="fname" autocomplete="given-name" style="top:20px">
<input class="f" id="family" name="lname" autocomplete="family-name" aria-label="Last name" style="top:60px">
<textarea class="f" id="street" name="addr" autocomplete="street-address" aria-label="Street" style="top:100px;height:50px"></textarea>
<input class="f" id="city" name="city" autocomplete="address-level2" aria-label="City" style="top:160px"__CITY__>
<select class="f" id="state" name="state" autocomplete="address-level1" aria-label="State" style="top:200px"><option value="">Pick</option><option value="AL">Alabama</option><option value="TX">Texas</option></select>
<input class="f" id="zip" name="zip" autocomplete="postal-code" aria-label="ZIP" style="top:240px">
<input class="f" id="note" name="note" aria-label="Note" style="top:280px">
__EXTRA__
</form>
__AFTER__
<script>
(function () {
  var K = "__K__", $ = function (i) { return document.getElementById(i); };
  document.getElementById("f").addEventListener("submit", function (e) { e.preventDefault(); navigator.sendBeacon("/report", JSON.stringify({ n: "__N__-submit" })); });
  if (K === "swap") $("given").addEventListener("input", function () { $("city").style.top = "420px"; });
  addEventListener("load", function () { navigator.sendBeacon("/report", JSON.stringify({ n: "__N__-ready" })); });
})();
</script>"#;

/// `/afform?n=&kind=`: kinds hidden (six fields of other kinds, each hidden one way), dup (a second
/// visible city field), swap (the first write's input handler moves #city), pre (#city holds text),
/// frame (a same-origin frame with a field in it).
pub(super) fn af_page(query: &str) -> String {
    let clean = |v: &str| v.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect::<String>();
    let n = clean(&param(query, "n").unwrap_or_default());
    let kind = clean(&param(query, "kind").unwrap_or_default());
    let extra = match kind.as_str() {
        "hidden" => concat!(
            r#"<input class="f" id="email" autocomplete="email" aria-label="Email" style="top:320px;display:none">"#,
            r#"<input class="f" id="phone" autocomplete="tel" aria-label="Phone" style="top:360px;width:1px;height:1px;padding:0;border:0">"#,
            r#"<input class="f" id="org" autocomplete="organization" aria-label="Company" style="top:400px;opacity:0.05">"#,
            r#"<input class="f" id="line2" autocomplete="address-line2" aria-label="Apartment" style="top:1500px">"#,
            r#"<input class="f" id="full" autocomplete="name" aria-label="Full name" style="top:520px">"#,
            r#"<div id="clip"><input id="country" autocomplete="country-name" aria-label="Country"></div><div id="ov"></div>"#,
            // Fix round 2: on screen, 8x8 or more, hit-testable, hidden only by style.
            r#"<input class="g" id="hf1" autocomplete="country-name" aria-label="Filter opacity" style="top:20px;filter:opacity(0)">"#,
            r#"<div class="gw" style="top:60px;filter:blur(3px)"><input id="hf2" autocomplete="tel" aria-label="Filter blur"></div>"#,
            r#"<input class="g" id="hf3" autocomplete="email" aria-label="Masked" style="top:100px;-webkit-mask-image:linear-gradient(transparent,transparent);mask-image:linear-gradient(transparent,transparent)">"#,
            r#"<input class="g" id="hf4" autocomplete="organization" aria-label="Ink" style="top:140px;border:0;background:transparent;color:#fff">"#
        ),
        "dup" => r#"<input class="f" id="city2" name="city2" autocomplete="address-level2" aria-label="Town" style="top:320px">"#,
        "long" => concat!(
            r#"<input class="f" id="org" autocomplete="organization" aria-label="Company or organization name as it should appear on the shipping label for this order" style="top:320px">"#,
            r#"<input class="f" id="country" autocomplete="country-name" aria-label="Country or region where this order will be delivered, as written on the address" style="top:360px">"#,
            r#"<input class="f" id="phone" type="tel" autocomplete="tel" aria-label="Phone number the carrier can call about this delivery if something goes wrong" style="top:400px">"#,
            r#"<input class="f" id="email" type="email" autocomplete="email" aria-label="Email address for the receipt and the tracking updates for this order" style="top:440px">"#
        ),
        "frame" => r#"<iframe id="fr" style="position:absolute;left:40px;top:340px;width:320px;height:60px" srcdoc="<input id=x autocomplete=address-level2>"></iframe>"#,
        _ => "",
    };
    // The hidden kind's form has a harmless filter (drop-shadow and a little grayscale): its six visible fields still fill.
    let css = if kind == "hidden" { "#f{filter:drop-shadow(0 1px 2px rgba(0,0,0,.3)) grayscale(0.2)}.g,.gw{position:absolute;left:380px;width:150px;height:28px;box-sizing:border-box}.gw input{width:100%;height:100%;box-sizing:border-box}" } else { "" };
    let after = if kind == "outside" { r#"<input class="f" id="email" form="f" autocomplete="email" aria-label="Email" style="top:320px">"# } else { "" };
    AF_PAGE.replace("__EXTRA__", extra).replace("__AFTER__", after).replace("__CITY__", if kind == "pre" { r#" value="Prefilled""# } else { "" }).replace("__CSS__", css).replace("__N__", &n).replace("__K__", &kind)
}

/// The fixture address (no real person).
fn af_fixture() -> Address {
    Address {
        given: "Testa".into(),
        family: "Fixturo".into(),
        org: "Example Org".into(),
        street1: "1 Example Way".into(),
        street2: "Unit 2".into(),
        city: "Springfield".into(),
        state: "TX".into(),
        zip: "75001".into(),
        country: "US".into(),
        phone: "+1 555 0100".into(),
        email: "testa@example.com".into(),
        ..Default::default()
    }
}

/// A fixture value of 195 to 200 characters made of `w` and a counter (spaces, so it wraps like real
/// text; a trailing space is trimmed).
fn af_long(w: &str) -> String {
    let mut s = String::new();
    for n in 1.. {
        if s.len() >= 210 {
            break;
        }
        s.push_str(&format!("{w}{n:02} "));
    }
    s.truncate(200);
    s.trim_end().into()
}

/// Puts the switches back when dropped (a panic too).
struct AfReset;

impl Drop for AfReset {
    fn drop(&mut self) {
        crate::passwords::TEST_HTTP.store(false, Ordering::SeqCst);
        channel::NO_RELOAD.store(false, Ordering::SeqCst);
        af::test::HOLD.store(false, Ordering::SeqCst);
        af::test::GO.store(true, Ordering::SeqCst);
        af::test::press(None);
        *crate::mac::auth::TEST_ANSWER.lock().unwrap_or_else(|e| e.into_inner()) = Some(Err(crate::mac::auth::AuthError::Unavailable));
        store::RESET_YES.store(false, Ordering::SeqCst);
        store::backend::UNTRUSTED.store(false, Ordering::SeqCst);
        *store::backend::PROFILE.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *store::backend::ITEMS.lock().unwrap_or_else(|e| e.into_inner()) = None;
        store::forget();
    }
}

impl Run {
    pub(super) fn autofill_group(&mut self) {
        let _reset = AfReset;
        *store::backend::PROFILE.lock().unwrap() = Some("selftest-af".into());
        *store::backend::ITEMS.lock().unwrap() = None;
        store::forget();
        let mut opened = vec![];
        let r = self.af_ipc();
        self.report("autofill P1: IPC add, edit, delete from the chrome hit the fake only (the real Keychain has no Iron Autofill selftest item)", r);
        let r = self.af_reset();
        self.report("autofill: an item other programs can read is refused with a clear message and nothing is written; Reset Saved Addresses deletes it only after the confirm says yes", r);
        // Fill presses pass Touch ID (the seam) unless a line says otherwise.
        *crate::mac::auth::TEST_ANSWER.lock().unwrap() = Some(Ok(()));
        // The fill lines need one saved address.
        if let Err(e) = store::save(None, None, af_fixture()) {
            self.report("autofill: save the fixture address", Err(e.into()));
            return;
        }
        crate::passwords::TEST_HTTP.store(true, Ordering::SeqCst);
        let r = self.af_no_script(&mut opened);
        self.report("autofill: pages with no AutoFill use run autofill.js 0 times and keep no state (nothing at load or idle)", r);
        let r = self.af_cancel(&mut opened);
        self.report("autofill: Cancel in the preview leaves the DOM empty and drops the kept state; the preview names the origin and profile and each value", r);
        let filled = self.af_visible(&mut opened);
        let sealed = filled.as_ref().ok().map(|(_, id)| *id);
        self.report("autofill: Fill fills exactly the visible targets with the shown values (select by option, textarea on lines), input and change events fire, nothing is submitted, the tab is sealed", filled.map(|(m, _)| m));
        let r = self.af_hidden(&mut opened);
        self.report("autofill: hidden fields (display none, 1 px, opacity 0.05, clipped, off screen, covered, filter opacity(0), filter blur on a parent, a mask, white text on white with no border or background) stay empty; the off-screen one is listed; a harmless drop-shadow on the form still fills (control noafstyle)", r);
        let r = self.af_touch(&mut opened);
        self.report("autofill: Fill asks Touch ID (\"fill an address on <host>\") before any write; a no or no Touch ID fills nothing (control noaftouch)", r);
        let r = self.af_outside(&mut opened);
        self.report("autofill: a field outside the form tied to it by form= fills like the others", r);
        let r = self.af_refusals(&mut opened);
        self.report("autofill: refused with nothing filled and no preview: two fields of one kind, focus in a frame, an http page, no focused field", r);
        let r = self.af_long_preview(&mut opened);
        self.report("autofill: a preview with 200-character values in every field and long labels shows every value whole: the text is as tall as AppKit says it needs and scrolls (control afclip)", r);
        let r = self.af_rebind(&mut opened);
        self.report("autofill: the page repurposes a target during the preview (new id, label \"Tax ID\", another form, same box, type, name and autocomplete), or changes a label and changes it back: nothing is filled; class, style, aria-invalid and an error line still fill (control noafbind)", r);
        let r = self.af_swap(&mut opened);
        self.report("autofill: the page moves a target during the fill: Iron stops there and reports the partial fill honestly (control noafcheck)", r);
        let r = self.af_pre(&mut opened);
        self.report("autofill: a field that already holds text is never overwritten and is listed as such", r);
        let r = self.af_trigger(&mut opened);
        self.report("autofill: Claude's computer tool refuses a Cmd key (no scan, no preview); the trigger gate refuses a Claude-tagged or missing current event (called directly); a start off the main thread scans nothing; af_fill is handled on the main thread (control noaftag)", r);
        let r = self.af_panel(&mut opened);
        self.report("autofill: while a preview waits, Claude's Return and click in its own tab fill nothing (the sheet is never shown in selftests: a real sheet is a hand check); the press gate refuses a Claude-tagged click or Return (called directly, control noafpanel); sharing the tab closes the preview", r);
        let r = self.af_scripted(&mut opened);
        self.report("autofill: a scripted family is refused at step 1 with no reload; a script between the preview and Fill makes the page load again and fills nothing (control fillscripted)", r);
        let r = match sealed {
            Some(id) => self.af_agent(id),
            None => Err("no filled tab (the fill line failed)".into()),
        };
        self.report("autofill: after a fill read_page shows the filled fields as [hidden] with no value, the screenshot masks the textarea and the select, javascript_tool refuses the tab (control noafmark)", r);
        for id in opened {
            let _ = tabs::close(&self.app, id);
        }
        println!("NEEDS ALI Settings (Cmd+,) > Show saved addresses: add one, edit it, delete it. Then on a real https checkout click the first address field, Edit > AutoFill Address...: the sheet names the site, the profile and every field with its value; Fill is grey for half a second; Fill fills only those fields. A rebuilt Iron asks the Keychain once (Always Allow). A real menu click must open the preview (not \"Iron could not tell that you chose AutoFill\"). With long values the preview opens at \"Will fill\", scrolls, and the address pop-up switches the text. Fill asks Touch ID (\"fill an address on ...\"); Cancel there fills nothing. With the sidebar on another tab, ask Claude to press Return or click while the preview is open: nothing fills. Settings > Reset Saved Addresses: Cancel keeps them, Delete All empties the list.");
    }

    fn af_ipc(&self) -> Result<String, String> {
        let (r0, w0) = (store::backend::READS.load(Ordering::SeqCst), store::backend::WRITES.load(Ordering::SeqCst));
        let items = || store::backend::ITEMS.lock().unwrap().as_ref().and_then(|m| m.get("Iron Autofill selftest-af/addresses").cloned());
        let list = || items().and_then(|b| store::parse(&b).ok()).unwrap_or_default();
        self.chrome_eval("window.__TAURI_INTERNALS__.invoke('address_save', { index: null, was: null, address: { given: 'Ipc', city: 'First\\u202e' } })")?;
        wait_for(Duration::from_secs(5), || list().len() == 1).ok_or(format!("add: {:?}", list()))?;
        let a = list()[0].clone();
        if a.city != "First" {
            return Err(format!("the bidi character was kept: {:?}", a.city));
        }
        let was = serde_json::to_string(&a).map_err(|e| e.to_string())?;
        self.chrome_eval(&format!("window.__TAURI_INTERNALS__.invoke('address_save', {{ index: 0, was: {was}, address: {{ given: 'Ipc', city: 'Second' }} }})"))?;
        wait_for(Duration::from_secs(5), || list().first().is_some_and(|a| a.city == "Second")).ok_or(format!("edit: {:?}", list()))?;
        // An edit against an old copy is refused.
        self.chrome_eval(&format!("window.__TAURI_INTERNALS__.invoke('address_save', {{ index: 0, was: {was}, address: {{ given: 'Stale' }} }})"))?;
        sleep(Duration::from_millis(500));
        if list()[0].given != "Ipc" {
            return Err("an edit of an old copy went through".into());
        }
        let was = serde_json::to_string(&list()[0]).map_err(|e| e.to_string())?;
        self.chrome_eval(&format!("window.__TAURI_INTERNALS__.invoke('address_delete', {{ index: 0, was: {was} }})"))?;
        wait_for(Duration::from_secs(5), || list().is_empty() && items().is_some()).ok_or(format!("delete: {:?}", list()))?;
        let (r, w) = (store::backend::READS.load(Ordering::SeqCst) - r0, store::backend::WRITES.load(Ordering::SeqCst) - w0);
        // The real Keychain: attributes only (no -w), so no prompt and no data.
        let real = std::process::Command::new("/usr/bin/security").args(["find-generic-password", "-s", "Iron Autofill selftest-af"]).output().map_err(|e| e.to_string())?;
        if real.status.success() {
            return Err("an Iron Autofill selftest item is in the real Keychain".into());
        }
        Ok(format!("add (bidi stripped), edit, a stale edit refused, delete; the fake saw {r} read(s) and {w} write(s); the real Keychain has no such item"))
    }

    /// A fixture form in a new active tab, loaded, with `sel` focused (if any).
    fn af_open(&self, n: &str, kind: &str, focus: Option<&str>, opened: &mut Vec<u32>) -> Result<u32, String> {
        let url = self.fx.url("127.0.0.1", &format!("/afform?n={n}&kind={kind}"));
        let id = tabs::open(&self.app, Url::parse(&url).map_err(|e| e.to_string())?)?;
        opened.push(id);
        wait_for(Duration::from_secs(15), || self.fx.report(&format!("{n}-ready")).is_some()).ok_or(format!("{n} did not load"))?;
        let want = Url::parse(&url).map_err(|e| e.to_string())?;
        wait_for(Duration::from_secs(10), || tabs::fill_spot(&self.app, id, None).is_ok_and(|s| s.url == want.as_str())).ok_or(format!("{n}: never the active loaded tab"))?;
        if let Some(sel) = focus {
            let got = self.private_eval(&format!("tab-{id}"), &format!("document.getElementById('{sel}').focus(); document.activeElement.id"))?;
            if got != sel {
                return Err(format!("{n}: {sel} did not take the focus ({got})"));
            }
        }
        Ok(id)
    }

    /// Every field's value in tab `id`: {id: value}.
    fn af_values(&self, id: u32) -> Result<Value, String> {
        let t = self.private_eval(&format!("tab-{id}"), "JSON.stringify(Object.fromEntries(Array.prototype.map.call(document.querySelectorAll('input,select,textarea'), function (e) { return [e.id, e.value]; })))")?;
        serde_json::from_str(&t).map_err(|e| format!("{e}: {t}"))
    }

    fn af_go(&self) -> thread::JoinHandle<Result<String, String>> {
        let app = self.app.clone();
        thread::spawn(move || af::run(&app, None))
    }

    /// The open preview's title and texts, waiting up to 5 s.
    fn af_preview(&self) -> Option<(String, Vec<String>)> {
        wait_for(Duration::from_secs(5), || af::test::SHOWN.lock().unwrap().is_some())?;
        af::test::SHOWN.lock().unwrap().as_ref().map(|(_, t, x)| (t.clone(), x.clone()))
    }

    fn af_join(h: thread::JoinHandle<Result<String, String>>) -> Result<String, String> {
        h.join().map_err(|_| "the fill panicked".to_string())?
    }

    fn af_no_script(&self, opened: &mut Vec<u32>) -> Result<String, String> {
        let runs = af::RUNS.load(Ordering::SeqCst);
        let mut ids = vec![];
        for k in 0..3 {
            ids.push(self.af_open(&format!("afns{k}"), "", Some("given"), opened)?);
        }
        sleep(Duration::from_millis(500));
        let state: Vec<String> = ids.iter().map(|id| self.private_eval(&format!("tab-{id}"), "typeof window.__ironAuto").unwrap_or_else(|e| e)).collect();
        let after = af::RUNS.load(Ordering::SeqCst) - runs;
        if after != 0 || state.iter().any(|s| s != "undefined") {
            return Err(format!("autofill.js ran {after} times; Iron's state in the pages: {state:?}"));
        }
        Ok("3 pages loaded and focused: autofill.js ran 0 times, no state in the pages (the memory probe is not needed: nothing is injected)".into())
    }

    fn af_cancel(&self, opened: &mut Vec<u32>) -> Result<String, String> {
        let id = self.af_open("afc", "", Some("given"), opened)?;
        let h = self.af_go();
        let (title, texts) = self.af_preview().ok_or("no preview")?;
        af::test::press(None);
        let r = Self::af_join(h);
        let v = self.af_values(id)?;
        let state = self.private_eval(&format!("tab-{id}"), "String(window.__ironAuto && window.__ironAuto.s)")?;
        let empty = ["given", "family", "street", "city", "state", "zip", "note"].iter().all(|k| v[*k] == "");
        let origin = self.fx.url("127.0.0.1", "");
        let want = ["First name \u{201C}First name\u{201D}: Testa", "Street \u{201C}Street\u{201D}: 1 Example Way / Unit 2 (2 lines)", "State \u{201C}State\u{201D}: TX (the choice Texas)", "ZIP or postal code \u{201C}ZIP\u{201D}: 75001", "Not an address field \u{201C}Note\u{201D}: no match"];
        let missing: Vec<&str> = want.iter().filter(|w| !texts[0].contains(**w)).copied().collect();
        if r.is_ok() || !empty || state != "null" || !title.contains(origin.trim_end_matches('/')) || !title.contains("profile") || !missing.is_empty() || tabs::is_sealed(&self.app, id) {
            return Err(format!("run {r:?}, values {v}, state {state}, title {title:?}, missing rows {missing:?}, text {:?}", texts[0]));
        }
        Ok(format!("{title}; rows as shown; after Cancel every field empty, state dropped, not sealed"))
    }

    fn af_visible(&self, opened: &mut Vec<u32>) -> Result<(String, u32), String> {
        let id = self.af_open("afv", "", Some("street"), opened)?;
        self.private_eval(&format!("tab-{id}"), "window.__ev = 0; document.addEventListener('input', function () { window.__ev++; }, true); document.addEventListener('change', function () { window.__ev++; }, true); 'ok'")?;
        let h = self.af_go();
        self.af_preview().ok_or("no preview")?;
        sleep(Duration::from_millis(200));
        af::test::press(Some(0));
        let r = Self::af_join(h);
        let v = self.af_values(id)?;
        let ev = self.private_eval(&format!("tab-{id}"), "String(window.__ev)")?;
        sleep(Duration::from_millis(300));
        let want = [("given", "Testa"), ("family", "Fixturo"), ("street", "1 Example Way\nUnit 2"), ("city", "Springfield"), ("state", "TX"), ("zip", "75001"), ("note", "")];
        let wrong: Vec<String> = want.iter().filter(|(k, w)| v[*k] != *w).map(|(k, _)| format!("{k}={}", v[*k])).collect();
        let submitted = self.fx.report("afv-submit").is_some();
        if r.as_deref() != Ok("Filled 6 fields.") || !wrong.is_empty() || ev != "12" || submitted || !tabs::is_sealed(&self.app, id) {
            return Err(format!("run {r:?}, wrong {wrong:?}, events {ev}, submitted {submitted}, sealed {}", tabs::is_sealed(&self.app, id)));
        }
        Ok(("Filled 6 fields; values match (state TX, street on 2 lines), #note empty, 12 events, not submitted, sealed".into(), id))
    }

    fn af_hidden(&self, opened: &mut Vec<u32>) -> Result<String, String> {
        let id = self.af_open("afh", "hidden", Some("given"), opened)?;
        let h = self.af_go();
        let (_, texts) = self.af_preview().ok_or("no preview")?;
        af::test::press(Some(0));
        let r = Self::af_join(h);
        let v = self.af_values(id)?;
        let hidden = ["email", "phone", "org", "line2", "full", "country", "hf1", "hf2", "hf3", "hf4"];
        let leaked: Vec<&str> = hidden.iter().filter(|k| v[**k] != "").copied().collect();
        let listed = texts[0].contains("Street line 2 \u{201C}Apartment\u{201D}: not on screen, not filled");
        let in_fill = texts[0].split("Not filled:").next().unwrap_or("");
        let named: Vec<&str> = ["Email", "Phone", "Company", "Full name", "Country", "Filter opacity", "Filter blur", "Masked", "Ink"].into_iter().filter(|n| in_fill.contains(&format!("\u{201C}{n}\u{201D}"))).collect();
        if r.as_deref() != Ok("Filled 6 fields.") || !leaked.is_empty() || !listed || !named.is_empty() || v["given"] != "Testa" {
            return Err(format!("run {r:?}, hidden fields with a value {leaked:?}, off-screen listed {listed}, hidden in the fill list {named:?}, text {:?}", texts[0]));
        }
        Ok("6 visible filled under a drop-shadow form; display none, 1 px, opacity 0.05, clipped, off screen, covered, filter opacity(0), parent blur, mask and white-on-white all empty and not in the fill list; the off-screen one listed".into())
    }

    fn af_refusals(&self, opened: &mut Vec<u32>) -> Result<String, String> {
        let mut out = vec![];
        let mut check = |what: &str, id: u32, r: Result<String, String>, want: &str, this: &Self| -> Result<(), String> {
            let v = this.af_values(id)?;
            let any = v.as_object().is_some_and(|m| m.values().any(|x| x != "" && x != "Prefilled"));
            let shown = af::test::SHOWN.lock().unwrap().is_some();
            match r {
                Err(e) if e.contains(want) && !any && !shown && !tabs::is_sealed(&this.app, id) => {
                    out.push(format!("{what}: {e}"));
                    Ok(())
                }
                r => Err(format!("{what}: {r:?}, a value in the page {any}, preview {shown}")),
            }
        };
        let d = self.af_open("afd", "dup", Some("given"), opened)?;
        check("two cities", d, Self::af_join(self.af_go()), "two City fields", self)?;
        let f = self.af_open("aff", "frame", None, opened)?;
        let got = self.private_eval(&format!("tab-{f}"), "document.getElementById('fr').contentDocument.getElementById('x').focus(); document.activeElement.id")?;
        if got != "fr" {
            return Err(format!("the frame did not take the focus ({got})"));
        }
        check("focus in a frame", f, Self::af_join(self.af_go()), af::FRAME, self)?;
        let n = self.af_open("afn", "", None, opened)?;
        check("no focused field", n, Self::af_join(self.af_go()), af::NO_FIELD, self)?;
        let p = self.af_open("afp", "", Some("given"), opened)?;
        crate::passwords::TEST_HTTP.store(false, Ordering::SeqCst);
        let r = Self::af_join(self.af_go());
        crate::passwords::TEST_HTTP.store(true, Ordering::SeqCst);
        check("http", p, r, af::NOT_HTTPS, self)?;
        Ok(out.join("; "))
    }

    fn af_long_preview(&self, opened: &mut Vec<u32>) -> Result<String, String> {
        let long = Address {
            given: af_long("Given"),
            family: af_long("Family"),
            org: af_long("Org"),
            street1: af_long("Line one"),
            street2: af_long("Line two"),
            street3: af_long("Line three"),
            city: af_long("City"),
            state: af_long("State"),
            zip: af_long("Zip"),
            country: af_long("Country"),
            phone: af_long("Phone"),
            email: af_long("Mail"),
        };
        let list = store::save(None, None, long).map_err(|e| e.to_string())?;
        let saved = list.last().cloned().ok_or("the long address was not saved")?;
        let r = (|| -> Result<String, String> {
            let id = self.af_open("afl", "long", Some("given"), opened)?;
            let h = self.af_go();
            let (_, texts) = self.af_preview().ok_or("no preview")?;
            let lay = af::test::layout(&self.app);
            af::test::press(None);
            let r = Self::af_join(h);
            let a = &saved;
            let street = format!("{} / {} / {}", a.street1, a.street2, a.street3);
            let want = [&a.given, &a.family, &a.org, &street, &a.city, &a.zip, &a.country, &a.phone, &a.email];
            let text = texts.last().cloned().unwrap_or_default();
            let gone: Vec<String> = want.iter().filter(|w| w.chars().count() < 195 || !text.contains(w.as_str())).map(|w| w.chars().take(12).collect()).collect();
            let missing = gone.len();
            let v = self.af_values(id)?;
            let any = v.as_object().is_some_and(|m| m.values().any(|x| x != ""));
            match lay {
                Some((h, need, scrolls, shows)) if missing == 0 && !any && r.is_err() && h + 0.5 >= need && need > 600.0 && scrolls && shows => Ok(format!("{} values of 195 to 200 characters (street on 3 lines) all in the text; text {h:.0} px for {need:.0} px needed, in a scroll view; Cancel filled nothing", want.len())),
                l => Err(format!("layout (height, needed, in a scroll view, text whole) {l:?}, values missing from the text {gone:?} in {text:?}, a value in the page {any}, run {r:?}")),
            }
        })();
        let list = store::list().map_err(|e| e.to_string())?;
        if let Some(i) = list.iter().position(|a| *a == saved) {
            store::delete(i, &saved).map_err(|e| e.to_string())?;
        }
        r
    }

    fn af_rebind(&self, opened: &mut Vec<u32>) -> Result<String, String> {
        let mut out = vec![];
        let cases = [
            ("afrb", "repurposed", "var g = document.getElementById('given'), l = document.querySelector('label[for=given]'), o = document.createElement('form'); o.id = 'other'; document.body.appendChild(o); g.id = 'taxid'; l.htmlFor = 'taxid'; l.textContent = 'Tax ID'; g.setAttribute('form', 'other'); String(g.form && g.form.id)"),
            ("afrv", "label changed and changed back", "var l = document.querySelector('label[for=given]'); l.textContent = 'Tax ID'; l.textContent = 'First name'; 'other'"),
            ("afrk", "ordinary page reactions (class, style, aria-invalid, aria-describedby, an error line in the form)", "var g = document.getElementById('given'), d = document.createElement('div'); g.classList.add('touched'); g.style.outline = '1px solid red'; g.setAttribute('aria-invalid', 'true'); g.setAttribute('aria-describedby', 'err'); d.id = 'err'; d.textContent = 'Please check this field'; document.getElementById('f').appendChild(d); 'other'"),
        ];
        for (n, what, js) in cases {
            let id = self.af_open(n, "", Some("given"), opened)?;
            let before = self.private_eval(&format!("tab-{id}"), "JSON.stringify(document.activeElement.getBoundingClientRect())")?;
            let h = self.af_go();
            self.af_preview().ok_or(format!("{what}: no preview"))?;
            let got = self.private_eval(&format!("tab-{id}"), js)?;
            let after = self.private_eval(&format!("tab-{id}"), "JSON.stringify(document.querySelector('input').getBoundingClientRect())")?;
            sleep(Duration::from_millis(100));
            af::test::press(Some(0));
            let r = Self::af_join(h);
            let v = self.af_values(id)?;
            let any = v.as_object().is_some_and(|m| m.values().any(|x| x != ""));
            // The last case must still fill: those changes do not alter what a field is or is called.
            let benign = n == "afrk";
            let ok = if benign { r.as_deref() == Ok("Filled 6 fields.") && v["given"] == "Testa" } else { !any && r.as_ref().err().map(String::as_str) == Some(crate::passwords::CHANGED) };
            if got != "other" || before != after || !ok {
                return Err(format!("{what}: page step {got:?}, box kept {}, values {v}, run {r:?}", before == after));
            }
            out.push(format!("{what}: {}", r.unwrap_or_else(|e| e)));
        }
        Ok(out.join("; "))
    }

    fn af_reset(&self) -> Result<String, String> {
        let key = "Iron Autofill selftest-af/addresses";
        let has = || store::backend::ITEMS.lock().unwrap().as_ref().is_some_and(|m| m.contains_key(key));
        store::save(None, None, af_fixture()).map_err(|e| format!("setup: {e}"))?;
        store::backend::UNTRUSTED.store(true, Ordering::SeqCst);
        store::forget();
        let w = store::backend::WRITES.load(Ordering::SeqCst);
        let (l, s) = (store::list(), store::save(None, None, af_fixture()));
        let wrote = store::backend::WRITES.load(Ordering::SeqCst) != w;
        // Settings' button: the confirm says no first (nothing deleted), then yes.
        self.chrome_eval("window.__TAURI_INTERNALS__.invoke('address_reset').catch(function () {}); 'ok'")?;
        sleep(Duration::from_millis(500));
        let kept = has();
        store::RESET_YES.store(true, Ordering::SeqCst);
        self.chrome_eval("window.__TAURI_INTERNALS__.invoke('address_reset'); 'ok'")?;
        let gone = wait_for(Duration::from_secs(5), || !has()).is_some();
        store::RESET_YES.store(false, Ordering::SeqCst);
        store::backend::UNTRUSTED.store(false, Ordering::SeqCst);
        let after = store::list();
        if l != Err(store::UNTRUSTED) || s != Err(store::UNTRUSTED) || wrote || !kept || !gone || after != Ok(vec![]) {
            return Err(format!("list {l:?}, save {s:?}, wrote {wrote}, kept after a no {kept}, gone after a yes {gone}, list after {after:?}"));
        }
        Ok(format!("refused: {}; no write; a no kept it, a yes deleted it; the list is empty and usable", store::UNTRUSTED))
    }

    fn af_touch(&self, opened: &mut Vec<u32>) -> Result<String, String> {
        use crate::mac::auth::{AuthError, TEST_ANSWER, TEST_REASON};
        let mut out = vec![];
        for (n, answer, want) in [("aftd", AuthError::Denied, af::TOUCH_NO), ("aftu", AuthError::Unavailable, af::NO_TOUCH)] {
            let id = self.af_open(n, "", Some("given"), opened)?;
            *TEST_ANSWER.lock().unwrap() = Some(Err(answer));
            TEST_REASON.lock().unwrap().clear();
            let h = self.af_go();
            let shown = self.af_preview().is_some();
            af::test::press(Some(0));
            let r = Self::af_join(h);
            *TEST_ANSWER.lock().unwrap() = Some(Ok(()));
            let reason = TEST_REASON.lock().unwrap().clone();
            let v = self.af_values(id)?;
            let any = v.as_object().is_some_and(|m| m.values().any(|x| x != ""));
            if !shown || any || r.as_ref().err().map(String::as_str) != Some(want) || reason != "fill an address on 127.0.0.1" || tabs::is_sealed(&self.app, id) {
                return Err(format!("{answer:?}: preview {shown}, a value {any}, run {r:?}, reason {reason:?}"));
            }
            out.push(format!("{answer:?}: {want}"));
        }
        Ok(format!("{} (asked \"fill an address on 127.0.0.1\")", out.join("; ")))
    }

    fn af_outside(&self, opened: &mut Vec<u32>) -> Result<String, String> {
        let id = self.af_open("afo", "outside", Some("given"), opened)?;
        let h = self.af_go();
        self.af_preview().ok_or("no preview")?;
        af::test::press(Some(0));
        let r = Self::af_join(h);
        let v = self.af_values(id)?;
        if r.as_deref() != Ok("Filled 7 fields.") || v["email"] != "testa@example.com" {
            return Err(format!("run {r:?}, email {}", v["email"]));
        }
        Ok("Filled 7 fields, the form= email outside the form included".into())
    }

    fn af_swap(&self, opened: &mut Vec<u32>) -> Result<String, String> {
        let id = self.af_open("afs", "swap", Some("given"), opened)?;
        let h = self.af_go();
        self.af_preview().ok_or("no preview")?;
        af::test::press(Some(0));
        let r = Self::af_join(h);
        let v = self.af_values(id)?;
        let filled: Vec<&str> = ["given", "family", "street", "city", "state", "zip"].into_iter().filter(|k| v[*k] != "").collect();
        match r {
            Err(e) if e == "Filled 3 of 6 (first name, last name, street). The page changed, so Iron stopped." && filled == ["given", "family", "street"] => Ok(e),
            r => Err(format!("run {r:?}, filled {filled:?}")),
        }
    }

    fn af_pre(&self, opened: &mut Vec<u32>) -> Result<String, String> {
        let id = self.af_open("afpre", "pre", Some("given"), opened)?;
        let h = self.af_go();
        let (_, texts) = self.af_preview().ok_or("no preview")?;
        af::test::press(Some(0));
        let r = Self::af_join(h);
        let v = self.af_values(id)?;
        let listed = texts[0].contains("City \u{201C}City\u{201D}: already holds text, never overwritten");
        if r.as_deref() != Ok("Filled 5 fields.") || v["city"] != "Prefilled" || !listed {
            return Err(format!("run {r:?}, city {}, listed {listed}", v["city"]));
        }
        Ok("5 filled; #city kept \"Prefilled\" and was listed".into())
    }

    fn af_trigger(&self, opened: &mut Vec<u32>) -> Result<String, String> {
        let _a = self.af_open("aft", "", Some("given"), opened)?;
        let b = self.agent_page("127.0.0.1", "/afform?n=aftb")?;
        opened.push(b);
        let runs = af::RUNS.load(Ordering::SeqCst);
        let (asked, rep) = self.dev_call("computer", serde_json::json!({"action": "key", "tabId": b, "text": "cmd+shift+f"}), agent::mark(0), true)?;
        sleep(Duration::from_millis(600));
        let shown = af::test::SHOWN.lock().unwrap().is_some();
        let ran = af::RUNS.load(Ordering::SeqCst) - runs;
        // The trigger gate itself: a tagged current event is refused, an untagged one is not.
        let ts = 4_242_424.25f64;
        crate::mac::input::test_tag(ts);
        let (tagged, plain, none) = (af::trigger_ok(Some(ts.to_bits())), af::trigger_ok(Some(4_242_424.5f64.to_bits())), af::trigger_ok(None));
        // The menu queue's worker had no current event: a start off the main thread scans nothing.
        let runs2 = af::RUNS.load(Ordering::SeqCst);
        af::start(&self.app);
        sleep(Duration::from_millis(600));
        let (shown2, ran2) = (af::test::SHOWN.lock().unwrap().is_some(), af::RUNS.load(Ordering::SeqCst) - runs2);
        if shown2 {
            af::test::press(None);
            sleep(Duration::from_millis(500));
        }
        // The menu item is handled in menu::direct (main thread), never queued to the worker.
        let app = self.app.clone();
        let routed = self.on_main(move || crate::menu::direct(&app, "af_fill"))?;
        sleep(Duration::from_millis(600));
        if af::test::SHOWN.lock().unwrap().is_some() {
            af::test::press(None);
            sleep(Duration::from_millis(500));
        }
        if !rep.error || shown || ran != 0 || tagged || !plain || none || shown2 || ran2 != 0 || !routed {
            return Err(format!("key reply error {} (asked {asked}), preview {shown}, scans {ran}, tagged trigger ok {tagged}, plain ok {plain}, no event ok {none}; off-main start: preview {shown2}, scans {ran2}; af_fill handled by menu::direct {routed}", rep.error));
        }
        Ok(format!("the computer tool refuses Cmd keys ({:.60}...); no preview and 0 scans; tagged trigger refused, untagged allowed, no event refused; a start off the main thread scanned nothing; af_fill is handled on the main thread (menu::direct)", rep.text))
    }

    fn af_panel(&self, opened: &mut Vec<u32>) -> Result<String, String> {
        use objc2_app_kit::NSEventType;
        let b = self.agent_page("127.0.0.1", "/afform?n=afpb")?;
        opened.push(b);
        let a = self.af_open("afpa", "", Some("given"), opened)?;
        let h = self.af_go();
        self.af_preview().ok_or("no preview")?;
        let s = agent::mark(0);
        let (_, k) = self.dev_call("computer", serde_json::json!({"action": "key", "tabId": b, "text": "Return"}), s, true)?;
        let _ = self.dev_call("computer", serde_json::json!({"action": "screenshot", "tabId": b}), s, true)?;
        let (_, c) = self.dev_call("computer", serde_json::json!({"action": "left_click", "tabId": b, "coordinate": [100, 30]}), s, true)?;
        sleep(Duration::from_millis(800));
        let still = af::test::SHOWN.lock().unwrap().is_some() && !h.is_finished();
        let v = self.af_values(a)?;
        let any = v.as_object().is_some_and(|m| m.values().any(|x| x != ""));
        // Sharing the tab (Claude's group) closes the preview with nothing filled.
        tabs::share(&self.app, a, true)?;
        let r = Self::af_join(h);
        let _ = tabs::share(&self.app, a, false);
        let v2 = self.af_values(a)?;
        let any2 = v2.as_object().is_some_and(|m| m.values().any(|x| x != ""));
        // The press gate: a Claude-tagged click or Return in the sheet never counts; the same untagged does.
        let ts = 4_343_434.25f64;
        crate::mac::input::test_tag(ts);
        let late = af::MIN_SHOWN + Duration::from_millis(50);
        let tagged = af::accept(Some(NSEventType::LeftMouseUp), ts.to_bits(), 9, 9, late) || af::accept(Some(NSEventType::KeyDown), ts.to_bits(), 9, 9, late);
        let plain = af::accept(Some(NSEventType::LeftMouseUp), 4_343_434.5f64.to_bits(), 9, 9, late);
        if k.error || c.error || !still || any || any2 || r.as_ref().err().map(String::as_str) != Some(crate::passwords::CHANGED) || tagged || !plain {
            return Err(format!("Claude key error {} click error {}, preview still open {still}, a value {any}/{any2}, after sharing {r:?}, tagged press counts {tagged}, plain counts {plain}", k.error, c.error));
        }
        Ok(format!("Claude's Return and click reached its own tab (no error: {}, {}); the preview stayed open, nothing filled; sharing closed it (\"The page changed. Nothing was filled.\"); a tagged press is refused, an untagged one counts", !k.error, !c.error))
    }

    fn af_scripted(&self, opened: &mut Vec<u32>) -> Result<String, String> {
        // Step 1: Claude ran a script in the page earlier.
        let id = self.af_open("afsc", "", Some("given"), opened)?;
        let l = format!("tab-{id}");
        let script = |this: &Self| -> Result<(), String> {
            tabs::share(&this.app, id, true)?;
            wait_for(Duration::from_secs(10), || tabs::group(&this.app).iter().any(|g| g.id == id && !g.frozen)).ok_or("the shared tab stayed frozen")?;
            let (_, e, t) = this.dev_js(id, "document.body.dataset.claude = 'ran'; 'ok'", agent::mark(0))?;
            tabs::share(&this.app, id, false)?;
            tabs::switch(&this.app, id)?;
            sleep(Duration::from_millis(300));
            if e {
                return Err(format!("javascript_tool: {t}"));
            }
            Ok(())
        };
        // The unshare's own fresh load cannot start (as when it fails): the page stays scripted.
        channel::NO_RELOAD.store(true, Ordering::SeqCst);
        let s1 = script(self);
        let nav = {
            let l = l.clone();
            self.on_main(move || channel::nav_of(&l))?
        };
        self.private_eval(&l, "document.getElementById('given').focus(); 'ok'")?;
        let r1 = Self::af_join(self.af_go());
        sleep(Duration::from_millis(800));
        let nav1 = {
            let l = l.clone();
            self.on_main(move || channel::nav_of(&l))?
        };
        channel::NO_RELOAD.store(false, Ordering::SeqCst);
        s1?;
        let v1 = self.af_values(id)?;
        if r1.as_ref().err().map(String::as_str) != Some(af::SCRIPTED) || nav1 != nav || v1["given"] != "" {
            return Err(format!("step 1: {r1:?}, reloaded {}, given {}", nav1 != nav, v1["given"]));
        }
        // Step 5: the script runs between the preview and Fill.
        let id2 = self.af_open("afsr", "", Some("given"), opened)?;
        let l2 = format!("tab-{id2}");
        af::test::GO.store(false, Ordering::SeqCst);
        af::test::HOLD.store(true, Ordering::SeqCst);
        let h = self.af_go();
        self.af_preview().ok_or("no preview")?;
        af::test::press(Some(0));
        wait_for(Duration::from_secs(5), || af::test::HELD.load(Ordering::SeqCst)).ok_or("the fill did not reach step 5")?;
        let nav2 = {
            let l = l2.clone();
            self.on_main(move || channel::nav_of(&l))?
        };
        let id_s = id2;
        channel::NO_RELOAD.store(true, Ordering::SeqCst);
        let s2 = (|| -> Result<(), String> {
            tabs::share(&self.app, id_s, true)?;
            wait_for(Duration::from_secs(10), || tabs::group(&self.app).iter().any(|g| g.id == id_s && !g.frozen)).ok_or("the shared tab stayed frozen")?;
            let (_, e, t) = self.dev_js(id_s, "document.body.dataset.claude = 'ran'; 'ok'", agent::mark(0))?;
            tabs::share(&self.app, id_s, false)?;
            tabs::switch(&self.app, id_s)?;
            if e {
                return Err(format!("javascript_tool: {t}"));
            }
            Ok(())
        })();
        sleep(Duration::from_millis(300)); // the unshare's main-thread step (no load starts)
        // The fill's own refusal loads the page again (seal_if_same's end_scripts).
        channel::NO_RELOAD.store(false, Ordering::SeqCst);
        af::test::GO.store(true, Ordering::SeqCst);
        let r2 = Self::af_join(h);
        s2?;
        let reloaded = wait_for(Duration::from_secs(10), || {
            let l = l2.clone();
            self.on_main(move || channel::nav_of(&l)).ok().flatten().is_some_and(|n| Some(n) != nav2)
        });
        sleep(Duration::from_millis(500));
        let v2 = self.af_values(id2)?;
        if r2.as_ref().err().map(String::as_str) != Some(af::RACE) || reloaded.is_none() || v2["given"] != "" {
            return Err(format!("step 5: {r2:?}, reloaded {}, given {}", reloaded.is_some(), v2["given"]));
        }
        Ok(format!("step 1: {}; step 5: {} (the page loaded again, empty)", af::SCRIPTED, af::RACE))
    }

    fn af_agent(&self, id: u32) -> Result<String, String> {
        let mut bad = vec![];
        let _ = tabs::switch(&self.app, id);
        tabs::share(&self.app, id, true)?;
        let s = agent::stops();
        let r = self.direct("read_page", serde_json::json!({"tabId": id}), s);
        let data = Self::data(&r.text);
        let hidden = data["elements"].as_array().into_iter().flatten().filter(|e| e["value"] == crate::agent_tools::HIDDEN).count();
        let leaks: Vec<&str> = ["Testa", "Fixturo", "1 Example Way", "Springfield", "75001", "Texas"].into_iter().filter(|v| r.text.contains(v)).collect();
        if r.error || hidden < 5 || !leaks.is_empty() {
            bad.push(format!("read_page: error {}, [hidden] {hidden}, values in it {leaks:?}", r.error));
        }
        for el in ["street", "state"] {
            match self.pw_masked(id, &format!("document.getElementById('{el}')"), s) {
                Ok(true) => {}
                m => bad.push(format!("screenshot: #{el} masked {m:?}")),
            }
        }
        let calls = channel::PAGE_CALLS.load(Ordering::SeqCst);
        let js = self.direct("javascript_tool", serde_json::json!({"action": "javascript_exec", "text": "document.title", "tabId": id}), s);
        if !js.error || js.text != crate::agent_tools::JS_SEALED || channel::PAGE_CALLS.load(Ordering::SeqCst) != calls {
            bad.push(format!("javascript_tool: {:?}", js.text));
        }
        let _ = tabs::share(&self.app, id, false);
        if bad.is_empty() {
            Ok(format!("read_page: {hidden} fields [hidden], no filled value; the textarea and the select masked; javascript_tool refused"))
        } else {
            Err(bad.join("; "))
        }
    }
}
