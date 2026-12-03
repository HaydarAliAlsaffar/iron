// The Keychain for the address store (autofill.rs). One generic password item per profile in the
// legacy login keychain (the data-protection keychain needs an entitlement an unsigned app cannot
// have: spike 23, -34018). Iron itself asks, so a macOS prompt names Iron.
// Spike 23 facts: the creating build reads and writes with no prompt; a rebuilt Iron (new code hash)
// gets no data until Ali answers a prompt; any other program can replace the item with no prompt but
// cannot read it. So `get` reports every failure as Err (never as "no item"), and the caller never
// writes after a failed read.
// Fix round 2 (03/12/26): every query is pinned to the login keychain (not the whole search list),
// and before Iron reads or updates an item it checks the item's access list: every entry that lets
// a program read the secret must name Iron's own path, and nothing else (`trusted`). Measured
// (spike 23 acl2): the entry holds the .app bundle path; another build reads the list with no prompt.
// What this cannot see: a program that rewrites the item keeps Iron's entry (spike 23), so a
// well-formed swap passes; autofill.rs only refuses a malformed one.
// Only the selftest-free builds use this file (autofill.rs `backend`).
use std::ffi::{c_void, CString};

/// Why the Keychain gave Iron nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kc {
    /// Deny, a cancelled prompt, a locked or missing login keychain, an odd answer.
    Failed,
    /// The item can be read by programs other than Iron (or by no named program).
    Untrusted,
}

#[repr(C)]
struct CfCallbacks {
    _opaque: [u8; 0],
}
#[repr(C)]
#[derive(Clone, Copy)]
struct CfRange {
    location: isize,
    length: isize,
}
#[link(name = "Security", kind = "framework")]
extern "C" {
    static kSecClass: *const c_void;
    static kSecClassGenericPassword: *const c_void;
    static kSecAttrService: *const c_void;
    static kSecAttrAccount: *const c_void;
    static kSecAttrLabel: *const c_void;
    static kSecValueData: *const c_void;
    static kSecReturnData: *const c_void;
    static kSecMatchLimit: *const c_void;
    static kSecMatchLimitOne: *const c_void;
    static kSecMatchSearchList: *const c_void;
    static kSecUseKeychain: *const c_void;
    static kSecReturnRef: *const c_void;
    static kSecACLAuthorizationAny: *const c_void;
    static kSecACLAuthorizationDecrypt: *const c_void;
    static kSecACLAuthorizationExportClear: *const c_void;
    static kSecACLAuthorizationExportWrapped: *const c_void;
    fn SecKeychainOpen(path: *const std::ffi::c_char, keychain: *mut *const c_void) -> i32;
    fn SecKeychainGetStatus(keychain: *const c_void, status: *mut u32) -> i32;
    fn SecKeychainItemCopyAccess(item: *const c_void, access: *mut *const c_void) -> i32;
    fn SecAccessCopyACLList(access: *const c_void, list: *mut *const c_void) -> i32;
    fn SecACLCopyAuthorizations(acl: *const c_void) -> *const c_void;
    fn SecACLCopyContents(acl: *const c_void, apps: *mut *const c_void, desc: *mut *const c_void, prompt: *mut u16) -> i32;
    fn SecTrustedApplicationCopyData(app: *const c_void, data: *mut *const c_void) -> i32;
    fn SecItemCopyMatching(query: *const c_void, result: *mut *const c_void) -> i32;
    fn SecItemAdd(attrs: *const c_void, result: *mut *const c_void) -> i32;
    fn SecItemUpdate(query: *const c_void, attrs: *const c_void) -> i32;
    fn SecItemDelete(query: *const c_void) -> i32;
}
#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFBooleanTrue: *const c_void;
    static kCFTypeDictionaryKeyCallBacks: CfCallbacks;
    static kCFTypeDictionaryValueCallBacks: CfCallbacks;
    static kCFTypeArrayCallBacks: CfCallbacks;
    fn CFArrayCreate(alloc: *const c_void, values: *const *const c_void, n: isize, cb: *const CfCallbacks) -> *const c_void;
    fn CFArrayGetCount(a: *const c_void) -> isize;
    fn CFArrayGetValueAtIndex(a: *const c_void, i: isize) -> *const c_void;
    fn CFArrayContainsValue(a: *const c_void, range: CfRange, v: *const c_void) -> u8;
    fn CFDictionaryCreate(alloc: *const c_void, keys: *const *const c_void, values: *const *const c_void, n: isize, kcb: *const CfCallbacks, vcb: *const CfCallbacks) -> *const c_void;
    fn CFStringCreateWithBytes(alloc: *const c_void, bytes: *const u8, len: isize, encoding: u32, external: u8) -> *const c_void;
    fn CFDataCreate(alloc: *const c_void, bytes: *const u8, len: isize) -> *const c_void;
    fn CFGetTypeID(cf: *const c_void) -> usize;
    fn CFDataGetTypeID() -> usize;
    fn CFDataGetLength(d: *const c_void) -> isize;
    fn CFDataGetBytePtr(d: *const c_void) -> *const u8;
    fn CFRelease(cf: *const c_void);
}
const UTF8: u32 = 0x0800_0100; // kCFStringEncodingUTF8
const NOT_FOUND: i32 = -25300; // errSecItemNotFound
/// The biggest item Iron reads back (50 addresses of 12 fields at 200 characters is far less).
const MAX_ITEM: usize = 1 << 20;

/// A CF object released once when dropped (null is allowed and skipped).
struct Cf(*const c_void);

impl Drop for Cf {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: we own one reference to this object (a Create or Copy call gave it).
            unsafe { CFRelease(self.0) }
        }
    }
}

fn cf_str(s: &str) -> Cf {
    // SAFETY: a valid UTF-8 buffer of the given length; CF copies it.
    Cf(unsafe { CFStringCreateWithBytes(std::ptr::null(), s.as_ptr(), s.len() as isize, UTF8, 0) })
}

fn dict(keys: &[*const c_void], vals: &[*const c_void]) -> Cf {
    // SAFETY: two arrays of the same length holding live CF objects; the type callbacks retain them.
    Cf(unsafe { CFDictionaryCreate(std::ptr::null(), keys.as_ptr(), vals.as_ptr(), keys.len() as isize, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks) })
}

/// The login keychain, opened by path (not the search list, where another keychain could hold an
/// item of the same name first). Err if it is not there.
fn login() -> Result<Cf, Kc> {
    let home = std::env::var("HOME").map_err(|_| Kc::Failed)?;
    if !home.starts_with('/') {
        return Err(Kc::Failed);
    }
    let path = CString::new(format!("{home}/Library/Keychains/login.keychain-db")).map_err(|_| Kc::Failed)?;
    let mut kc: *const c_void = std::ptr::null();
    let mut st = 0u32;
    // SAFETY: a NUL-terminated path and an out pointer; SecKeychainOpen gives a retained ref (Cf owns it).
    let kc = unsafe {
        let r = SecKeychainOpen(path.as_ptr(), &mut kc);
        let kc = Cf(kc);
        if r != 0 || kc.0.is_null() || SecKeychainGetStatus(kc.0, &mut st) != 0 {
            return Err(Kc::Failed);
        }
        kc
    };
    Ok(kc)
}

/// The search list holding only `kc`.
fn only(kc: &Cf) -> Cf {
    // SAFETY: one live CF object; the type callbacks retain it.
    Cf(unsafe { CFArrayCreate(std::ptr::null(), &kc.0, 1, &kCFTypeArrayCallBacks) })
}

/// Iron's own paths as the Keychain may name it: its binary, and the .app bundle around it (measured
/// for an ad-hoc app: the bundle). Both are Iron; any other path is not.
fn ours() -> Option<Vec<String>> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    let bundle = exe.parent().filter(|p| p.ends_with("Contents/MacOS")).and_then(|p| p.parent()?.parent()).filter(|b| b.extension().is_some_and(|e| e == "app"));
    Some(std::iter::once(exe.as_path()).chain(bundle).map(|p| p.to_string_lossy().into_owned()).collect())
}

/// Every access entry that can read the secret (Decrypt, export, any) names Iron and only Iron, and
/// at least one does. "Any application" (no list) and an empty list both fail.
fn trusted(item: *const c_void) -> Result<bool, Kc> {
    let me = ours().ok_or(Kc::Failed)?;
    // SAFETY: `item` is a live keychain item ref; every Copy result is owned by a Cf, every Get
    // result is borrowed from its array and used while the array lives.
    unsafe {
        let mut access: *const c_void = std::ptr::null();
        if SecKeychainItemCopyAccess(item, &mut access) != 0 {
            return Err(Kc::Failed);
        }
        let access = Cf(access);
        let mut list: *const c_void = std::ptr::null();
        if access.0.is_null() || SecAccessCopyACLList(access.0, &mut list) != 0 {
            return Err(Kc::Failed);
        }
        let list = Cf(list);
        if list.0.is_null() {
            return Err(Kc::Failed);
        }
        let reads = [kSecACLAuthorizationAny, kSecACLAuthorizationDecrypt, kSecACLAuthorizationExportClear, kSecACLAuthorizationExportWrapped];
        let mut seen = false;
        for i in 0..CFArrayGetCount(list.0) {
            let acl = CFArrayGetValueAtIndex(list.0, i);
            let auths = Cf(SecACLCopyAuthorizations(acl));
            if auths.0.is_null() {
                return Err(Kc::Failed);
            }
            let all = CfRange { location: 0, length: CFArrayGetCount(auths.0) };
            if !reads.iter().any(|r| CFArrayContainsValue(auths.0, all, *r) != 0) {
                continue;
            }
            seen = true;
            let (mut apps, mut desc, mut prompt) = (std::ptr::null(), std::ptr::null(), 0u16);
            if SecACLCopyContents(acl, &mut apps, &mut desc, &mut prompt) != 0 {
                return Err(Kc::Failed);
            }
            let (apps, _desc) = (Cf(apps), Cf(desc));
            // No list: any application may read.
            if apps.0.is_null() || CFArrayGetCount(apps.0) == 0 {
                return Ok(false);
            }
            for j in 0..CFArrayGetCount(apps.0) {
                let mut data: *const c_void = std::ptr::null();
                if SecTrustedApplicationCopyData(CFArrayGetValueAtIndex(apps.0, j), &mut data) != 0 {
                    return Ok(false);
                }
                let data = Cf(data);
                if data.0.is_null() || CFGetTypeID(data.0) != CFDataGetTypeID() {
                    return Ok(false);
                }
                let (ptr, len) = (CFDataGetBytePtr(data.0), usize::try_from(CFDataGetLength(data.0)).unwrap_or(0));
                let raw = if ptr.is_null() { &[][..] } else { std::slice::from_raw_parts(ptr, len) };
                let path = String::from_utf8_lossy(raw).trim_end_matches('\0').to_string();
                let canon = std::fs::canonicalize(&path).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
                let same = me.iter().any(|m| *m == path || *m == canon);
                if !same {
                    return Ok(false);
                }
            }
        }
        Ok(seen)
    }
}

/// The item's ref (no secret, no prompt), Ok(None) if there is none.
fn item(kc: &Cf, svc: &Cf, acc: &Cf) -> Result<Option<Cf>, Kc> {
    let list = only(kc);
    // SAFETY: the statics are Security's constants; every object made here is released by Cf.
    unsafe {
        let q = dict(&[kSecClass, kSecAttrService, kSecAttrAccount, kSecMatchSearchList, kSecReturnRef, kSecMatchLimit], &[kSecClassGenericPassword, svc.0, acc.0, list.0, kCFBooleanTrue, kSecMatchLimitOne]);
        if list.0.is_null() || q.0.is_null() {
            return Err(Kc::Failed);
        }
        let mut out: *const c_void = std::ptr::null();
        let status = SecItemCopyMatching(q.0, &mut out);
        let out = Cf(out);
        if status == NOT_FOUND {
            return Ok(None);
        }
        if status != 0 || out.0.is_null() {
            eprintln!("autofill: keychain lookup status {status}");
            return Err(Kc::Failed);
        }
        Ok(Some(out))
    }
}

fn names(service: &str, account: &str) -> Result<(Cf, Cf, Cf), Kc> {
    let (svc, acc) = (cf_str(service), cf_str(account));
    if svc.0.is_null() || acc.0.is_null() {
        return Err(Kc::Failed);
    }
    Ok((login()?, svc, acc))
}

/// The item's data, Ok(None) if there is no item, Err for anything else (Deny, a cancelled or
/// failed prompt, a locked keychain, an odd answer, an item other programs may read). May show the
/// Keychain prompt: never call it on the main thread.
pub fn get(service: &str, account: &str) -> Result<Option<Vec<u8>>, Kc> {
    let (kc, svc, acc) = names(service, account)?;
    let Some(it) = item(&kc, &svc, &acc)? else { return Ok(None) };
    if !trusted(it.0)? {
        return Err(Kc::Untrusted);
    }
    let list = only(&kc);
    // SAFETY: as in `item`.
    unsafe {
        let q = dict(&[kSecClass, kSecAttrService, kSecAttrAccount, kSecMatchSearchList, kSecReturnData, kSecMatchLimit], &[kSecClassGenericPassword, svc.0, acc.0, list.0, kCFBooleanTrue, kSecMatchLimitOne]);
        if list.0.is_null() || q.0.is_null() {
            return Err(Kc::Failed);
        }
        let mut out: *const c_void = std::ptr::null();
        let status = SecItemCopyMatching(q.0, &mut out);
        let out = Cf(out);
        if status != 0 || out.0.is_null() || CFGetTypeID(out.0) != CFDataGetTypeID() {
            eprintln!("autofill: keychain read status {status}");
            return Err(Kc::Failed);
        }
        let (ptr, len) = (CFDataGetBytePtr(out.0), usize::try_from(CFDataGetLength(out.0)).unwrap_or(0));
        if len > MAX_ITEM {
            return Err(Kc::Failed);
        }
        Ok(Some(if ptr.is_null() { vec![] } else { std::slice::from_raw_parts(ptr, len).to_vec() }))
    }
}

/// Write the item's data: update it (`exists`, after the same access check as `get`) or add it to
/// the login keychain. Err if the Keychain refused.
pub fn set(service: &str, account: &str, data: &[u8], exists: bool) -> Result<(), Kc> {
    let (kc, svc, acc) = names(service, account)?;
    // SAFETY: a valid buffer of the given length; CF copies it.
    let d = Cf(unsafe { CFDataCreate(std::ptr::null(), data.as_ptr(), data.len() as isize) });
    if d.0.is_null() {
        return Err(Kc::Failed);
    }
    if exists {
        let it = item(&kc, &svc, &acc)?.ok_or(Kc::Failed)?;
        if !trusted(it.0)? {
            return Err(Kc::Untrusted);
        }
    }
    let list = only(&kc);
    // SAFETY: as in `item`.
    let status = unsafe {
        if exists {
            let q = dict(&[kSecClass, kSecAttrService, kSecAttrAccount, kSecMatchSearchList], &[kSecClassGenericPassword, svc.0, acc.0, list.0]);
            let a = dict(&[kSecValueData], &[d.0]);
            if list.0.is_null() || q.0.is_null() || a.0.is_null() {
                return Err(Kc::Failed);
            }
            SecItemUpdate(q.0, a.0)
        } else {
            let a = dict(&[kSecClass, kSecAttrService, kSecAttrAccount, kSecAttrLabel, kSecValueData, kSecUseKeychain], &[kSecClassGenericPassword, svc.0, acc.0, svc.0, d.0, kc.0]);
            if a.0.is_null() {
                return Err(Kc::Failed);
            }
            SecItemAdd(a.0, std::ptr::null_mut())
        }
    };
    if status != 0 {
        eprintln!("autofill: keychain write status {status}");
        return Err(Kc::Failed);
    }
    Ok(())
}

/// Remove the item from the login keychain (a deleted profile, Settings > Reset Saved Addresses). No
/// access check: this is how a refused item stops being a dead end. Ok if it is gone or was never there.
pub fn remove(service: &str, account: &str) -> Result<(), Kc> {
    let (kc, svc, acc) = names(service, account)?;
    let list = only(&kc);
    // SAFETY: as in `item`.
    let status = unsafe {
        let q = dict(&[kSecClass, kSecAttrService, kSecAttrAccount, kSecMatchSearchList], &[kSecClassGenericPassword, svc.0, acc.0, list.0]);
        if list.0.is_null() || q.0.is_null() {
            return Err(Kc::Failed);
        }
        SecItemDelete(q.0)
    };
    if status == 0 || status == NOT_FOUND {
        Ok(())
    } else {
        eprintln!("autofill: keychain delete status {status}");
        Err(Kc::Failed)
    }
}

// Real Keychain checks, run by hand only (`cargo test -- --ignored keychain`): Iron-named items with a
// random suffix in the login keychain, prompts off for this process, every item deleted after.
#[cfg(test)]
mod tests {
    use super::*;

    #[link(name = "Security", kind = "framework")]
    extern "C" {
        fn SecKeychainSetUserInteractionAllowed(on: u8) -> i32;
    }

    fn svc() -> String {
        let n: u64 = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64;
        format!("Iron Autofill keychain-test-{n:x}")
    }

    fn security(args: &[&str]) -> bool {
        std::process::Command::new("/usr/bin/security").args(args).status().is_ok_and(|s| s.success())
    }

    #[test]
    #[ignore]
    fn keychain_real_pin_and_access_check() {
        // SAFETY: a plain setter; no prompt can show while it is off.
        unsafe { SecKeychainSetUserInteractionAllowed(0) };
        let (a, b, c) = (svc(), format!("{}-any", svc()), format!("{}-tool", svc()));
        // Iron's own item (this test binary made it): add, read, update, read, delete.
        assert_eq!(get(&a, "addresses"), Ok(None));
        assert_eq!(set(&a, "addresses", b"one", false), Ok(()));
        assert_eq!(get(&a, "addresses"), Ok(Some(b"one".to_vec())));
        assert_eq!(set(&a, "addresses", b"two", true), Ok(()));
        assert_eq!(get(&a, "addresses"), Ok(Some(b"two".to_vec())));
        assert_eq!(remove(&a, "addresses"), Ok(()));
        assert_eq!(get(&a, "addresses"), Ok(None));
        // Any application may read (-A): refused before any read, and no update.
        assert!(security(&["add-generic-password", "-s", &b, "-a", "addresses", "-w", "spoiled", "-A"]));
        let r = (get(&b, "addresses"), set(&b, "addresses", b"x", true));
        // Only /usr/bin/security may read (-T): not Iron, refused.
        assert!(security(&["add-generic-password", "-s", &c, "-a", "addresses", "-w", "other", "-T", "/usr/bin/security"]));
        let r2 = get(&c, "addresses");
        let gone = (security(&["delete-generic-password", "-s", &b]), security(&["delete-generic-password", "-s", &c]));
        unsafe { SecKeychainSetUserInteractionAllowed(1) };
        assert_eq!(r, (Err(Kc::Untrusted), Err(Kc::Untrusted)));
        assert_eq!(r2, Err(Kc::Untrusted));
        assert_eq!(gone, (true, true), "test items deleted");
    }
}
