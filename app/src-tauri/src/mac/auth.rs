//! Touch ID gate (Phase 5 step 3). One call shows the Touch ID sheet and says yes or no.
//! Touch ID only (LAPolicyDeviceOwnerAuthenticationWithBiometrics): no Mac password and no
//! "Enter Password" button. A fresh LAContext per call, so no reuse window.
use block2::RcBlock;
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2::{msg_send, MainThreadMarker};
use objc2_foundation::{NSError, NSString};
use std::sync::mpsc;
use std::time::Duration;

// Linked here, next to the only code that uses it, like Security in mac/crx.rs.
#[link(name = "LocalAuthentication", kind = "framework")]
extern "C" {}

/// LAPolicyDeviceOwnerAuthenticationWithBiometrics.
const BIOMETRICS: isize = 1;
/// How long the sheet may stay open before Iron gives up and closes it.
const WAIT: Duration = Duration::from_secs(90);

/// What the UI says when Touch ID cannot be used.
pub const UNAVAILABLE: &str = "Iron fills passwords only after Touch ID.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthError {
    /// Ali cancelled, or the finger did not match.
    Denied,
    /// No Touch ID right now: none on this Mac, not set up, locked out, or the lid is closed.
    Unavailable,
    /// Anything else (timeout, called on the main thread, not a valid host). Treated as a no.
    Failed,
}

// Selftest seam: the answer the gate gives without asking LAContext, and the last reason it was given.
// Two gates: the `selftest` feature (left out of normal builds) and RUNNER_ON, set only when the
// --selftest runner starts. A selftest build used any other way asks the real LAContext.
// TEST_ANSWER starts at "unavailable", so no runner line shows a real sheet unless it sets None.
#[cfg(feature = "selftest")]
pub static TEST_ANSWER: std::sync::Mutex<Option<Result<(), AuthError>>> = std::sync::Mutex::new(Some(Err(AuthError::Unavailable)));
#[cfg(feature = "selftest")]
pub static TEST_REASON: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
#[cfg(feature = "selftest")]
pub static RUNNER_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The seam's answer, or None for "ask the real LAContext".
#[cfg(feature = "selftest")]
pub fn test_answer() -> Option<Result<(), AuthError>> {
    if !RUNNER_ON.load(std::sync::atomic::Ordering::SeqCst) {
        return None;
    }
    *TEST_ANSWER.lock().unwrap()
}

/// The text in the sheet (macOS puts it after "Iron is trying to"), or None if `host` is not a
/// canonical ASCII host name. The caller passes the parsed host of the loaded URL (punycode,
/// lowercase); anything else is refused, never cleaned, so what Ali sees is exactly what is used.
pub fn reason(host: &str) -> Option<String> {
    valid_host(host).then(|| format!("fill your password on {host}"))
}

/// a-z, 0-9, "-" and "."; labels of 1 to 63, no label starts or ends with "-"; 253 at most.
fn valid_host(host: &str) -> bool {
    host.len() <= 253
        && host.split('.').all(|l| {
            (1..=63).contains(&l.len()) && !l.starts_with('-') && !l.ends_with('-') && l.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

/// Ask for Touch ID before filling a password on `host` (its ASCII form). Blocks until Ali answers,
/// up to 90 s. Call it off the main thread; on the main thread it refuses with Failed.
pub fn touch_id(host: &str) -> Result<(), AuthError> {
    sheet(reason(host))
}

/// The same, before filling an address (Edit > AutoFill Address, after the preview): the sheet says so.
pub fn touch_id_address(host: &str) -> Result<(), AuthError> {
    sheet(reason(host).map(|_| format!("fill an address on {host}")))
}

/// The same, before filling a verification code (Phase 6 step 4): the sheet says so.
pub fn touch_id_code(host: &str) -> Result<(), AuthError> {
    sheet(reason(host).map(|_| format!("fill a verification code on {host}")))
}

/// The same, before turning on Let Claude Act Without Asking (Agent menu): another app with
/// Accessibility access can press a menu item, so the click alone does not prove it was Ali's.
pub fn touch_id_full() -> Result<(), AuthError> {
    sheet(Some("let Claude act without asking".into()))
}

fn sheet(reason: Option<String>) -> Result<(), AuthError> {
    if MainThreadMarker::new().is_some() {
        return Err(AuthError::Failed);
    }
    let reason = reason.ok_or(AuthError::Failed)?;
    #[cfg(feature = "selftest")]
    if let Some(a) = test_answer() {
        *TEST_REASON.lock().unwrap() = reason.clone();
        return a;
    }
    autoreleasepool(|_| ask(&reason))
}

fn ask(reason: &str) -> Result<(), AuthError> {
    let Some(cls) = AnyClass::get(c"LAContext") else { return Err(AuthError::Unavailable) };
    // SAFETY: +new on LAContext returns a retained, initialised object. The setters and
    // canEvaluatePolicy:error: take the types Apple documents (NSString, NSTimeInterval, NSInteger
    // and an out NSError that we only read).
    let ctx: Retained<AnyObject> = unsafe { msg_send![cls, new] };
    let empty = NSString::from_str("");
    let mut err: *mut NSError = std::ptr::null_mut();
    let can: Bool = unsafe {
        let () = msg_send![&*ctx, setLocalizedFallbackTitle: &*empty];
        let () = msg_send![&*ctx, setTouchIDAuthenticationAllowableReuseDuration: 0.0f64];
        msg_send![&*ctx, canEvaluatePolicy: BIOMETRICS, error: &mut err]
    };
    if !can.as_bool() {
        return Err(AuthError::Unavailable);
    }
    let (tx, rx) = mpsc::channel();
    // SAFETY: RcBlock is not Send, but LocalAuthentication copies the block and calls it once on
    // its own queue. That is sound here: the closure owns only an mpsc Sender (Send, and used from
    // one thread at a time), touches no main-thread or thread-local state, and the block's
    // reference count is atomic in the blocks runtime. `err` is only read during the call.
    let reply = RcBlock::new(move |ok: Bool, err: *mut NSError| {
        let code = unsafe { err.as_ref() }.map(|e| e.code());
        let _ = tx.send(if ok.as_bool() && code.is_none() { Ok(()) } else { Err(map(code)) });
    });
    let r = NSString::from_str(reason);
    // SAFETY: evaluatePolicy:localizedReason:reply: copies the block and calls it once.
    unsafe {
        let () = msg_send![&*ctx, evaluatePolicy: BIOMETRICS, localizedReason: &*r, reply: &*reply];
    }
    rx.recv_timeout(WAIT).unwrap_or_else(|_| {
        // Close the sheet. A late "yes" after this is ignored.
        let () = unsafe { msg_send![&*ctx, invalidate] };
        Err(AuthError::Failed)
    })
}

/// LAError code to our three answers. Unknown codes are Failed (a no).
fn map(code: Option<isize>) -> AuthError {
    match code {
        // Codes from the SDK's LAPublicDefines.h. -1 authenticationFailed, -2 userCancel, -3 userFallback.
        Some(-3..=-1) => AuthError::Denied,
        // -5 passcodeNotSet, -6 biometryNotAvailable, -7 biometryNotEnrolled, -8 biometryLockout,
        // -11 companionNotAvailable (was watchNotAvailable), -12 biometryNotPaired, -13 biometryDisconnected.
        Some(-8..=-5 | -13..=-11) => AuthError::Unavailable,
        // -4 systemCancel, -9 appCancel, -10 invalidContext, -14 invalidDimensions, -1004 notInteractive, others.
        _ => AuthError::Failed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_hosts_pass_whole() {
        assert_eq!(reason("example.com").as_deref(), Some("fill your password on example.com"));
        assert_eq!(reason("xn--bcher-kva.example").as_deref(), Some("fill your password on xn--bcher-kva.example"));
        assert_eq!(reason("a-b.c0.example").as_deref(), Some("fill your password on a-b.c0.example"));
        assert_eq!(reason("localhost").as_deref(), Some("fill your password on localhost"));
        assert_eq!(reason("127.0.0.1").as_deref(), Some("fill your password on 127.0.0.1"));
        // Longest allowed: 253 characters, 63-character labels, shown whole.
        let h = format!("{0}.{0}.{0}.{1}", "a".repeat(63), "b".repeat(61));
        assert_eq!(h.len(), 253);
        assert_eq!(reason(&h), Some(format!("fill your password on {h}")));
    }

    #[test]
    fn controls_bidi_and_non_ascii_refused() {
        for h in ["exa\u{0}mple.com", "example.com\n", "exam\u{7}ple.com", "example.com\u{7F}", "exa\u{85}mple.com", "\u{202E}example.com", "example.com\u{2066}", "ex\u{200F}ample.com", "\u{061C}example.com", "p\u{430}ypal.com", "example.com\u{200B}", "b\u{fc}cher.example"] {
            assert_eq!(reason(h), None, "{h:?}");
        }
    }

    #[test]
    fn bad_shapes_refused() {
        let long_label = format!("{}.example", "a".repeat(64));
        let too_long = format!("{0}.{0}.{0}.{1}", "a".repeat(63), "b".repeat(62));
        assert_eq!(too_long.len(), 254);
        for h in ["", " ", ".example.com", "example.com.", "example..com", "-a.example", "a-.example", "Example.com", "exa mple.com", "example.com:443", "a_b.example", "[::1]", "user@example.com", "example.com/", &long_label, &too_long] {
            assert_eq!(reason(h), None, "{h:?}");
        }
    }

    #[test]
    fn every_error_code() {
        for c in [-1, -2, -3] {
            assert_eq!(map(Some(c)), AuthError::Denied, "{c}");
        }
        for c in [-5, -6, -7, -8, -11, -12, -13] {
            assert_eq!(map(Some(c)), AuthError::Unavailable, "{c}");
        }
        for c in [-4, -9, -10, -14, -1004, 0, 1, -15, -1000] {
            assert_eq!(map(Some(c)), AuthError::Failed, "{c}");
        }
        assert_eq!(map(None), AuthError::Failed);
    }

    #[test]
    fn bad_host_never_asks() {
        // Refused before LAContext, so no sheet (cargo test threads are not the main thread).
        assert_eq!(touch_id(""), Err(AuthError::Failed));
        assert_eq!(touch_id("\u{202E}moc.elpmaxe"), Err(AuthError::Failed));
        assert_eq!(touch_id_code(""), Err(AuthError::Failed));
        assert_eq!(touch_id_code("\u{202E}moc.elpmaxe"), Err(AuthError::Failed));
    }
}
