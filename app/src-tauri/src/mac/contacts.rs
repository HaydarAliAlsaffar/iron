// The Contacts "Me" card as a draft address (plan P3, Settings > Import My Card from Contacts).
// NOT VERIFIED on a real Mac: spike 23 S3 stopped at "not determined" because the macOS prompt is
// Ali's to answer. The selftest uses a fake (autofill.rs `backend::ME`).
// Called by name (objc2 msg_send), so no crate or feature is added; the Contacts framework is
// linked below so its classes and key names load. Off the main thread only: the access question
// waits for Ali's answer.
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2::msg_send;
use objc2_foundation::{NSArray, NSError, NSString};
use std::sync::mpsc;
use std::time::Duration;

#[link(name = "Contacts", kind = "framework")]
extern "C" {
    static CNContactGivenNameKey: &'static NSString;
    static CNContactFamilyNameKey: &'static NSString;
    static CNContactOrganizationNameKey: &'static NSString;
    static CNContactPostalAddressesKey: &'static NSString;
    static CNContactPhoneNumbersKey: &'static NSString;
    static CNContactEmailAddressesKey: &'static NSString;
}

pub const NO_ACCESS: &str = "Iron has no access to Contacts. Turn it on in System Settings > Privacy & Security > Contacts.";
pub const NO_CARD: &str = "Contacts has no My Card. Pick one in Contacts > Card > Make This My Card.";
const FAILED: &str = "Iron could not read your card from Contacts.";
/// How long Iron waits for Ali's answer to the Contacts question.
const ASK_WAIT: Duration = Duration::from_secs(120);

/// The Me card's fields as plain strings (the first postal address, phone and email only):
/// given, family, org, street (lines joined by \n), city, state, zip, country code, phone, email.
pub fn me() -> Result<[String; 10], &'static str> {
    if objc2::MainThreadMarker::new().is_some() {
        return Err(FAILED);
    }
    autoreleasepool(|_| read())
}

fn s(o: Option<Retained<NSString>>) -> String {
    o.map(|s| s.to_string()).unwrap_or_default()
}

fn read() -> Result<[String; 10], &'static str> {
    let cls = AnyClass::get(c"CNContactStore").ok_or(FAILED)?;
    // SAFETY: +authorizationStatusForEntityType: takes CNEntityType (0, contacts) and returns an NSInteger.
    let status: isize = unsafe { msg_send![cls, authorizationStatusForEntityType: 0isize] };
    // SAFETY: +new returns a retained, initialised store.
    let store: Retained<AnyObject> = unsafe { msg_send![cls, new] };
    match status {
        // 3 authorized, 4 limited (the Me card may still be readable).
        3 | 4 => {}
        // Not determined: the macOS question, answered by Ali.
        0 => {
            let (tx, rx) = mpsc::channel();
            // SAFETY: Contacts copies the block and calls it once on its own queue; the closure owns
            // only an mpsc Sender (as mac/auth.rs does).
            let done = block2::RcBlock::new(move |ok: Bool, _err: *mut NSError| {
                let _ = tx.send(ok.as_bool());
            });
            unsafe {
                let () = msg_send![&*store, requestAccessForEntityType: 0isize, completionHandler: &*done];
            }
            if rx.recv_timeout(ASK_WAIT) != Ok(true) {
                return Err(NO_ACCESS);
            }
        }
        _ => return Err(NO_ACCESS),
    }
    // SAFETY: the key names are NSString constants of the linked framework.
    let keys = unsafe { NSArray::from_slice(&[CNContactGivenNameKey, CNContactFamilyNameKey, CNContactOrganizationNameKey, CNContactPostalAddressesKey, CNContactPhoneNumbersKey, CNContactEmailAddressesKey]) };
    let mut err: *mut NSError = std::ptr::null_mut();
    // SAFETY: -unifiedMeContactWithKeysToFetch:error: takes an NSArray of keys and an out NSError,
    // and returns a CNContact or nil.
    let me: Option<Retained<AnyObject>> = unsafe { msg_send![&*store, unifiedMeContactWithKeysToFetch: &*keys, error: &mut err] };
    let me = me.ok_or(NO_CARD)?;
    // SAFETY: CNContact's properties, all fetched above: NSString, or NSArray of CNLabeledValue whose
    // value is CNPostalAddress, CNPhoneNumber or NSString.
    unsafe {
        let first = |prop: &str| -> Option<Retained<AnyObject>> {
            let arr: Option<Retained<NSArray<AnyObject>>> = match prop {
                "postal" => msg_send![&*me, postalAddresses],
                "phone" => msg_send![&*me, phoneNumbers],
                _ => msg_send![&*me, emailAddresses],
            };
            let lv = arr?.firstObject()?;
            msg_send![&*lv, value]
        };
        let mut out: [String; 10] = Default::default();
        out[0] = s(msg_send![&*me, givenName]);
        out[1] = s(msg_send![&*me, familyName]);
        out[2] = s(msg_send![&*me, organizationName]);
        if let Some(a) = first("postal") {
            out[3] = s(msg_send![&*a, street]);
            out[4] = s(msg_send![&*a, city]);
            out[5] = s(msg_send![&*a, state]);
            out[6] = s(msg_send![&*a, postalCode]);
            let iso = s(msg_send![&*a, ISOCountryCode]);
            out[7] = if iso.is_empty() { s(msg_send![&*a, country]) } else { iso.to_uppercase() };
        }
        if let Some(p) = first("phone") {
            out[8] = s(msg_send![&*p, stringValue]);
        }
        if let Some(e) = first("email") {
            let e: Retained<NSString> = Retained::cast_unchecked(e);
            out[9] = e.to_string();
        }
        Ok(out)
    }
}
