// What a web page may ask for. Without a handler, wry grants every request, so each
// tab sets this one. Camera, microphone and screen sharing return Default, which on
// macOS shows WebKit's own prompt naming the site, asked each time. Everything else
// is denied. Remembered choices per site come later (plan step 7, question 9).
use tauri::webview::{PermissionKind, PermissionResponse};

/// On macOS, wry never asks us about geolocation. WebKit then waits for a location
/// grant the app can never get (no location entitlement, no usage string), so a page's
/// request just hangs. This script, run at the start of every frame, answers at once
/// with PERMISSION_DENIED, so sites see a normal "denied". It is a courtesy, not the
/// lock: a page that reaches the original method only gets the endless wait.
pub const GEO_DENY_JS: &str = r#"(() => {
  const g = navigator.geolocation;
  if (!g) return;
  const err = { code: 1, message: "User denied Geolocation", PERMISSION_DENIED: 1, POSITION_UNAVAILABLE: 2, TIMEOUT: 3 };
  const deny = (ok, fail) => { if (typeof fail === "function") setTimeout(() => fail(err), 0); };
  Object.defineProperty(g, "getCurrentPosition", { value: deny });
  Object.defineProperty(g, "watchPosition", { value: (ok, fail) => { deny(ok, fail); return 0; } });
})();"#;

pub fn decide(kind: PermissionKind) -> PermissionResponse {
    match kind {
        PermissionKind::Camera | PermissionKind::Microphone | PermissionKind::DisplayCapture => PermissionResponse::Default,
        // Includes kinds added in later Tauri versions: unknown means no.
        _ => PermissionResponse::Deny,
    }
}

/// A hidden page (Phase 4) has nobody to ask: every request is denied, camera and microphone too.
pub fn decide_hidden(_kind: PermissionKind) -> PermissionResponse {
    PermissionResponse::Deny
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hidden_page_denies_everything() {
        for k in [PermissionKind::Camera, PermissionKind::Microphone, PermissionKind::DisplayCapture, PermissionKind::Geolocation, PermissionKind::Other] {
            assert_eq!(decide_hidden(k), PermissionResponse::Deny, "{k:?}");
        }
    }

    #[test]
    fn media_asks_everything_else_denied() {
        for k in [PermissionKind::Camera, PermissionKind::Microphone, PermissionKind::DisplayCapture] {
            assert_eq!(decide(k), PermissionResponse::Default, "{k:?}");
        }
        for k in [
            PermissionKind::Geolocation,
            PermissionKind::Notifications,
            PermissionKind::ClipboardRead,
            PermissionKind::Midi,
            PermissionKind::Sensors,
            PermissionKind::MediaKeySystemAccess,
            PermissionKind::LocalFonts,
            PermissionKind::WindowManagement,
            PermissionKind::Other,
        ] {
            assert_eq!(decide(k), PermissionResponse::Deny, "{k:?}");
        }
    }
}
