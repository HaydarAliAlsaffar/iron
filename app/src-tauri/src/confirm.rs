// Text helpers for anything Iron shows from a page, the Stop answer, and the password helper's
// pairing code bar. Iron no longer asks Ali before Claude acts (Ali, 23/12/26): the agent confirm
// bar is gone. The one stop is paying, and Claude asks in the chat for it (paystop.rs).
use serde::Serialize;
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Instant;
use tauri::AppHandle;

/// Longest plain text Iron shows from a page on one line.
pub const MAX_TEXT: usize = 60;

pub const STOPPED: &str = "Claude was stopped.";
/// The pairing bar's answer for a bar that is no longer open.
pub const GONE: &str = "That question is no longer open.";
/// How often the pairing wait looks at its stop check.
const SLICE: std::time::Duration = std::time::Duration::from_millis(200);

// ---- text ----

/// Zero width, bidi, filler and other invisible characters that can hide or reorder text.
pub fn invisible(c: char) -> bool {
    matches!(c,
        '\u{00AD}' | '\u{034F}' | '\u{061C}' | '\u{115F}' | '\u{1160}' | '\u{17B4}' | '\u{17B5}'
        | '\u{180B}'..='\u{180F}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{206F}'
        | '\u{3164}' | '\u{FE00}'..='\u{FE0F}' | '\u{FEFF}' | '\u{FFA0}' | '\u{FFF9}'..='\u{FFFB}'
        | '\u{E0000}'..='\u{E007F}' | '\u{E0100}'..='\u{E01EF}')
}

/// A script as the bar shows it (CiC round 4 fix H2): exactly the code, its line breaks and tabs
/// kept. None if it is longer than `max` characters or holds a character the bar could not show
/// as JavaScript reads it: a control character other than \n and \t (\r and NEL end a line in
/// JavaScript), the line and paragraph separators (they end a `//` comment), or an invisible or
/// bidi character (it hides or reorders code).
pub fn code_text(s: &str, max: usize) -> Option<String> {
    let bad = |c: char| (c.is_control() && c != '\n' && c != '\t') || matches!(c, '\u{2028}' | '\u{2029}') || invisible(c);
    (s.chars().count() <= max && !s.chars().any(bad)).then(|| s.to_string())
}

/// Plain text for the bar: invisible characters dropped, control characters and runs of white
/// space made one space, trimmed, and cut to `max` characters (the last one becomes "…").
pub fn clean(s: &str, max: usize) -> String {
    // Sized up front and cut in place, so text such as a username leaves no grown or cut-off copy.
    let mut out = String::with_capacity(s.len() + '…'.len_utf8());
    let mut gap = false;
    for c in s.chars().filter(|c| !invisible(*c)) {
        if c.is_whitespace() || c.is_control() {
            gap = true;
            continue;
        }
        if gap && !out.is_empty() {
            out.push(' ');
        }
        gap = false;
        out.push(c);
    }
    if out.chars().count() > max {
        let cut = out.char_indices().nth(max.saturating_sub(1)).map_or(out.len(), |(i, _)| i);
        // SAFETY: zero bytes are valid UTF-8, and `cut` is a char boundary.
        crate::passwords::wipe_bytes(unsafe { &mut out.as_mut_vec()[cut..] });
        out.truncate(cut);
        out.push('…');
    }
    out
}


// ---- The pairing code bar (Phase 5 step 2) ----
// The password helper pairs with a 6-digit code macOS shows. Ali types it into this bar in the
// chrome, in the confirm bar slot. Chrome only, like every bar: a page cannot draw, read or answer
// it (`pw_pair_code` and `pw_pair_cancel` pass ipc_guard and the capability). Rust checks the code
// is exactly 6 ASCII digits, and takes it only while the helper is waiting for one. Never logged.
// One bar at a time (mac/apw.rs runs one request at a time). Lock order: PAIR is never held while
// mac/apw.rs's LIVE is taken (apw takes PAIR inside LIVE, never the other way). Cancel stays set
// until the bar closes, and it stops the helper itself through the hook apw registers.

pub const PAIR_ASK: &str = "Type the 6-digit code macOS is showing.";
pub const PAIR_WRONG: &str = "That code did not work. macOS will show a new one.";
const PAIR_NOT_YET: &str = "Wait for the new code, then type it.";

/// What the helper thread gets from the bar.
pub enum PairAnswer {
    Code(crate::passwords::Code),
    Cancel,
    Timeout,
    /// The bar went away (another bar, or the helper stopped).
    Closed,
}

#[derive(Clone, Serialize)]
pub struct PairView {
    pub id: u64,
    pub text: &'static str,
}

#[derive(Clone, Serialize)]
struct PairHead {
    seq: u64,
    pair: Option<PairView>,
}

struct PairOpen {
    view: PairView,
    /// The helper is waiting for a code (a challenge is out, so macOS shows one).
    want: bool,
    answer: Option<PairAnswer>,
    /// Cancel was pressed. Never cleared while the bar is open.
    cancelled: bool,
    /// The pairing succeeded (`pair_commit`): from then on Cancel is refused.
    done: bool,
    /// The helper this bar pairs (mac/apw.rs's helper id): Cancel stops exactly that one.
    owner: u64,
}

struct PairBook {
    seq: u64,
    next: u64,
    open: Option<PairOpen>,
}

static PAIR: Mutex<PairBook> = Mutex::new(PairBook { seq: 0, next: 0, open: None });
static PAIR_WAKE: Condvar = Condvar::new();
/// mac/apw.rs's stop for a bar's helper (by helper id), run on its own thread after Cancel.
static PAIR_STOP: std::sync::OnceLock<fn(u64)> = std::sync::OnceLock::new();

pub fn pair_on_cancel(f: fn(u64)) {
    let _ = PAIR_STOP.set(f);
}

fn pair_book() -> MutexGuard<'static, PairBook> {
    PAIR.lock().unwrap_or_else(|e| e.into_inner())
}

/// Tell the chrome what the bar shows (or none). Numbered; the chrome drops an older emit.
fn pair_show(app: &AppHandle) {
    let head = {
        let mut g = pair_book();
        g.seq += 1;
        PairHead { seq: g.seq, pair: g.open.as_ref().map(|o| o.view.clone()) }
    };
    // The bar shows in the front window only (one popover); the others get "none" with the same number.
    let key = crate::wins::key();
    for s in crate::ipc_guard::slots() {
        let h = if s == key { head.clone() } else { PairHead { seq: head.seq, pair: None } };
        crate::ipc_guard::emit_win(app, s, "pw-pair", h);
    }
}

/// Show a new bar for helper `owner` (any older one closes). Returns its id.
pub fn pair_open(app: &AppHandle, owner: u64) -> u64 {
    let id = {
        let mut g = pair_book();
        g.next += 1;
        let id = g.next;
        g.open = Some(PairOpen { view: PairView { id, text: PAIR_ASK }, want: false, answer: None, cancelled: false, done: false, owner });
        id
    };
    PAIR_WAKE.notify_all();
    pair_show(app);
    id
}

/// A wrong code: the bar says so and clears; macOS shows a new code after the next challenge. A
/// Cancel stays.
pub fn pair_wrong(app: &AppHandle, id: u64) {
    if let Some(o) = pair_book().open.as_mut().filter(|o| o.view.id == id && !o.cancelled) {
        o.view.text = PAIR_WRONG;
        o.answer = None;
    }
    pair_show(app);
}

pub fn pair_close(app: &AppHandle, id: u64) {
    {
        let mut g = pair_book();
        if g.open.as_ref().is_some_and(|o| o.view.id == id) {
            g.open = None;
        }
    }
    PAIR_WAKE.notify_all();
    pair_show(app);
}

/// Wake a waiting helper thread so it looks at `stop` again.
pub fn pair_wake() {
    PAIR_WAKE.notify_all();
}

/// Wait for Ali's code or Cancel on bar `id`, until `deadline` or `stop()` says the helper is gone.
pub fn pair_wait(id: u64, deadline: Instant, stop: impl Fn() -> bool) -> PairAnswer {
    loop {
        {
            let mut g = pair_book();
            match g.open.as_mut().filter(|o| o.view.id == id) {
                None => return PairAnswer::Closed,
                Some(o) if o.cancelled => return PairAnswer::Cancel,
                Some(o) => match o.answer.take() {
                    Some(a) => {
                        o.want = false;
                        return a;
                    }
                    None => o.want = true,
                },
            }
        }
        // Outside PAIR: `stop` takes the helper's own lock.
        if stop() {
            return PairAnswer::Closed;
        }
        let now = Instant::now();
        if now >= deadline {
            return PairAnswer::Timeout;
        }
        let g = pair_book();
        if g.open.as_ref().is_some_and(|o| o.view.id == id && o.answer.is_none()) {
            let _ = PAIR_WAKE.wait_timeout(g, SLICE.min(deadline - now));
        }
    }
}

/// The bar's Connect: exactly 6 ASCII digits, for the bar that is open and waiting.
pub fn pair_code(id: u64, code: &str) -> Result<(), String> {
    if code.len() > 64 {
        return Err("Type the 6 digits.".into());
    }
    let c = crate::passwords::code(code)?;
    {
        let mut g = pair_book();
        let o = g.open.as_mut().filter(|o| o.view.id == id).ok_or(GONE)?;
        if !o.want || o.answer.is_some() || o.cancelled || o.done {
            return Err(PAIR_NOT_YET.into());
        }
        o.answer = Some(PairAnswer::Code(c));
    }
    PAIR_WAKE.notify_all();
    Ok(())
}

/// The bar's Cancel: set for good on this bar, and the helper stops (on its own thread: a stop
/// can wait up to 2 s, and this runs on the main thread).
pub fn pair_cancel(id: u64) -> Result<(), String> {
    let owner = {
        let mut g = pair_book();
        // After a successful pairing (done) Cancel is too late: one side wins, under PAIR.
        let o = g.open.as_mut().filter(|o| o.view.id == id && !o.done).ok_or(GONE)?;
        o.cancelled = true;
        o.answer = None;
        o.owner
    };
    PAIR_WAKE.notify_all();
    if let Some(&f) = PAIR_STOP.get() {
        std::thread::spawn(move || f(owner));
    }
    Ok(())
}

/// The front window changed (wins.rs): an open pairing bar is cancelled as its Cancel would (the
/// helper stops; Ali starts again from the new front window).
pub fn pair_cancel_open() {
    let id = pair_book().open.as_ref().filter(|o| !o.done && !o.cancelled).map(|o| o.view.id);
    if let Some(id) = id {
        let _ = pair_cancel(id);
    }
}

/// The pairing succeeded: under PAIR, if bar `id` is open and not cancelled, run `paired` (the
/// helper's switch to paired) and mark the bar done, so a later Cancel is refused. False: Cancel
/// won (or the bar is gone), and `paired` never ran. The caller holds LIVE (order LIVE, PAIR).
pub fn pair_commit(id: u64, paired: impl FnOnce()) -> bool {
    let mut g = pair_book();
    match g.open.as_mut().filter(|o| o.view.id == id && !o.cancelled && !o.done) {
        Some(o) => {
            paired();
            o.done = true;
            true
        }
        None => false,
    }
}

/// Was Cancel pressed on bar `id`? A bar that is not open counts as cancelled (fail closed).
pub fn pair_cancelled(id: u64) -> bool {
    !pair_book().open.as_ref().is_some_and(|o| o.view.id == id && !o.cancelled)
}

/// The open bar's id and text, if it waits for a code (selftest).
#[cfg(feature = "selftest")]
pub fn pair_waiting() -> Option<(u64, &'static str)> {
    pair_book().open.as_ref().filter(|o| o.want && o.answer.is_none()).map(|o| (o.view.id, o.view.text))
}

#[cfg(feature = "selftest")]
pub fn pair_open_id() -> Option<u64> {
    pair_book().open.as_ref().map(|o| o.view.id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn page_text_is_plain() {
        assert_eq!(clean("Pay\u{202E}evil\u{200B}\u{206A}\u{3164}\u{FE0F}\u{115F} \n\t now <b>x</b>\u{0007}", 60), "Payevil now <b>x</b>");
        assert_eq!(clean("  a  b  ", 60), "a b");
        assert_eq!(clean("\u{2066}\u{2069}\u{FEFF}\u{FFA0}\u{1160}\u{E0101}", 60), "");
        assert_eq!(clean("abcdef", 4), "abc…");
        assert_eq!(clean("ab", 0), "…");
        let c = clean(&"é".repeat(70), 64);
        assert_eq!((c.chars().count(), c.ends_with('…')), (64, true));
        assert!(c.capacity() <= "é".repeat(70).len() + 3, "cut in place, never grown");
        assert_eq!(code_text("a\n\tb", 10).as_deref(), Some("a\n\tb"));
        for bad in ["a\rb", "a\u{2028}b", "a\u{202E}b", "a\u{0007}b"] {
            assert_eq!(code_text(bad, 10), None, "{bad:?}");
        }
        assert_eq!(code_text("abc", 2), None);
    }

    #[test]
    fn pair_code_only_while_waiting_and_only_6_digits() {
        let id = {
            let mut g = pair_book();
            g.next += 1;
            let id = g.next;
            g.open = Some(PairOpen { view: PairView { id, text: PAIR_ASK }, want: false, answer: None, cancelled: false, done: false, owner: 7 });
            id
        };
        // Not waiting yet: refused.
        assert!(pair_code(id, "123456").is_err());
        pair_book().open.as_mut().unwrap().want = true;
        for bad in ["12345", "1234567", "12345a", " 123456", "١٢٣٤٥٦", &"1".repeat(100)] {
            assert!(pair_code(id, bad).is_err(), "{bad:?}");
        }
        assert!(pair_code(id + 1, "123456").is_err(), "another bar's id");
        assert!(pair_code(id, "123456").is_ok());
        assert!(pair_code(id, "654321").is_err(), "one code per round");
        match pair_wait(id, Instant::now() + Duration::from_secs(1), || false) {
            PairAnswer::Code(c) => assert_eq!(c.as_str(), "123456"),
            _ => panic!("no code"),
        }
        assert!(matches!(pair_wait(id, Instant::now() + Duration::from_millis(50), || false), PairAnswer::Timeout));
        assert!(matches!(pair_wait(id, Instant::now() + Duration::from_secs(5), || true), PairAnswer::Closed));
        assert!(!pair_cancelled(id));
        assert!(pair_cancel(id).is_ok());
        assert!(matches!(pair_wait(id, Instant::now() + Duration::from_secs(1), || false), PairAnswer::Cancel));
        // Cancel stays: a second wait, a wrong-code reset and a late code do not undo it.
        assert!(matches!(pair_wait(id, Instant::now() + Duration::from_secs(1), || false), PairAnswer::Cancel));
        {
            let mut g = pair_book();
            let o = g.open.as_mut().unwrap();
            (o.cancelled, o.want) = (true, true);
            o.view.text = PAIR_ASK;
        }
        assert!(pair_code(id, "123456").is_err(), "no code after Cancel");
        assert!(pair_cancelled(id));
        assert!(pair_cancelled(id + 1), "a bar that is not open counts as cancelled");
        let mut ran = false;
        assert!(!pair_commit(id, || ran = true) && !ran, "no commit after Cancel");
        // A fresh bar: the commit wins, and a Cancel after it is refused.
        pair_book().open.as_mut().unwrap().cancelled = false;
        assert!(pair_commit(id, || ran = true) && ran);
        assert!(pair_cancel(id).is_err(), "Cancel after a commit is refused");
        assert!(!pair_commit(id, || {}), "one commit per bar");
        pair_book().open = None;
        assert!(matches!(pair_wait(id, Instant::now() + Duration::from_secs(1), || false), PairAnswer::Closed));
        assert!(pair_cancel(id).is_err());
    }
}
