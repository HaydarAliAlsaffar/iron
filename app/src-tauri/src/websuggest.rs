// Search suggestions from the search engine while you type (B2). Off-device on purpose, so every
// rule here is about what may leave: the typed text goes to the engine only if it is plain search
// words, the setting is on, and the page you are on is not one Claude uses. The typed text is
// untrusted and so is the answer.
//
// What is sent, to whom: the typed words, in the address of one https request, to Google's suggest
// endpoint (the engine nav.rs searches with). No cookies, no sign-in, no referrer, nothing else of yours.
use std::io::Read;
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use tauri::{AppHandle, Manager, Url};
#[cfg(feature = "selftest")]
use ureq::unversioned::resolver::DefaultResolver;
use ureq::unversioned::transport::DefaultConnector;

use crate::keywords::Keyword;
use crate::suggest::Suggestion;

const ON_MARKER: &str = "suggest-on";
const OFF_MARKER: &str = "suggest-off";
#[cfg(not(feature = "selftest"))]
const ENDPOINT: &str = "https://suggestqueries.google.com/complete/search?client=firefox";
pub const DEBOUNCE: Duration = Duration::from_millis(150);
pub const TIMEOUT: Duration = Duration::from_millis(1500);
const MAX_BODY: u64 = 64 * 1024;
const MAX_QUERY_CHARS: usize = 120;
const MAX_ROW_CHARS: usize = 100;
/// Rows shown. The engine's list is read up to twice that far (some get dropped by the clean-up).
const MAX_ROWS: usize = 4;

/// The saved choice: 0 never decided (nothing is sent), 1 on, 2 off.
static STATE: AtomicU8 = AtomicU8::new(0);
/// Number of the latest ask. An answer whose number is no longer the latest is dropped.
static GEN: AtomicU64 = AtomicU64::new(0);
/// One request in flight at a time.
static GATE: Mutex<()> = Mutex::new(());
/// Requests that really went out (selftest reads it).
pub static SENT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Selftest only: the fixture's address that stands in for the engine. With none set, a selftest
/// build sends nothing, so no other test can reach a real engine.
#[cfg(feature = "selftest")]
pub static OVERRIDE: Mutex<Option<String>> = Mutex::new(None);

/// Selftest only: IRON_SUGGEST_CONTROL=nofilter, nostale, notab, noauth or notimeout turns one rule off, so its line must fail.
#[cfg(feature = "selftest")]
fn control(name: &str) -> bool {
    std::env::var("IRON_SUGGEST_CONTROL").is_ok_and(|v| v == name)
}
#[cfg(not(feature = "selftest"))]
fn control(_: &str) -> bool {
    false
}

/// Only a saved "on" lets anything leave. Never decided, or off, sends nothing.
/// Windows (and anything but the Mac) has no lasting off switch yet, so it never sends: fail closed.
pub fn is_on() -> bool {
    cfg!(target_os = "macos") && STATE.load(Ordering::SeqCst) == 1
}

/// Taken by `set` and by the last check before a request, and held through the request, so a request
/// that starts after `set(false)` returned is impossible.
static AUTH: Mutex<()> = Mutex::new(());
/// Selftest only: pause every ask just before its last check (`PAUSED` says it is waiting).
#[cfg(feature = "selftest")]
pub static PAUSE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
#[cfg(feature = "selftest")]
pub static PAUSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Has Ali answered the one-time question (or used the menu)?
pub fn decided() -> bool {
    STATE.load(Ordering::SeqCst) != 0
}

/// "ask", "on" or "off".
pub fn state_name() -> &'static str {
    ["ask", "on", "off"][usize::from(STATE.load(Ordering::SeqCst)).min(2)]
}

/// Read the saved choice. Call once at start. Both files (should not happen) count as off.
pub fn start(dir: &std::path::Path) {
    let v = if dir.join(OFF_MARKER).is_file() { 2 } else { u8::from(dir.join(ON_MARKER).is_file()) };
    STATE.store(v, Ordering::SeqCst);
}

/// The strip's buttons and the menu click. The new marker is written first and the old one removed;
/// the switch changes only if that worked. Any answer still on its way is dropped.
pub fn set(app: &AppHandle, on: bool) -> Result<(), String> {
    let dir = app.state::<crate::db::DataDir>().0.clone();
    let _auth = AUTH.lock().unwrap_or_else(|e| e.into_inner());
    let (keep, drop) = if on { (ON_MARKER, OFF_MARKER) } else { (OFF_MARKER, ON_MARKER) };
    std::fs::write(dir.join(keep), if on { b"on".as_slice() } else { b"off".as_slice() }).map_err(|e| e.to_string())?;
    if dir.join(drop).exists() {
        std::fs::remove_file(dir.join(drop)).map_err(|e| e.to_string())?;
    }
    STATE.store(if on { 1 } else { 2 }, Ordering::SeqCst);
    GEN.fetch_add(1, Ordering::SeqCst);
    Ok(())
}

/// Selftest only: back to "never decided".
#[cfg(feature = "selftest")]
pub fn reset_for_test(app: &AppHandle) {
    let dir = app.state::<crate::db::DataDir>().0.clone();
    let _ = std::fs::remove_file(dir.join(ON_MARKER));
    let _ = std::fs::remove_file(dir.join(OFF_MARKER));
    STATE.store(0, Ordering::SeqCst);
}

/// May this text leave the machine? Plain search words only: nothing that looks like an address, a
/// path, an IP, localhost, a keyword search ("yt cats", "yt"), an @ scope or an account name, and
/// nothing long. Strict on purpose: a refused search just gets no web rows.
pub fn should_send(typed: &str, keywords: &[Keyword]) -> bool {
    let q = typed.trim();
    let n = q.chars().count();
    if n == 0 || n > MAX_QUERY_CHARS || q.chars().any(|c| c == '@' || c.is_control() || hidden(c)) {
        return false;
    }
    let first = q.split_whitespace().next().unwrap_or("");
    if keywords.iter().any(|k| k.keyword.eq_ignore_ascii_case(first)) {
        return false;
    }
    q.split_whitespace().all(crate::nav::is_plain_search_word)
}

/// Invisible and direction-changing characters (bidi marks and embeddings, isolates, zero width, BOM,
/// line and paragraph separators).
fn hidden(c: char) -> bool {
    matches!(c, '\u{61C}' | '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}' | '\u{2060}'..='\u{2069}' | '\u{FEFF}')
}

/// One suggestion made safe to show: control and invisible characters gone (a control character
/// becomes a space), spaces tidied, at most 100 characters. None if nothing is left.
pub fn clean(s: &str) -> Option<String> {
    let spaced: String = s.chars().filter(|&c| !hidden(c)).map(|c| if c.is_control() { ' ' } else { c }).collect();
    let tidy: String = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    let cut: String = tidy.chars().take(MAX_ROW_CHARS).collect();
    let cut = cut.trim_end().to_string();
    (!cut.is_empty()).then_some(cut)
}

/// The engine's answer: `["typed text", ["a", "b", ...], ...]` (Google, DuckDuckGo with `type=list`
/// and Brave all answer this way; measured 02/12/26). Anything else, or a list with a non-text
/// entry, gives None. Extra trailing items (Google adds metadata) are ignored.
pub fn parse(body: &[u8]) -> Option<Vec<String>> {
    let v: serde_json::Value = serde_json::from_slice(body).ok()?;
    let arr = v.as_array()?;
    arr.first()?.as_str()?;
    let list = arr.get(1)?.as_array()?;
    list.iter().take(MAX_ROWS * 2).map(|s| s.as_str().map(str::to_string)).collect()
}

/// Rows for the list: cleaned, not the typed text itself, no repeats, at most four. The address of each
/// row is a search page built here, never taken from the answer.
pub fn rows(typed: &str, found: Vec<String>) -> Vec<Suggestion> {
    let typed = typed.trim().to_lowercase();
    let mut seen: Vec<String> = vec![typed];
    let mut out = Vec::new();
    for s in found.iter().filter_map(|s| clean(s)) {
        let key = s.to_lowercase();
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        out.push(Suggestion { kind: "search", url: crate::nav::search(&s).to_string(), title: s, tab_id: None, id: None });
        if out.len() == MAX_ROWS {
            break;
        }
    }
    out
}

/// At most 64 KB: one byte more and the whole answer is refused.
fn read_capped(r: impl Read) -> Option<Vec<u8>> {
    let mut b = Vec::new();
    r.take(MAX_BODY + 1).read_to_end(&mut b).ok()?;
    (b.len() as u64 <= MAX_BODY).then_some(b)
}

/// The request address and whether https is required. In a selftest build only the fixture override
/// is used, and with none set there is no address at all.
fn endpoint(q: &str) -> Option<(Url, bool)> {
    #[cfg(feature = "selftest")]
    {
        let base = OVERRIDE.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
        let mut u = Url::parse(&base).ok()?;
        u.query_pairs_mut().append_pair("q", q);
        Some((u, false))
    }
    #[cfg(not(feature = "selftest"))]
    {
        let mut u = Url::parse(ENDPOINT).ok()?;
        u.query_pairs_mut().append_pair("q", q);
        Some((u, true))
    }
}

fn fetch(url: &Url, https_only: bool) -> Option<Vec<u8>> {
    SENT.fetch_add(1, Ordering::SeqCst);
    // No cookie jar (ureq keeps none), no redirects, https only, 1.5 s for the whole thing (a slow body
    // counts too), and only public addresses at connect time (as for site icons).
    let config = ureq::config::Config::builder().timeout_global(Some(if control("notimeout") { Duration::from_secs(8) } else { TIMEOUT })).max_redirects(0).http_status_as_error(false).https_only(https_only).build();
    #[cfg(feature = "selftest")]
    let agent = ureq::Agent::with_parts(config, DefaultConnector::default(), DefaultResolver::default()); // the fixture is on 127.0.0.1
    #[cfg(not(feature = "selftest"))]
    let agent = ureq::Agent::with_parts(config, DefaultConnector::default(), crate::favicon::PublicOnly);
    let resp = agent.get(url.as_str()).header("Accept", "application/json").call().ok()?;
    if resp.status().as_u16() != 200 {
        return None;
    }
    read_capped(resp.into_body().into_reader())
}

/// What the chrome gets back: the rows, and `ask` when Ali has never decided and the text is plain
/// search words (the chrome then shows the one-line question; nothing is sent).
#[derive(serde::Serialize, Debug, Default)]
pub struct Answer {
    pub rows: Vec<Suggestion>,
    pub ask: bool,
}

/// Rows for the tab you are in now. Selftest and the like: the tab is whichever is active.
pub fn run(app: &AppHandle, typed: &str) -> Vec<Suggestion> {
    answer(app, crate::tabs::active_id(app), typed).rows
}

/// Web rows for what is typed in tab `tab` (the tab the chrome saw when the key was pressed; None: no tab).
/// Blocking: the command runs it on a worker thread. A new ask (or an empty one, a tab switch, or the
/// setting turning off) makes every older ask give nothing: the older one is dropped, not stopped, and it
/// is dropped before the request if it is still waiting, and after it if not. Nothing is sent, and no
/// rows are given, unless `tab` is still the tab you look at and Claude does not use it.
pub fn answer(app: &AppHandle, tab: Option<u32>, typed: &str) -> Answer {
    let me = GEN.fetch_add(1, Ordering::SeqCst) + 1;
    // The tab is still the one in front and Claude has not touched it, read as one snapshot.
    let tab_ok = || if control("notab") { !crate::tabs::claude_active(app) } else { crate::tabs::active_ok(app, tab) };
    let stale = || (GEN.load(Ordering::SeqCst) != me && !control("nostale")) || !is_on() || !tab_ok();
    let q = typed.trim();
    let plain = should_send(q, &crate::keywords::table(app)) || control("nofilter");
    if !plain || !tab_ok() {
        return Answer::default();
    }
    if !is_on() {
        return Answer { rows: Vec::new(), ask: cfg!(target_os = "macos") && !decided() };
    }
    let Some((url, https_only)) = endpoint(q) else { return Answer::default() };
    std::thread::sleep(DEBOUNCE);
    let _one = GATE.lock().unwrap_or_else(|e| e.into_inner());
    if stale() {
        return Answer::default();
    }
    #[cfg(feature = "selftest")]
    while PAUSE.load(Ordering::SeqCst) {
        PAUSED.store(true, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(10));
    }
    // The last check, under the lock `set` takes, and the request goes out while it is held.
    let auth = AUTH.lock().unwrap_or_else(|e| e.into_inner());
    if !control("noauth") && stale() {
        return Answer::default();
    }
    let body = fetch(&url, https_only);
    drop(auth);
    if stale() {
        return Answer::default();
    }
    Answer { rows: body.and_then(|b| parse(&b)).map(|f| rows(q, f)).unwrap_or_default(), ask: false }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kw() -> Vec<Keyword> {
        crate::keywords::load(&crate::db::open(":memory:").unwrap()).unwrap()
    }

    #[test]
    fn plain_search_words_go() {
        for q in ["rust lang", "weather today", "how to cook rice", "c++ tutorial", "مرحبا", "cats", "  cats  "] {
            assert!(should_send(q, &kw()), "{q}");
        }
    }

    #[test]
    fn anything_address_like_stays_home() {
        let long = "a ".repeat(61);
        let cases = [
            "", "   ", "example.com", "https://example.com", "http://x.test/a?b=1", "example.com/login", "www.bank.com", "foo bar.com",
            "/Users/ali/secret.txt", "~/notes", "./x", "C:\\Users\\a", "file:///etc/passwd", "localhost", "localhost:3000", "192.168.1.1", "10.0.0.5 router",
            "127.0.0.1", "::1", "[::1]", "2130706433", "0x7f000001", "javascript:alert(1)", "site:example.com", "me@example.com", "@tabs", "@tabs x",
            "example.com.", ".example.com", "example.", "node.js", "yt cats", "yt", "YT cats", "g rust", "gh x", "maps", "cats\nyt", "a\u{202E}b", "a\u{200B}b", &long,
        ];
        for q in cases {
            assert!(!should_send(q, &kw()), "{q:?} must not be sent");
        }
        assert!(should_send(&"a".repeat(120), &kw()) && !should_send(&"a".repeat(121), &kw()), "120 characters, counted as characters");
    }

    /// Run once by hand (`cargo test real_engine -- --ignored`): the real request path, the real endpoint, an Arabic query.
    #[test]
    #[ignore]
    #[cfg(not(feature = "selftest"))]
    fn real_engine_once() {
        for q in ["rust lang", "\u{645}\u{631}\u{62d}\u{628}\u{627}"] {
            let (url, https_only) = endpoint(q).unwrap();
            assert!(https_only && url.as_str().starts_with("https://suggestqueries.google.com/complete/search?client=firefox&q="));
            let body = fetch(&url, https_only).expect("fetch");
            let found = parse(&body).unwrap_or_else(|| panic!("parse failed on {}", String::from_utf8_lossy(&body)));
            let r = rows(q, found);
            println!("{q}: {:?}", r.iter().map(|s| s.title.as_str()).collect::<Vec<_>>());
            assert!(!r.is_empty());
        }
    }

    #[test]
    fn the_three_engines_answer_one_shape() {
        // Measured 02/12/26 for "rust lang".
        let google = br#"["rust lang",["rust language","rust lang","rust lang book"],[],{"google:suggestsubtypes":[[512],[512],[512]]}]"#;
        let ddg = br#"["rust lang",["rust language","rust lang","rust language tutorial"]]"#;
        let brave = br#"["rust lang",["rust lang","rust language","rust lang uuid"]]"#;
        assert_eq!(parse(google).unwrap(), ["rust language", "rust lang", "rust lang book"]);
        assert_eq!(parse(ddg).unwrap().len(), 3);
        assert_eq!(parse(brave).unwrap()[2], "rust lang uuid");
        assert_eq!(parse(br#"["x",[]]"#).unwrap().len(), 0);
    }

    #[test]
    fn a_bad_answer_gives_nothing() {
        for b in [&b""[..], b"null", b"{}", b"[]", b"[\"x\"]", b"[\"x\",null]", b"[\"x\",\"a\"]", b"[1,[\"a\"]]", b"[\"x\",[\"a\",1]]", b"[\"x\",[\"a\",null]]", b"[\"x\",[\"a\"", b"<html>", b"[\"x\",[\"\xff\xfe\"]]"] {
            assert!(parse(b).is_none(), "{:?}", String::from_utf8_lossy(b));
        }
        // Deep nesting is refused by the parser, not by the stack.
        let deep = format!("[\"x\",{}{}]", "[".repeat(5000), "]".repeat(5000));
        assert!(parse(deep.as_bytes()).is_none());
    }

    #[test]
    fn the_body_is_capped_at_64_kb() {
        assert_eq!(read_capped(&vec![b'a'; 65536][..]).unwrap().len(), 65536);
        assert!(read_capped(&vec![b'a'; 65537][..]).is_none());
        let big = format!("[\"x\",[\"{}\"]]", "a".repeat(70_000));
        assert!(read_capped(big.as_bytes()).is_none());
    }

    #[test]
    fn clean_strips_and_cuts() {
        assert_eq!(clean("a\u{202E}b\u{200B}c\u{FEFF}").as_deref(), Some("abc"));
        assert_eq!(clean("a\nb\tc\u{7}d").as_deref(), Some("a b c d"));
        assert_eq!(clean("  two   spaces ").as_deref(), Some("two spaces"));
        assert_eq!(clean("\u{202E}\u{7}  "), None);
        assert_eq!(clean(&"é".repeat(300)).unwrap().chars().count(), 100);
        assert_eq!(clean(&format!("{} x", "a".repeat(99))).unwrap(), "a".repeat(99), "the cut ends clean");
    }

    #[test]
    fn rows_are_four_safe_searches() {
        let found: Vec<String> = ["Cats", "cats and dogs", "CATS AND DOGS", "\u{202E}cat food", "cat <b>x</b>", "https://evil.test/x", "cat 5", "cat 6"].iter().map(|s| s.to_string()).collect();
        let r = rows("cats", found);
        assert_eq!(r.len(), 4, "the typed text and repeats are dropped, four at most");
        assert_eq!(r[0].title, "cats and dogs");
        assert_eq!(r[1].title, "cat food");
        assert!(r.iter().all(|s| s.kind == "search" && s.url.starts_with("https://www.google.com/search?q=")));
        // The address is a search of the text, whatever the text is.
        assert_eq!(r[3].url, "https://www.google.com/search?q=https%3A%2F%2Fevil.test%2Fx");
    }
}
