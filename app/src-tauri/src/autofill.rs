// Address autofill store (plan 2026-12-03-autofill, P1). Addresses only, never cards.
// The list lives in one Keychain item per profile (mac/keychain.rs): service "Iron Autofill <profile
// id>", data = JSON {v:1, addresses:[...]}. It is read the first time Settings or the AutoFill
// preview needs it, then kept in memory for the session. No agent tool reaches this module.
// Rules:
// - A blob that is not exactly version 1 with clean fields under the caps is refused whole, and then
//   nothing is ever written back this session (so Iron never writes over data it could not read).
// - Iron writes only after a read this session that worked or found no item. Spike 23: any program
//   running as Ali can replace the item with no prompt, and a rebuilt Iron must ask before it reads.
// - Saving strips invisible, bidi and control characters, makes runs of white space one space and
//   refuses a field over 200 characters. At most 50 addresses.
// Selftest and `cargo test` builds use an in-memory fake (`backend`): they never touch the Keychain.
pub mod classify;

use serde::{Deserialize, Serialize};
use std::sync::{Mutex, MutexGuard};

pub const MAX_ADDRESSES: usize = 50;
pub const MAX_FIELD: usize = 200;
const ACCOUNT: &str = "addresses";

/// One saved address. Every field is shown and editable in Settings.
#[derive(Serialize, Deserialize, Clone, Default, PartialEq, Eq, Debug)]
#[serde(deny_unknown_fields, default)]
pub struct Address {
    pub given: String,
    pub family: String,
    pub org: String,
    pub street1: String,
    pub street2: String,
    pub street3: String,
    pub city: String,
    pub state: String,
    pub zip: String,
    pub country: String,
    pub phone: String,
    pub email: String,
}

impl Address {
    /// (name, value) for every field, in form order.
    pub fn fields(&self) -> [(&'static str, &str); 12] {
        [
            ("given", &self.given),
            ("family", &self.family),
            ("org", &self.org),
            ("street1", &self.street1),
            ("street2", &self.street2),
            ("street3", &self.street3),
            ("city", &self.city),
            ("state", &self.state),
            ("zip", &self.zip),
            ("country", &self.country),
            ("phone", &self.phone),
            ("email", &self.email),
        ]
    }

    fn fields_mut(&mut self) -> [&mut String; 12] {
        [&mut self.given, &mut self.family, &mut self.org, &mut self.street1, &mut self.street2, &mut self.street3, &mut self.city, &mut self.state, &mut self.zip, &mut self.country, &mut self.phone, &mut self.email]
    }

    /// The short name Settings and the preview's picker show: "Given Family, Street 1".
    pub fn label(&self) -> String {
        let name = [self.given.as_str(), self.family.as_str()].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" ");
        let s = [name.as_str(), self.street1.as_str()].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(", ");
        if s.is_empty() {
            "(empty address)".into()
        } else {
            crate::confirm::clean(&s, 60)
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Blob {
    v: u32,
    addresses: Vec<Address>,
}

pub const BAD_FIELD: &str = "A field is longer than 200 characters.";
pub const TOO_MANY: &str = "Iron keeps at most 50 addresses.";
pub const EMPTY: &str = "Fill in at least one field.";
pub const NOT_READ: &str = "Iron could not read your saved addresses from the Keychain, so it saves nothing (it never writes over them). Quit and reopen Iron to try again.";
pub const BAD_STORE: &str = "The saved addresses in the Keychain are not in a form Iron knows, so it shows and saves nothing. The Reset Saved Addresses button deletes them so you can start again.";
pub const UNTRUSTED: &str = "Apps other than Iron can read the saved addresses in the Keychain, so Iron does not use them. The Reset Saved Addresses button deletes them so you can start again.";
pub const NOT_WRITTEN: &str = "The Keychain did not take the change. Nothing was saved.";
pub const NOT_RESET: &str = "Iron could not delete the saved addresses from the Keychain.";
pub const CHANGED: &str = "The address list changed. Look again and retry.";
pub const NO_PROFILE: &str = "Iron has not picked a profile yet.";

/// One field as Iron saves it: invisible and control characters gone, white space runs made one
/// space, trimmed. Err if it is longer than MAX_FIELD after that.
fn clean_field(s: &str) -> Result<String, &'static str> {
    let c = crate::confirm::clean(s, MAX_FIELD + 1);
    if c.chars().count() > MAX_FIELD {
        return Err(BAD_FIELD);
    }
    Ok(c)
}

/// The address as Iron saves it (`clean_field` on every field). Err if a field is too long or all are empty.
pub fn clean(mut a: Address) -> Result<Address, &'static str> {
    for f in a.fields_mut() {
        *f = clean_field(f)?;
    }
    if a.fields().iter().all(|(_, v)| v.is_empty()) {
        return Err(EMPTY);
    }
    Ok(a)
}

/// The Keychain blob, or why it is refused (whole: one bad field refuses everything).
pub fn parse(bytes: &[u8]) -> Result<Vec<Address>, &'static str> {
    let b: Blob = serde_json::from_slice(bytes).map_err(|_| BAD_STORE)?;
    if b.v != 1 || b.addresses.len() > MAX_ADDRESSES {
        return Err(BAD_STORE);
    }
    for a in &b.addresses {
        // Stored text must already be what `clean` makes: anything else did not come from Iron.
        if clean(a.clone()).as_ref() != Ok(a) {
            return Err(BAD_STORE);
        }
    }
    Ok(b.addresses)
}

pub fn encode(list: &[Address]) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({"v": 1, "addresses": list})).unwrap_or_default()
}

// ---- the session copy ----

enum State {
    Unread,
    /// Read this session. `exists`: the Keychain has an item (update it, do not add one).
    Ready { list: Vec<Address>, exists: bool },
    /// The read failed or the blob was refused: nothing is shown or written this session.
    Refused(&'static str),
}

static STATE: Mutex<State> = Mutex::new(State::Unread);

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn service() -> Result<String, &'static str> {
    #[cfg(any(test, feature = "selftest"))]
    if let Some(p) = backend::PROFILE.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        return Ok(format!("Iron Autofill {p}"));
    }
    let id = crate::profiles::running().map(|r| r.id.clone()).ok_or(NO_PROFILE)?;
    Ok(format!("Iron Autofill {id}"))
}

/// Read the item once (the lock is held, so two first reads cannot race into two prompts).
fn ready(g: &mut State) -> Result<(), &'static str> {
    if let State::Unread = g {
        *g = match backend::get(&service()?, ACCOUNT) {
            Ok(None) => State::Ready { list: vec![], exists: false },
            Ok(Some(bytes)) => match parse(&bytes) {
                Ok(list) => State::Ready { list, exists: true },
                Err(e) => State::Refused(e),
            },
            Err(e) => State::Refused(e),
        };
    }
    match g {
        State::Refused(e) => Err(e),
        _ => Ok(()),
    }
}

/// The saved addresses (the first call reads the Keychain, which may show its prompt). Off the main thread.
pub fn list() -> Result<Vec<Address>, &'static str> {
    let mut g = state();
    ready(&mut g)?;
    match &*g {
        State::Ready { list, .. } => Ok(list.clone()),
        _ => Err(NOT_READ),
    }
}

/// Apply `change` to the list and write it. The list in memory changes only if the write worked.
fn change(f: impl FnOnce(&mut Vec<Address>) -> Result<(), &'static str>) -> Result<Vec<Address>, &'static str> {
    let mut g = state();
    ready(&mut g)?;
    let State::Ready { list, exists } = &mut *g else { return Err(NOT_READ) };
    let mut next = list.clone();
    f(&mut next)?;
    backend::set(&service()?, ACCOUNT, &encode(&next), *exists)?;
    *list = next;
    *exists = true;
    Ok(list.clone())
}

/// Add (`index` None) or replace address `index`, which must still be `was` (what Settings showed).
pub fn save(index: Option<usize>, was: Option<Address>, a: Address) -> Result<Vec<Address>, &'static str> {
    let a = clean(a)?;
    change(|l| match index {
        None if l.len() >= MAX_ADDRESSES => Err(TOO_MANY),
        None => {
            l.push(a);
            Ok(())
        }
        Some(i) if i < l.len() && was.as_ref() == Some(&l[i]) => {
            l[i] = a;
            Ok(())
        }
        Some(_) => Err(CHANGED),
    })
}

/// Delete address `index`, which must still be `was`.
pub fn delete(index: usize, was: &Address) -> Result<Vec<Address>, &'static str> {
    change(|l| {
        if l.get(index) != Some(was) {
            return Err(CHANGED);
        }
        l.remove(index);
        Ok(())
    })
}

/// P3: a draft from the Contacts "Me" card (not saved; Settings shows it for Ali to edit and save).
/// The card's street lines go into street 1 to 3; text is cleaned as a save would.
pub fn import_me() -> Result<Address, &'static str> {
    let [given, family, org, street, city, state, zip, country, phone, email] = backend::me()?;
    let mut lines = street.lines().map(str::trim).filter(|l| !l.is_empty());
    let (street1, street2, street3) = (lines.next().unwrap_or("").to_string(), lines.next().unwrap_or("").to_string(), lines.collect::<Vec<_>>().join(", "));
    clean(Address { given, family, org, street1, street2, street3, city, state, zip, country, phone, email }).map_err(|e| if e == EMPTY { "Your card in Contacts has none of these fields." } else { e })
}

/// A deleted profile's item goes too (profiles.rs `delete`). Ok if there was none.
pub fn remove_profile(id: &str) -> Result<(), ()> {
    backend::remove(&format!("Iron Autofill {id}"), ACCOUNT).map_err(|_| ())
}

/// Ali's yes to Reset Saved Addresses: a native alert with Cancel as the default. Selftest builds never
/// show it; `RESET_YES` answers (no by default, so a stray call deletes nothing).
#[cfg(feature = "selftest")]
pub static RESET_YES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn confirm_reset(app: &tauri::AppHandle) -> bool {
    #[cfg(feature = "selftest")]
    {
        let _ = app;
        RESET_YES.load(std::sync::atomic::Ordering::SeqCst)
    }
    #[cfg(all(target_os = "macos", not(feature = "selftest")))]
    {
        let text = "Iron deletes its Keychain item for this profile, with every saved address in it. Another copy of Iron that uses this profile loses them too. This cannot be undone.";
        crate::mac::cookies::confirm_cancel_first(app, "Reset Saved Addresses?", text, "Delete All").unwrap_or(false)
    }
    #[cfg(all(not(target_os = "macos"), not(feature = "selftest")))]
    {
        let _ = app;
        false
    }
}

/// Settings > Reset Saved Addresses (after Ali confirmed): delete this profile's item, whatever is
/// in it and whoever may read it, and start an empty list. The way out of a refused or untrusted item.
pub fn reset() -> Result<Vec<Address>, &'static str> {
    let mut g = state();
    backend::remove(&service()?, ACCOUNT)?;
    *g = State::Ready { list: vec![], exists: false };
    Ok(vec![])
}

/// Forget the session copy (the selftest, between lines).
#[cfg(any(test, feature = "selftest"))]
pub fn forget() {
    *state() = State::Unread;
}

// ---- the backend: the Keychain, or a fake in test builds ----

#[cfg(all(target_os = "macos", not(any(test, feature = "selftest"))))]
mod backend {
    use crate::mac::keychain::{self, Kc};
    fn why(e: Kc, failed: &'static str) -> &'static str {
        if e == Kc::Untrusted {
            super::UNTRUSTED
        } else {
            failed
        }
    }
    pub fn get(service: &str, account: &str) -> Result<Option<Vec<u8>>, &'static str> {
        keychain::get(service, account).map_err(|e| why(e, super::NOT_READ))
    }
    pub fn set(service: &str, account: &str, data: &[u8], exists: bool) -> Result<(), &'static str> {
        keychain::set(service, account, data, exists).map_err(|e| why(e, super::NOT_WRITTEN))
    }
    pub fn remove(service: &str, account: &str) -> Result<(), &'static str> {
        keychain::remove(service, account).map_err(|_| super::NOT_RESET)
    }
    pub fn me() -> Result<[String; 10], &'static str> {
        crate::mac::contacts::me()
    }
}

#[cfg(all(not(target_os = "macos"), not(any(test, feature = "selftest"))))]
mod backend {
    // shortcut: no Windows store yet, add the Credential Manager when Phase 2c starts
    pub fn get(_: &str, _: &str) -> Result<Option<Vec<u8>>, &'static str> {
        Err(super::NOT_READ)
    }
    pub fn set(_: &str, _: &str, _: &[u8], _: bool) -> Result<(), &'static str> {
        Err(super::NOT_WRITTEN)
    }
    pub fn remove(_: &str, _: &str) -> Result<(), &'static str> {
        Ok(())
    }
    pub fn me() -> Result<[String; 10], &'static str> {
        Err("Contacts import is not on this system yet.")
    }
}

/// The fake: a map in memory, never the Keychain. Test switches make reads and writes fail.
#[cfg(any(test, feature = "selftest"))]
pub mod backend {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Mutex;

    pub static ITEMS: Mutex<Option<HashMap<String, Vec<u8>>>> = Mutex::new(None);
    pub static FAIL_READ: AtomicBool = AtomicBool::new(false);
    pub static FAIL_WRITE: AtomicBool = AtomicBool::new(false);
    /// The item is readable by other programs (the real backend's access check fails).
    pub static UNTRUSTED: AtomicBool = AtomicBool::new(false);
    pub static READS: AtomicUsize = AtomicUsize::new(0);
    pub static WRITES: AtomicUsize = AtomicUsize::new(0);
    /// The profile id the service name uses (None: the running profile).
    pub static PROFILE: Mutex<Option<String>> = Mutex::new(None);

    pub fn get(service: &str, account: &str) -> Result<Option<Vec<u8>>, &'static str> {
        READS.fetch_add(1, Ordering::SeqCst);
        if FAIL_READ.load(Ordering::SeqCst) {
            return Err(super::NOT_READ);
        }
        if UNTRUSTED.load(Ordering::SeqCst) && has(service, account) {
            return Err(super::UNTRUSTED);
        }
        Ok(ITEMS.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(&format!("{service}/{account}")).cloned()))
    }
    fn has(service: &str, account: &str) -> bool {
        ITEMS.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|m| m.contains_key(&format!("{service}/{account}")))
    }
    pub fn set(service: &str, account: &str, data: &[u8], exists: bool) -> Result<(), &'static str> {
        if UNTRUSTED.load(Ordering::SeqCst) && exists {
            return Err(super::UNTRUSTED);
        }
        WRITES.fetch_add(1, Ordering::SeqCst);
        if FAIL_WRITE.load(Ordering::SeqCst) {
            return Err(super::NOT_WRITTEN);
        }
        let mut g = ITEMS.lock().unwrap_or_else(|e| e.into_inner());
        let m = g.get_or_insert_with(HashMap::new);
        let key = format!("{service}/{account}");
        // As the Keychain: an add over an item, or an update with none, fails.
        if m.contains_key(&key) != exists {
            return Err(super::NOT_WRITTEN);
        }
        m.insert(key, data.to_vec());
        Ok(())
    }
    pub fn remove(service: &str, account: &str) -> Result<(), &'static str> {
        if FAIL_WRITE.load(Ordering::SeqCst) {
            return Err(super::NOT_RESET);
        }
        if let Some(m) = ITEMS.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            m.remove(&format!("{service}/{account}"));
        }
        Ok(())
    }
    /// The fake Me card (None: "no access").
    pub static ME: Mutex<Option<[String; 10]>> = Mutex::new(None);
    pub fn me() -> Result<[String; 10], &'static str> {
        ME.lock().unwrap_or_else(|e| e.into_inner()).clone().ok_or("Iron has no access to Contacts.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    /// The store's state is process-wide: these tests run one at a time.
    static ONE: Mutex<()> = Mutex::new(());

    fn fresh() -> MutexGuard<'static, ()> {
        let g = ONE.lock().unwrap_or_else(|e| e.into_inner());
        *backend::ITEMS.lock().unwrap() = None;
        *backend::PROFILE.lock().unwrap() = Some("unit".into());
        backend::FAIL_READ.store(false, Ordering::SeqCst);
        backend::FAIL_WRITE.store(false, Ordering::SeqCst);
        backend::UNTRUSTED.store(false, Ordering::SeqCst);
        forget();
        g
    }

    #[test]
    fn untrusted_or_bad_item_is_refused_and_reset_clears_it() {
        let _g = fresh();
        save(None, None, fixture()).unwrap();
        // Another program could read the item: refused, nothing written, the item left as it is.
        backend::UNTRUSTED.store(true, Ordering::SeqCst);
        forget();
        let w = backend::WRITES.load(Ordering::SeqCst);
        assert_eq!(list(), Err(UNTRUSTED));
        assert_eq!(save(None, None, fixture()), Err(UNTRUSTED));
        assert_eq!(backend::WRITES.load(Ordering::SeqCst), w);
        // Reset deletes the item whatever it holds; then a save adds a fresh one.
        assert_eq!(reset(), Ok(vec![]));
        backend::UNTRUSTED.store(false, Ordering::SeqCst);
        assert_eq!(list(), Ok(vec![]));
        assert_eq!(save(None, None, fixture()).map(|l| l.len()), Ok(1));
        // A malformed blob: refused, and reset is the way out too.
        let key = "Iron Autofill unit/addresses".to_string();
        backend::ITEMS.lock().unwrap().as_mut().unwrap().insert(key, b"{\"v\":2}".to_vec());
        forget();
        assert_eq!(list(), Err(BAD_STORE));
        assert_eq!(reset(), Ok(vec![]));
        assert_eq!(save(None, None, fixture()).map(|l| l.len()), Ok(1));
    }

    fn fixture() -> Address {
        Address { given: "Test".into(), family: "Fixture".into(), street1: "1 Example Way".into(), city: "Springfield".into(), state: "TX".into(), zip: "75001".into(), country: "US".into(), ..Default::default() }
    }

    #[test]
    fn round_trip() {
        let _g = fresh();
        assert_eq!(list(), Ok(vec![]));
        let l = save(None, None, fixture()).unwrap();
        assert_eq!(l, vec![fixture()]);
        // A new session reads it back from the item.
        forget();
        assert_eq!(list(), Ok(vec![fixture()]));
        let mut b = fixture();
        b.city = "Austin".into();
        assert_eq!(save(Some(0), Some(fixture()), b.clone()).unwrap(), vec![b.clone()]);
        // Settings showed an older copy: refused.
        assert_eq!(save(Some(0), Some(fixture()), fixture()), Err(CHANGED));
        assert_eq!(delete(0, &fixture()), Err(CHANGED));
        assert_eq!(delete(0, &b), Ok(vec![]));
        forget();
        assert_eq!(list(), Ok(vec![]));
    }

    #[test]
    fn bad_blob_is_refused_whole_and_never_rewritten() {
        let _g = fresh();
        let key = "Iron Autofill unit/addresses".to_string();
        for bad in [
            br#"{"v":2,"addresses":[]}"#.to_vec(),
            br#"{"v":1,"addresses":[{"given":"a","shoe":"x"}]}"#.to_vec(),
            br#"{"v":1}"#.to_vec(),
            b"not json".to_vec(),
            "{\"v\":1,\"addresses\":[{\"given\":\"a\u{202E}b\"}]}".as_bytes().to_vec(),
            format!(r#"{{"v":1,"addresses":[{{"given":"{}"}}]}}"#, "x".repeat(201)).into_bytes(),
            serde_json::to_vec(&serde_json::json!({"v": 1, "addresses": vec![fixture(); 51]})).unwrap(),
        ] {
            *backend::ITEMS.lock().unwrap() = Some([(key.clone(), bad.clone())].into());
            forget();
            assert!(list().is_err(), "{}", String::from_utf8_lossy(&bad));
            let w = backend::WRITES.load(Ordering::SeqCst);
            assert!(save(None, None, fixture()).is_err());
            assert_eq!(backend::WRITES.load(Ordering::SeqCst), w, "no write after a refused blob");
            assert_eq!(backend::ITEMS.lock().unwrap().as_ref().unwrap()[&key], bad, "the item is untouched");
        }
        // A read that fails (Deny, a rebuilt Iron with no prompt answer): nothing written either.
        *backend::ITEMS.lock().unwrap() = None;
        backend::FAIL_READ.store(true, Ordering::SeqCst);
        forget();
        assert_eq!(list(), Err(NOT_READ));
        let w = backend::WRITES.load(Ordering::SeqCst);
        assert_eq!(save(None, None, fixture()), Err(NOT_READ));
        assert_eq!(backend::WRITES.load(Ordering::SeqCst), w);
    }

    #[test]
    fn caps_and_strip() {
        let _g = fresh();
        let mut a = fixture();
        a.given = "Te\u{202E}st\u{200B}\u{0}  x\n".into();
        a.street2 = "  ".into();
        let c = clean(a).unwrap();
        assert_eq!(c.given, "Test x");
        assert_eq!(c.street2, "");
        let mut long = fixture();
        long.city = "y".repeat(201);
        assert_eq!(clean(long), Err(BAD_FIELD));
        let mut ok = fixture();
        ok.city = "y".repeat(200);
        assert!(clean(ok).is_ok());
        // Arabic text stays.
        let mut ar = fixture();
        ar.city = "الرياض".into();
        assert_eq!(clean(ar).unwrap().city, "الرياض");
        assert_eq!(clean(Address::default()), Err(EMPTY));
        for _ in 0..MAX_ADDRESSES {
            save(None, None, fixture()).unwrap();
        }
        assert_eq!(save(None, None, fixture()), Err(TOO_MANY));
    }

    #[test]
    fn me_card_is_a_cleaned_draft() {
        let _g = fresh();
        let card = ["Test", "Fixture", "", "1 Example Way\nUnit 2\nRear\nBack", "Springfield", "TX", "75001", "US", "+1 555 0100", "test@example.com"].map(String::from);
        *backend::ME.lock().unwrap() = Some(card);
        let a = import_me().unwrap();
        assert_eq!((a.street1.as_str(), a.street2.as_str(), a.street3.as_str()), ("1 Example Way", "Unit 2", "Rear, Back"));
        assert_eq!(list(), Ok(vec![]), "a draft is not saved");
        *backend::ME.lock().unwrap() = None;
        assert!(import_me().is_err());
    }

    #[test]
    fn failed_write_keeps_the_list() {
        let _g = fresh();
        save(None, None, fixture()).unwrap();
        backend::FAIL_WRITE.store(true, Ordering::SeqCst);
        assert!(save(None, None, fixture()).is_err());
        backend::FAIL_WRITE.store(false, Ordering::SeqCst);
        assert_eq!(list().unwrap().len(), 1);
    }
}
