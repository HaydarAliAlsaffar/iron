// Page tools Ali starts from the menu (QoL D5, E8, E10, E12): Save Page As, Take Screenshot, Share,
// and the Spelling and Grammar items. All of it is AppKit and WebKit's public API.
// Files land only where Ali picks them: a save panel as a sheet on the window, shown after the page
// is captured. No file is written when he cancels, and nothing here touches downloads.rs.
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{NSBitmapImageRep, NSBitmapImageFileType, NSImage, NSMenu, NSMenuItem, NSModalResponseOK, NSSavePanel, NSView, NSWindow};
use objc2_foundation::{MainThreadMarker, NSArray, NSData, NSDictionary, NSError, NSString, NSURL};
use objc2_web_kit::WKWebView;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::Mutex;

/// The selftest answers the sheet instead of a person: Some(Some(path)) picks that file, Some(None)
/// cancels, None shows the real sheet.
pub static TEST_PICK: Mutex<Option<Option<PathBuf>>> = Mutex::new(None);

/// The selftest answers File > Open File's panel (QoL 2): Some(Some(path)) picks that file, Some(None) cancels,
/// None shows the real panel.
pub static TEST_OPEN: Mutex<Option<Option<PathBuf>>> = Mutex::new(None);

/// File > Open File: an open panel for one local web page (.html, .htm, .xhtml). The file Ali picks, or
/// None. The panel only filters; `tabs::open_file` checks the file and its folder again before any load.
/// Call from a worker thread (it waits for the main thread).
pub fn choose_page(app: &tauri::AppHandle) -> Option<PathBuf> {
    if let Some(answer) = TEST_OPEN.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        return answer;
    }
    let (tx, rx) = std::sync::mpsc::channel::<Option<PathBuf>>();
    app.run_on_main_thread(move || {
        let Some(mtm) = MainThreadMarker::new() else { return };
        let p = objc2_app_kit::NSOpenPanel::openPanel(mtm);
        p.setCanChooseDirectories(false);
        p.setCanChooseFiles(true);
        p.setAllowsMultipleSelection(false);
        #[allow(deprecated)]
        p.setAllowedFileTypes(Some(&NSArray::from_slice(&[&*NSString::from_str("html"), &*NSString::from_str("htm"), &*NSString::from_str("xhtml")])));
        objc2_app_kit::NSApplication::sharedApplication(mtm).activate();
        let picked = (p.runModal() == NSModalResponseOK).then(|| p.URL().and_then(|u| u.path()).map(|s| PathBuf::from(s.to_string()))).flatten();
        let _ = tx.send(picked);
    })
    .ok()?;
    rx.recv().ok().flatten()
}

/// The selftest records what the share picker would have been given: (address, title) per call.
#[cfg(feature = "selftest")]
pub static TEST_SHARED: Mutex<Option<Vec<(String, String)>>> = Mutex::new(None);

const MAX_NAME: usize = 100;

/// A file name from a page title: no path separators, colons or control characters, not empty, short.
pub fn file_name(title: &str, ext: &str) -> String {
    let clean: String = title.chars().map(|c| if c.is_control() || matches!(c, '/' | '\\' | ':') { ' ' } else { c }).collect();
    let clean = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    let clean = clean.trim_matches(|c: char| c == '.' || c.is_whitespace()).chars().take(MAX_NAME).collect::<String>();
    format!("{}.{ext}", if clean.is_empty() { "Untitled" } else { &clean })
}

/// Ask where to save `name` (a sheet on `win`), then run `then` with the picked path, on the main
/// thread. Cancel runs nothing. The path always ends with `.ext`.
fn ask_path(win: Option<Retained<NSWindow>>, name: String, ext: &'static str, then: impl FnOnce(PathBuf) + 'static) {
    let with_ext = move |mut p: PathBuf| {
        if p.extension().is_none_or(|e| !e.eq_ignore_ascii_case(ext)) {
            let mut s = p.into_os_string();
            s.push(format!(".{ext}"));
            p = s.into();
        }
        p
    };
    // Read the seam first: the lock must not be held while `then` runs (it reads the seam too).
    let seam = TEST_PICK.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(answer) = seam {
        return if let Some(p) = answer { then(with_ext(p)) };
    }
    let (Some(mtm), Some(win)) = (MainThreadMarker::new(), win) else { return };
    let panel = NSSavePanel::savePanel(mtm);
    panel.setNameFieldStringValue(&NSString::from_str(&name));
    panel.setCanCreateDirectories(true);
    #[allow(deprecated)]
    panel.setAllowedFileTypes(Some(&NSArray::from_slice(&[&*NSString::from_str(ext)])));
    let held = panel.clone();
    let then = std::cell::Cell::new(Some(then));
    let block = block2::RcBlock::new(move |response: isize| {
        let picked = (response == NSModalResponseOK).then(|| held.URL().and_then(|u| u.path()).map(|s| PathBuf::from(s.to_string()))).flatten();
        if let (Some(p), Some(f)) = (picked, then.take()) {
            f(with_ext(p));
        }
    });
    panel.beginSheetModalForWindow_completionHandler(&win, &block);
}

fn note(msg: &str) {
    crate::crumbs::note("pagetools", msg);
}

/// The selftest forces the quarantine step to fail.
#[cfg(feature = "selftest")]
pub static TEST_QUARANTINE_FAILS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Write `bytes` for the file Ali picked, failing closed: a temporary file next to it gets the
/// quarantine mark first, and only then is it renamed into place. If anything fails the temporary
/// file is deleted, the picked name is never created, and Ali is told.
fn write_picked(path: &std::path::Path, bytes: &[u8], what: &str) {
    use std::io::Write;
    let dir = path.parent().unwrap_or_else(|| std::path::Path::new("."));
    let tmp = dir.join(format!(".iron-{}-{}.tmp", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos())));
    let done = (|| -> Result<(), String> {
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp).map_err(|e| e.to_string())?;
        f.write_all(bytes).map_err(|e| e.to_string())?;
        drop(f);
        #[cfg(feature = "selftest")]
        if TEST_QUARANTINE_FAILS.load(std::sync::atomic::Ordering::SeqCst) {
            return Err("the web mark could not be set (test)".into());
        }
        super::ensure_quarantine(&tmp).map_err(|e| format!("the web mark could not be set: {e}"))?;
        std::fs::rename(&tmp, path).map_err(|e| e.to_string())
    })();
    match done {
        Ok(()) => note(&format!("{what} saved")),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            note(&format!("{what} not saved: {e}"));
            // The selftest answers its sheet itself, so it has nobody to read an alert.
            if TEST_PICK.lock().unwrap_or_else(|e| e.into_inner()).is_none() {
                if let Some(mtm) = MainThreadMarker::new() {
                    let alert = objc2_app_kit::NSAlert::new(mtm);
                    alert.setMessageText(&NSString::from_str(&format!("The {what} could not be saved.")));
                    alert.setInformativeText(&NSString::from_str(&e));
                    alert.runModal();
                }
            }
        }
    }
}

/// Export Bookmarks (G4): the Save sheet over the chrome window, then the file (a temporary file next to it, then
/// a rename, so a failed write leaves nothing half made). Ali's own data, so no web safety mark.
pub fn save_bookmarks(app: &tauri::AppHandle, html: String) {
    use std::io::Write;
    let tell = app.clone();
    // The sheet answers on the main thread; the file is written on a worker (a slow or network folder must not freeze the window).
    let write = move |p: PathBuf| {
        std::thread::spawn(move || {
            let dir = p.parent().unwrap_or_else(|| std::path::Path::new("."));
            let tmp = dir.join(format!(".iron-{}-{}.tmp", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos())));
            let done = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp).and_then(|mut f| f.write_all(html.as_bytes())).and_then(|()| std::fs::rename(&tmp, &p));
            match done {
                Ok(()) => note("bookmarks exported"),
                Err(e) => {
                    let _ = std::fs::remove_file(&tmp);
                    note(&format!("bookmarks not exported: {e}"));
                    let _ = tauri::Emitter::emit_to(&tell, crate::ipc_guard::CHROME, "note", "The bookmarks could not be saved.");
                }
            }
        });
    };
    let Some(chrome) = tauri::Manager::get_webview(app, crate::ipc_guard::CHROME) else { return };
    let _ = chrome.with_webview(move |pw| {
        // SAFETY: the chrome's own WKWebView, on the main thread.
        let win = unsafe { pw.inner().cast::<WKWebView>().as_ref() }.and_then(|w| w.window());
        ask_path(win, "Iron Bookmarks.html".into(), "html", write);
    });
}

/// Save Page As (D5): WebKit's own web archive of the page (`createWebArchiveData`), then the sheet,
/// then the file. The archive is taken first, so the page that is saved is the page Ali asked for.
/// Main thread.
pub fn save_page(ptr: *mut c_void, title: String) {
    let Some(wk) = (unsafe { ptr.cast::<WKWebView>().as_ref() }) else { return };
    let win = wk.window();
    let name = file_name(&title, "webarchive");
    let block = block2::RcBlock::new(move |data: *mut NSData, err: *mut NSError| {
        // SAFETY: WebKit passes live objects or null, on the main thread.
        let Some(data) = (unsafe { data.as_ref() }) else {
            let why = unsafe { err.as_ref() }.map_or_else(String::new, |e| e.localizedDescription().to_string());
            return note(&format!("the page could not be archived: {why}"));
        };
        let bytes = data.to_vec();
        ask_path(win.clone(), name.clone(), "webarchive", move |p| write_picked(&p, &bytes, "page"));
    });
    // SAFETY: main thread; WebKit copies the block and calls it once.
    unsafe { wk.createWebArchiveDataWithCompletionHandler(&block) };
}

/// The PNG of a snapshot image (None if it cannot be made).
fn png(img: &NSImage, mtm: MainThreadMarker) -> Option<Vec<u8>> {
    let tiff = img.TIFFRepresentation()?;
    let rep = NSBitmapImageRep::initWithData(mtm.alloc::<NSBitmapImageRep>(), &tiff)?;
    // SAFETY: an empty property dictionary is valid for PNG.
    let data = unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::<objc2_app_kit::NSBitmapImageRepPropertyKey, AnyObject>::new()) }?;
    Some(data.to_vec())
}

/// Take Screenshot (E12): the visible page (the tab's view) as WebKit's own snapshot, saved as a PNG
/// where Ali picks. The picture has the view's size in points times the screen scale in pixels.
/// Main thread.
pub fn screenshot(ptr: *mut c_void, title: String) {
    let (Some(wk), Some(mtm)) = (unsafe { ptr.cast::<WKWebView>().as_ref() }, MainThreadMarker::new()) else { return };
    let win = wk.window();
    let name = file_name(&format!("{title} screenshot"), "png");
    // SAFETY: main thread; a new configuration, which snapshots the whole visible view as it is.
    let cfg = unsafe { objc2_web_kit::WKSnapshotConfiguration::new(mtm) };
    let block = block2::RcBlock::new(move |img: *mut NSImage, _err: *mut NSError| {
        // SAFETY: WebKit passes a live image or null, on the main thread.
        let Some(bytes) = (unsafe { img.as_ref() }).and_then(|i| png(i, mtm)) else { return note("the page could not be photographed") };
        ask_path(win.clone(), name.clone(), "png", move |p| write_picked(&p, &bytes, "screenshot"));
    });
    // SAFETY: main thread; WebKit copies the block.
    unsafe { wk.takeSnapshotWithConfiguration_completionHandler(Some(&cfg), &block) };
}

/// Share (E10): the system share picker for the page's address and title, under the top right of the
/// page. Only those two things are given to it. Main thread.
pub fn share(ptr: *mut c_void, url: &str, title: &str) {
    #[cfg(feature = "selftest")]
    if let Some(seen) = TEST_SHARED.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        return seen.push((url.to_string(), title.to_string()));
    }
    let Some(view) = (unsafe { ptr.cast::<NSView>().as_ref() }) else { return };
    let Some(link) = NSURL::URLWithString(&NSString::from_str(url)) else { return };
    let items: Retained<NSArray<AnyObject>> = NSArray::from_retained_slice(&[Retained::into_super(Retained::into_super(NSString::from_str(title))), Retained::into_super(Retained::into_super(link))]);
    let Some(mtm) = MainThreadMarker::new() else { return };
    // SAFETY: the items are an NSString and an NSURL, which the picker takes.
    let picker = unsafe { objc2_app_kit::NSSharingServicePicker::initWithItems(mtm.alloc(), &items) };
    let b = view.bounds();
    // A thin rect on the top edge, near the right (the view is flipped or not: the picker opens away from that edge).
    let at = objc2_foundation::NSRect::new(objc2_foundation::NSPoint::new((b.size.width - 40.0).max(0.0), if view.isFlipped() { 0.0 } else { b.size.height - 1.0 }), objc2_foundation::NSSize::new(1.0, 1.0));
    picker.showRelativeToRect_ofView_preferredEdge(at, view, objc2_foundation::NSRectEdge::MaxY);
}

const SPELLING: &str = "Spelling and Grammar";
/// (title, action, key, shown with Cmd): the standard Mac items, sent to whatever has the keyboard
/// (the page or the address bar), which answers for itself and ticks the check mark.
const SPELL_ITEMS: [(&str, &str, &str); 3] = [("Show Spelling and Grammar", "showGuessPanel:", ":"), ("Check Document Now", "checkSpelling:", ";"), ("Check Spelling While Typing", "toggleContinuousSpellChecking:", "")];

/// Add Edit > Spelling and Grammar (E8) to the menu bar's Edit menu, below a separator. Once the
/// menu is set. Main thread. False if there is no Edit menu.
pub fn install_spelling() -> bool {
    use objc2_app_kit::{NSApplication, NSEventModifierFlags};
    let Some(mtm) = MainThreadMarker::new() else { return false };
    #[cfg(feature = "selftest")]
    if std::env::var("IRON_QOLD_CONTROL").is_ok_and(|v| v == "nospell") {
        return false;
    }
    let Some(bar) = NSApplication::sharedApplication(mtm).mainMenu() else { return false };
    let Some(edit) = bar.itemArray().iter().find_map(|i| i.submenu().filter(|m| m.title().to_string() == "Edit")) else { return false };
    if edit.itemArray().iter().any(|i| i.title().to_string() == SPELLING) {
        return true;
    }
    let sub = NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str(SPELLING));
    for (title, action, key) in SPELL_ITEMS {
        // SAFETY: the actions are NSResponder's own spelling methods; a nil target sends them down the responder chain.
        let item = unsafe { NSMenuItem::initWithTitle_action_keyEquivalent(mtm.alloc(), &NSString::from_str(title), Some(objc2::runtime::Sel::register(&std::ffi::CString::new(action).expect("no nul"))), &NSString::from_str(key)) };
        if !key.is_empty() {
            item.setKeyEquivalentModifierMask(NSEventModifierFlags::Command);
        }
        sub.addItem(&item);
    }
    let holder = NSMenuItem::new(mtm);
    holder.setTitle(&NSString::from_str(SPELLING));
    holder.setSubmenu(Some(&sub));
    edit.addItem(&NSMenuItem::separatorItem(mtm));
    edit.addItem(&holder);
    true
}

/// The Spelling and Grammar items as the menu bar holds them: (title, action name), or None when
/// the submenu is not there. Selftest.
#[cfg(feature = "selftest")]
pub fn spelling_items() -> Option<Vec<(String, String)>> {
    use objc2_app_kit::NSApplication;
    let mtm = MainThreadMarker::new()?;
    let bar = NSApplication::sharedApplication(mtm).mainMenu()?;
    let edit = bar.itemArray().iter().find_map(|i| i.submenu().filter(|m| m.title().to_string() == "Edit"))?;
    let sub = edit.itemArray().iter().find_map(|i| i.submenu().filter(|m| m.title().to_string() == SPELLING))?;
    Some(sub.itemArray().iter().map(|i| (i.title().to_string(), i.action().map(|a| a.name().to_string_lossy().into_owned()).unwrap_or_default())).collect())
}

#[cfg(test)]
mod tests {
    use super::file_name;

    #[test]
    fn names_from_titles_are_plain() {
        assert_eq!(file_name("Hello / World: a\tb", "png"), "Hello World a b.png");
        assert_eq!(file_name("", "png"), "Untitled.png");
        assert_eq!(file_name("../../etc", "webarchive"), "etc.webarchive");
        assert_eq!(file_name(" ..", "png"), "Untitled.png");
        assert_eq!(file_name(&"x".repeat(500), "png").len(), 104);
    }
}
