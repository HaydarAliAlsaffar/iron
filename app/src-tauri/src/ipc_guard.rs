// One check that every command runs first. Tauri's capability (capabilities/chrome.json)
// already limits commands to the chrome webview on the app origin. This is a second,
// independent lock in our own code, so one config mistake cannot open IPC to web pages.
use std::sync::atomic::{AtomicUsize, Ordering};
use tauri::{AppHandle, Manager, Runtime, Url, Webview};

/// Label of the webview that runs our own UI.
pub const CHROME: &str = "chrome";
/// The popover webview (overlay.rs): also our own UI, loaded from the same bundle, but it may call
/// only the few commands the popovers need (capabilities/overlay.json) and uses `guard_ui`.
pub const OVERLAY: &str = "overlay";

/// Counters for the selftest: how many calls passed and how many were refused.
pub static PASSED: AtomicUsize = AtomicUsize::new(0);
pub static DENIED: AtomicUsize = AtomicUsize::new(0);

/// Origins our own UI is served from. In a release build that is only the tauri
/// protocol. In `tauri dev` it is also the Vite dev server from tauri.conf.json.
pub fn app_origins<R: Runtime>(app: &AppHandle<R>) -> Vec<Url> {
    let proto = if cfg!(windows) { "http://tauri.localhost" } else { "tauri://localhost" };
    #[allow(unused_mut)]
    let mut v = vec![Url::parse(proto).expect("static url")];
    #[cfg(dev)]
    if let Some(u) = app.config().build.dev_url.clone() {
        v.push(u);
    }
    let _ = app;
    v
}

/// Same scheme, host and port. `Url::origin()` is not used because custom schemes
/// like tauri:// give an opaque origin that never equals anything.
pub fn is_app_origin(url: &Url, origins: &[Url]) -> bool {
    origins.iter().any(|o| {
        o.scheme() == url.scheme()
            && o.host_str().is_some()
            && o.host_str() == url.host_str()
            && o.port_or_known_default() == url.port_or_known_default()
    })
}

/// The pure rule: the caller must be one of the `allowed` webviews and must be on the app origin.
pub fn check_in(allowed: &[&str], label: &str, url: &Url, origins: &[Url]) -> Result<(), String> {
    if allowed.contains(&label) && is_app_origin(url, origins) {
        Ok(())
    } else {
        Err("not allowed".into())
    }
}

/// The chrome only (the tests; commands use `guard`).
#[cfg(test)]
pub fn check(label: &str, url: &Url, origins: &[Url]) -> Result<(), String> {
    check_in(&[CHROME], label, url, origins)
}

/// Call this first in every command. Fails closed if the URL cannot be read.
pub fn guard<R: Runtime>(w: &Webview<R>) -> Result<(), String> {
    guard_in(w, &[CHROME])
}

/// For the few commands the popovers also use (the chrome or the popover webview).
pub fn guard_ui<R: Runtime>(w: &Webview<R>) -> Result<(), String> {
    guard_in(w, &[CHROME, OVERLAY])
}

/// For the popover webview's own commands (overlay.rs).
pub fn guard_overlay<R: Runtime>(w: &Webview<R>) -> Result<(), String> {
    guard_in(w, &[OVERLAY])
}

/// Send an event to both our own UI webviews (the chrome and the popover).
pub fn emit_ui<R: Runtime, S: serde::Serialize + Clone>(app: &AppHandle<R>, event: &str, payload: S) {
    use tauri::Emitter;
    let _ = app.emit_to(CHROME, event, payload.clone());
    let _ = app.emit_to(OVERLAY, event, payload);
}

fn guard_in<R: Runtime>(w: &Webview<R>, allowed: &[&str]) -> Result<(), String> {
    let r = match w.url() {
        Ok(url) => check_in(allowed, w.label(), &url, &app_origins(w.app_handle())),
        Err(_) => Err("not allowed".into()),
    };
    match &r {
        Ok(()) => PASSED.fetch_add(1, Ordering::SeqCst),
        Err(_) => {
            // Logged privately on stderr. The caller only sees "not allowed".
            eprintln!("ipc_guard: refused call from webview {:?}", w.label());
            DENIED.fetch_add(1, Ordering::SeqCst)
        }
    };
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origins() -> Vec<Url> {
        vec![Url::parse("tauri://localhost").unwrap(), Url::parse("http://127.0.0.1:1420").unwrap()]
    }
    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn chrome_on_app_origin_passes() {
        assert!(check(CHROME, &u("tauri://localhost/index.html"), &origins()).is_ok());
        assert!(check(CHROME, &u("tauri://localhost"), &origins()).is_ok());
        assert!(check(CHROME, &u("http://127.0.0.1:1420/"), &origins()).is_ok());
    }

    #[test]
    fn other_labels_fail() {
        for label in ["tab-1", "Chrome", "chrome ", "", "main", "chrome-1"] {
            assert!(check(label, &u("tauri://localhost/index.html"), &origins()).is_err(), "{label}");
        }
    }

    #[test]
    fn chrome_on_remote_origin_fails() {
        for url in [
            "https://example.com/",
            "http://localhost/",
            "http://127.0.0.1:1421/",
            "http://127.0.0.1/",
            "https://127.0.0.1:1420/",
            "tauri://localhost.evil.com/",
            "tauri://evil/",
            "http://tauri.localhost.evil.com/",
            "file:///index.html",
            "about:blank",
            "data:text/html,hi",
        ] {
            assert!(check(CHROME, &u(url), &origins()).is_err(), "{url}");
        }
    }

    #[test]
    fn overlay_passes_only_the_shared_and_its_own_guards() {
        let url = u("tauri://localhost/index.html");
        assert!(check(OVERLAY, &url, &origins()).is_err()); // chrome-only commands refuse it
        assert!(check_in(&[CHROME, OVERLAY], OVERLAY, &url, &origins()).is_ok());
        assert!(check_in(&[CHROME, OVERLAY], CHROME, &url, &origins()).is_ok());
        assert!(check_in(&[OVERLAY], CHROME, &url, &origins()).is_err()); // the popover's own commands refuse the chrome
        assert!(check_in(&[CHROME, OVERLAY], "tab-1", &url, &origins()).is_err());
        assert!(check_in(&[CHROME, OVERLAY], OVERLAY, &u("https://example.com/"), &origins()).is_err());
    }

    #[test]
    fn no_origins_means_nothing_passes() {
        assert!(check(CHROME, &u("tauri://localhost/"), &[]).is_err());
    }
}
