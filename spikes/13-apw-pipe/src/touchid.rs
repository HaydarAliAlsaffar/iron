//! Touch ID (check t) through LocalAuthentication with objc2 msg_send, no extra crate.
//! Policy 1 = LAPolicyDeviceOwnerAuthenticationWithBiometrics (Touch ID only, no Mac password).
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2::msg_send;
use objc2_foundation::{NSError, NSString};
use std::sync::mpsc;
use std::time::Duration;

#[link(name = "LocalAuthentication", kind = "framework")]
extern "C" {}

const BIOMETRICS: isize = 1;

fn ctx() -> Retained<AnyObject> {
    let cls = AnyClass::get(c"LAContext").expect("LocalAuthentication");
    unsafe { msg_send![cls, new] }
}

/// canEvaluatePolicy: (can, biometryType, error code). Shows nothing.
pub fn can() -> (bool, isize, Option<isize>) {
    let c = ctx();
    let mut err: *mut NSError = std::ptr::null_mut();
    let ok: Bool = unsafe { msg_send![&*c, canEvaluatePolicy: BIOMETRICS, error: &mut err] };
    let bt: isize = unsafe { msg_send![&*c, biometryType] };
    (ok.as_bool(), bt, unsafe { err.as_ref() }.map(|e| e.code()))
}

/// evaluatePolicy: shows the Touch ID sheet. (success, LAError code). -2 = cancel, -7 = not enrolled,
/// -6 = not available, -4 = system cancel.
pub fn ask(reason: &str) -> (bool, Option<isize>) {
    let c = ctx();
    let (tx, rx) = mpsc::channel();
    let block = RcBlock::new(move |ok: Bool, err: *mut NSError| {
        let _ = tx.send((ok.as_bool(), unsafe { err.as_ref() }.map(|e| e.code())));
    });
    let r = NSString::from_str(reason);
    unsafe {
        let _: () = msg_send![&*c, evaluatePolicy: BIOMETRICS, localizedReason: &*r, reply: &*block];
    }
    rx.recv_timeout(Duration::from_secs(90)).unwrap_or((false, Some(-9999)))
}

/// `apw13 touchid can|ask`: one line of output for the supervisor (run inside the ad-hoc .app).
pub fn main(mode: &str) -> i32 {
    let (c, bt, e) = can();
    println!("touchid can={c} biometryType={bt} error={e:?}");
    if mode == "ask" {
        let (ok, e) = ask("Iron spike 13 test. No password is used.");
        println!("touchid ask success={ok} error={e:?}");
    }
    0
}
