//! Passwords (Phase 5 step 2, Sec), the part that is the same on every platform: which origin a
//! login may be asked for, the 6-digit pairing code, and the messages Iron writes to and reads from
//! the helper's pipe (mac/apw.rs). Everything read from the pipe is untrusted: each message is
//! capped at 1 MB, must have the exact shape below, and anything else is refused.
//! No value (password, username, code) is ever logged. Iron's own copies are overwritten when they
//! are dropped (by hand, no extra crate). Copies inside serde, Tauri, Chrome and WebKit are not ours.
use serde_json::{json, Map, Value};
use tauri::Url;

/// The biggest message Iron reads from the pipe, or a page sends as a code.
pub const MAX_MSG: usize = 1 << 20;
/// Usernames one origin may return, and the longest one (bytes).
pub const MAX_NAMES: usize = 50;
pub const MAX_NAME: usize = 512;
/// The longest password Iron takes (bytes).
pub const MAX_SECRET: usize = 4096;
const MAX_URL: usize = 2048;

/// Iron's sentence for a page that may not get a login.
pub const NOT_HTTPS: &str = "Iron fills passwords only on https pages.";
/// Anything Iron recorded at the click (tab, page, owner, origin) changed before the fill.
pub const CHANGED: &str = "The page changed. Nothing was filled.";

/// Selftest only, set by the runner for its fill lines: the fixture's http://127.0.0.1:<port> also
/// counts as an origin (it has no TLS). Every other http address is still refused.
#[cfg(feature = "selftest")]
pub static TEST_HTTP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// An https origin in its exact form: `https://host` or `https://host:port` (443 is left out).
/// The host is ASCII (punycode), lowercase, with no trailing dot. Only `origin` makes one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Origin(String);

impl Origin {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The origin of a page address, for asking the helper. Refused: anything but https, a user name or
/// password in the address, a trailing dot, an IPv6 literal, and any host that is not plain ASCII
/// labels (the URL parser has already turned a Unicode name into punycode). The path is ignored.
pub fn origin(url: &str) -> Result<Origin, &'static str> {
    if url.len() > MAX_URL {
        return Err(NOT_HTTPS);
    }
    let u = Url::parse(url).map_err(|_| NOT_HTTPS)?;
    #[cfg(feature = "selftest")]
    if TEST_HTTP.load(std::sync::atomic::Ordering::SeqCst) && u.scheme() == "http" && u.host_str() == Some("127.0.0.1") && u.username().is_empty() && u.password().is_none() {
        if let Some(p) = u.port() {
            return Ok(Origin(format!("http://127.0.0.1:{p}")));
        }
    }
    if u.scheme() != "https" || !u.username().is_empty() || u.password().is_some() {
        return Err(NOT_HTTPS);
    }
    let host = u.host_str().filter(|h| valid_host(h)).ok_or(NOT_HTTPS)?;
    Ok(Origin(match u.port() {
        Some(p) => format!("https://{host}:{p}"),
        None => format!("https://{host}"),
    }))
}

/// a-z, 0-9, "-" and "."; labels of 1 to 63, none starts or ends with "-"; 253 at most. The same
/// rule as the Touch ID reason (mac/auth.rs), so a host that passes here can be shown there.
fn valid_host(host: &str) -> bool {
    host.len() <= 253
        && host.split('.').all(|l| {
            (1..=63).contains(&l.len()) && !l.starts_with('-') && !l.ends_with('-') && l.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

/// A pairing code: exactly 6 ASCII digits. Overwritten when dropped.
pub struct Code([u8; 6]);

impl Code {
    pub fn as_str(&self) -> &str {
        // Only `code` makes one, from 6 ASCII digits.
        std::str::from_utf8(&self.0).unwrap_or("")
    }
}

impl Drop for Code {
    fn drop(&mut self) {
        wipe_bytes(&mut self.0);
    }
}

/// Exactly 6 ASCII digits, nothing around them (no spaces, no other digits such as Arabic-Indic).
pub fn code(s: &str) -> Result<Code, &'static str> {
    let b = s.as_bytes();
    if b.len() != 6 || !b.iter().all(u8::is_ascii_digit) {
        return Err("Type the 6 digits.");
    }
    let mut c = [0u8; 6];
    c.copy_from_slice(b);
    Ok(Code(c))
}

/// A password. Never printed (Debug shows nothing), overwritten when dropped.
pub struct Secret(String);

impl Secret {
    /// Take a String as a secret (it is wiped when the Secret drops).
    pub fn new(s: String) -> Self {
        Secret(s)
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    /// The String itself, for a JSON value that moves it on (the caller wipes it, as `frame` does).
    pub(crate) fn into_string(mut self) -> String {
        std::mem::take(&mut self.0)
    }
}

// Phase 6 step 2: a typed password parses straight into a Secret, so a failed parse wipes it too.
impl<'de> serde::Deserialize<'de> for Secret {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        <String as serde::Deserialize>::deserialize(d).map(Secret)
    }
}

/// Usernames from the helper, and whether Apple's helper will ask Touch ID at the password request
/// (its RequiresUserAuthenticationToFill). Wiped when dropped, like `Secret`.
pub struct Names(pub(crate) Vec<String>, pub(crate) bool);

impl Names {
    pub fn list(&self) -> &[String] {
        &self.0
    }

    /// True only if Apple's reply said a literal true: then Apple asks Touch ID, not Iron.
    pub fn apple_asks(&self) -> bool {
        self.1
    }
}

impl Drop for Names {
    fn drop(&mut self) {
        self.0.iter_mut().for_each(wipe_string);
    }
}

impl std::fmt::Debug for Names {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Names({})", self.0.len())
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(..)")
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        wipe_string(&mut self.0);
    }
}

/// Overwrite bytes with volatile writes, so the compiler cannot skip them as dead stores.
pub fn wipe_bytes(b: &mut [u8]) {
    for x in b.iter_mut() {
        // SAFETY: `x` is a valid, aligned &mut u8.
        unsafe { std::ptr::write_volatile(x, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

/// Overwrite a whole buffer, its spare capacity too (bytes a drain moved or a clear left behind).
pub fn wipe_vec(v: &mut Vec<u8>) {
    let cap = v.capacity();
    let p = v.as_mut_ptr();
    for i in 0..cap {
        // SAFETY: every byte below the capacity belongs to this allocation; u8 has no invalid values.
        unsafe { std::ptr::write_volatile(p.add(i), 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    v.clear();
}

/// Overwrite a String in place (zero bytes are valid UTF-8), then empty it.
pub fn wipe_string(s: &mut String) {
    // SAFETY: only zero bytes are written, so the String stays valid UTF-8.
    wipe_vec(unsafe { s.as_mut_vec() });
}

/// Overwrite every string in a JSON value, map keys left as they are (they are Iron's own words).
pub fn wipe_value(v: &mut Value) {
    match v {
        Value::String(s) => wipe_string(s),
        Value::Array(a) => a.iter_mut().for_each(wipe_value),
        Value::Object(o) => o.values_mut().for_each(wipe_value),
        _ => {}
    }
}

// ---- pipe messages (Chrome DevTools protocol, JSON plus a NUL byte) ----

/// One command for the pipe: JSON plus the NUL that ends it. `params` is overwritten once it is
/// written out (it can carry a code or a username); the caller overwrites the bytes after the write.
pub fn frame(id: u64, method: &str, mut params: Value, session: Option<&str>) -> Vec<u8> {
    let mut m = json!({"id": id, "method": method});
    m["params"] = std::mem::take(&mut params);
    if let Some(s) = session {
        m["sessionId"] = json!(s);
    }
    // Sized up front, so a usual message never reallocates (a grown Vec leaves an unwiped copy).
    let mut b = Vec::with_capacity(4096);
    if serde_json::to_writer(&mut b, &m).is_err() {
        wipe_vec(&mut b);
        b.clear();
    }
    wipe_value(&mut m);
    b.push(0);
    b
}

/// What one message from the pipe is.
#[derive(Debug, PartialEq)]
pub enum Frame {
    /// The answer to command `id`: its result object, or the error code Chrome gave.
    Reply { id: u64, result: Result<Value, i64> },
    /// An event Iron did not ask for. Ignored.
    Event,
}

/// Read one message (without its NUL). Refused: over 1 MB, not JSON, not an object, an id that is
/// not a whole number, a reply with both or neither of result and error, a result that is not an
/// object, and any key Iron does not expect.
pub fn parse_frame(b: &[u8]) -> Result<Frame, &'static str> {
    if b.len() > MAX_MSG {
        return Err("message over 1 MB");
    }
    let mut v: Value = serde_json::from_slice(b).map_err(|_| "message is not JSON")?;
    let r = frame_of(&mut v);
    wipe_value(&mut v); // what is left: an event's params, or a refused message
    r
}

fn frame_of(v: &mut Value) -> Result<Frame, &'static str> {
    let Value::Object(o) = v else { return Err("message is not an object") };
    if let Some(s) = o.get("sessionId") {
        if !s.is_string() {
            return Err("bad session id");
        }
    }
    if !o.contains_key("id") {
        if !o.get("method").is_some_and(Value::is_string) || !only(o, &["method", "params", "sessionId"]) {
            return Err("bad event");
        }
        return Ok(Frame::Event);
    }
    let id = o.get("id").and_then(Value::as_u64).ok_or("bad id")?;
    if !only(o, &["id", "result", "error", "sessionId"]) {
        return Err("unexpected key");
    }
    match (o.remove("result"), o.remove("error")) {
        (Some(r @ Value::Object(_)), None) => Ok(Frame::Reply { id, result: Ok(r) }),
        (None, Some(Value::Object(e))) => Ok(Frame::Reply { id, result: Err(e.get("code").and_then(Value::as_i64).unwrap_or(0)) }),
        _ => Err("bad reply"),
    }
}

/// Every key of `o` is in `allowed`.
fn only(o: &Map<String, Value>, allowed: &[&str]) -> bool {
    o.keys().all(|k| allowed.contains(&k.as_str()))
}

/// Exactly these keys.
fn exactly(o: &Map<String, Value>, keys: &[&str]) -> bool {
    o.len() == keys.len() && only(o, keys)
}

/// The value a bridge function returned, from a `Runtime.callFunctionOn` result
/// (`{"result": {"type": .., "value": ..}}`). A thrown error is refused, and its text is not read.
pub fn bridge_value(mut r: Value) -> Result<Value, &'static str> {
    let out = (|| {
        let o = r.as_object_mut().ok_or("bad result")?;
        if o.contains_key("exceptionDetails") {
            return Err("the bridge threw");
        }
        let inner = o.get_mut("result").and_then(Value::as_object_mut).ok_or("bad result")?;
        inner.remove("value").ok_or("no value")
    })();
    wipe_value(&mut r);
    out
}

/// The bridge's view of the pairing: Apple's state name, and whether the helper said hello.
#[derive(Debug, PartialEq)]
pub struct Info {
    pub state: Option<String>,
    pub hello: bool,
    /// The hello said the helper can open the Passwords app's New Password sheet (a literal true).
    pub strong: bool,
    /// The hello said canFillOneTimeCodes (a literal true): cmd 16 and 17 may be sent (Phase 6 step 4).
    pub codes: bool,
}

/// `{state: string|null, port: bool, hello: bool, strong: bool, codes: bool, busy: bool}`, nothing else.
pub fn parse_info(v: &Value) -> Result<Info, &'static str> {
    let o = v.as_object().filter(|o| exactly(o, &["state", "port", "hello", "strong", "codes", "busy"])).ok_or("bad info")?;
    let state = match &o["state"] {
        Value::Null => None,
        Value::String(s) if s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric()) => Some(s.clone()),
        _ => return Err("bad info"),
    };
    if !o["port"].is_boolean() || !o["busy"].is_boolean() {
        return Err("bad info");
    }
    Ok(Info { state, hello: o["hello"].as_bool().ok_or("bad info")?, strong: o["strong"].as_bool().ok_or("bad info")?, codes: o["codes"].as_bool().ok_or("bad info")? })
}

/// Why the bridge said no: one of its own short words (lowercase letters and spaces).
#[derive(Debug, PartialEq)]
pub struct Refused(pub String);

/// `{ok: false, error: <word>}` gives Ok(Err(word)); `{ok: true, <key>: ..}` gives the value of `key`
/// (or Null when `key` is empty and the object is just `{ok: true}`). Anything else is refused.
fn ok_or_word(v: Value, key: &str) -> Result<Result<Value, Refused>, &'static str> {
    let Value::Object(mut o) = v else { return Err("bad reply shape") };
    match o.get("ok") {
        Some(Value::Bool(false)) if exactly(&o, &["ok", "error"]) => match o.remove("error") {
            Some(Value::String(w)) if !w.is_empty() && w.len() <= 40 && w.bytes().all(|b| b.is_ascii_lowercase() || b == b' ') => Ok(Err(Refused(w))),
            _ => Err("bad reply shape"),
        },
        Some(Value::Bool(true)) if key.is_empty() && exactly(&o, &["ok"]) => Ok(Ok(Value::Null)),
        Some(Value::Bool(true)) if !key.is_empty() && exactly(&o, &["ok", key]) => Ok(Ok(o.remove(key).unwrap_or(Value::Null))),
        _ => {
            wipe_value(&mut Value::Object(o));
            Err("bad reply shape")
        }
    }
}

/// A step with no value (challenge, pin): `{ok: true}` or a refusal.
pub fn parse_step(v: Value) -> Result<Result<(), Refused>, &'static str> {
    Ok(ok_or_word(v, "")?.map(|_| ()))
}

/// `{ok: true, names: [string, ..], auth: bool}`: at most 50 names of at most 512 bytes each.
/// `auth` must be there and a boolean (the bridge always sends one).
pub fn parse_names(mut v: Value) -> Result<Result<(Vec<String>, bool), Refused>, &'static str> {
    let auth = match v.as_object_mut().filter(|o| o.get("ok") == Some(&Value::Bool(true))).map(|o| o.remove("auth")) {
        Some(Some(Value::Bool(b))) => b,
        Some(_) => {
            wipe_value(&mut v);
            return Err("bad names");
        }
        None => false, // not ok: true; ok_or_word gives the refusal or the error
    };
    let names = match ok_or_word(v, "names")? {
        Err(w) => return Ok(Err(w)),
        Ok(Value::Array(a)) => a,
        Ok(mut other) => {
            wipe_value(&mut other);
            return Err("bad names");
        }
    };
    let mut out = Vec::with_capacity(names.len().min(MAX_NAMES));
    let mut bad = names.len() > MAX_NAMES;
    for n in names {
        match n {
            Value::String(s) if !bad && s.len() <= MAX_NAME => out.push(s),
            mut other => {
                bad = true;
                wipe_value(&mut other);
            }
        }
    }
    if bad {
        out.iter_mut().for_each(wipe_string);
        return Err("bad names");
    }
    Ok(Ok((out, auth)))
}

/// `{ok: true, password: string}` with 1 to 4096 bytes.
pub fn parse_password(v: Value) -> Result<Result<Secret, Refused>, &'static str> {
    match ok_or_word(v, "password")? {
        Err(w) => Ok(Err(w)),
        Ok(Value::String(s)) if !s.is_empty() && s.len() <= MAX_SECRET => Ok(Ok(Secret(s))),
        Ok(mut other) => {
            wipe_value(&mut other);
            Err("bad password")
        }
    }
}

/// A verification code as Iron fills it: 4 to 10 ASCII digits, nothing else (Phase 6 step 4).
pub fn code_ok(c: &str) -> bool {
    (4..=10).contains(&c.len()) && c.bytes().all(|b| b.is_ascii_digit())
}

/// `{ok: true, code: <4 to 10 ASCII digits>}`, as a Secret. Any other code is a bad reply.
pub fn parse_code(v: Value) -> Result<Result<Secret, Refused>, &'static str> {
    match ok_or_word(v, "code")? {
        Err(w) => Ok(Err(w)),
        Ok(Value::String(s)) if code_ok(&s) => Ok(Ok(Secret(s))),
        Ok(mut other) => {
            wipe_value(&mut other);
            Err("bad code")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_https_only_exact_host_and_port() {
        let o = |s: &str| origin(s).map(|o| o.as_str().to_string());
        assert_eq!(o("https://example.com/login?x=1#y").as_deref(), Ok("https://example.com"));
        assert_eq!(o("https://Example.COM/").as_deref(), Ok("https://example.com"));
        assert_eq!(o("https://example.com:443/").as_deref(), Ok("https://example.com"));
        assert_eq!(o("https://example.com:8443/").as_deref(), Ok("https://example.com:8443"));
        assert_eq!(o("https://login.example.com").as_deref(), Ok("https://login.example.com"));
        assert_ne!(o("https://www.example.com"), o("https://example.com"));
        assert_ne!(o("https://example.com:8443"), o("https://example.com"));
        for bad in ["http://example.com/", "ftp://example.com/", "file:///etc/passwd", "data:text/html,x", "javascript:alert(1)", "about:blank", "wss://example.com/", "example.com", "", "https://"] {
            assert_eq!(origin(bad), Err(NOT_HTTPS), "{bad}");
        }
    }

    #[test]
    fn origin_punycode_trailing_dot_userinfo_and_odd_hosts() {
        // The parser turns a Unicode name into punycode; that form is what is asked for and shown.
        assert_eq!(origin("https://bücher.example/").unwrap().as_str(), "https://xn--bcher-kva.example");
        assert_eq!(origin("https://xn--bcher-kva.example/").unwrap().as_str(), "https://xn--bcher-kva.example");
        // A Cyrillic "a" in paypal is a different, punycode host, never paypal.com.
        assert_ne!(origin("https://p\u{430}ypal.com/").unwrap().as_str(), "https://paypal.com");
        for bad in [
            "https://example.com./",
            "https://example.com.:443/",
            "https://user@example.com/",
            "https://user:pw@example.com/",
            "https://:pw@example.com/",
            "https://example.com@evil.example/",
            "https://[::1]/",
            "https://a_b.example/",
            "https://-a.example/",
            "https://a-.example/",
            "https://exa%00mple.com/",
            "https://example..com/",
        ] {
            assert_eq!(origin(bad), Err(NOT_HTTPS), "{bad}");
        }
        let long = format!("https://{}.example/", "a".repeat(64));
        assert_eq!(origin(&long), Err(NOT_HTTPS));
        let huge = format!("https://example.com/{}", "a".repeat(MAX_URL));
        assert_eq!(origin(&huge), Err(NOT_HTTPS));
    }

    #[test]
    fn code_is_six_ascii_digits_only() {
        assert_eq!(code("012345").unwrap().as_str(), "012345");
        for bad in ["", "12345", "1234567", "12345a", " 123456", "123456 ", "123 456", "١٢٣٤٥٦", "１２３４５６", "12345\n", "-12345", "+12345", "12.345"] {
            assert!(code(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn wipes_overwrite_in_place() {
        let mut s = String::from("hunter22");
        let p = s.as_ptr();
        wipe_string(&mut s);
        assert!(s.is_empty());
        // The same allocation, still owned by `s`: every byte is now zero.
        assert_eq!(unsafe { std::slice::from_raw_parts(p, 8) }, &[0u8; 8]);
        let mut v = json!({"a": ["x", {"b": "secret"}], "n": 1});
        wipe_value(&mut v);
        assert_eq!(v, json!({"a": ["", {"b": ""}], "n": 1}));
        assert_eq!(format!("{:?}", Secret("pw".into())), "Secret(..)");
    }

    #[test]
    fn frame_has_one_trailing_nul_and_the_session() {
        let b = frame(7, "Runtime.evaluate", json!({"expression": "0"}), Some("S1"));
        assert_eq!(b.last(), Some(&0));
        assert_eq!(b.iter().filter(|&&x| x == 0).count(), 1);
        let v: Value = serde_json::from_slice(&b[..b.len() - 1]).unwrap();
        assert_eq!(v, json!({"id": 7, "method": "Runtime.evaluate", "params": {"expression": "0"}, "sessionId": "S1"}));
        let b = frame(8, "Browser.getVersion", json!({}), None);
        let v: Value = serde_json::from_slice(&b[..b.len() - 1]).unwrap();
        assert!(v.get("sessionId").is_none());
    }

    #[test]
    fn parse_frame_takes_replies_and_events() {
        assert_eq!(parse_frame(br#"{"id":3,"result":{"a":1}}"#), Ok(Frame::Reply { id: 3, result: Ok(json!({"a": 1})) }));
        assert_eq!(parse_frame(br#"{"id":3,"result":{},"sessionId":"S"}"#), Ok(Frame::Reply { id: 3, result: Ok(json!({})) }));
        assert_eq!(parse_frame(br#"{"id":4,"error":{"code":-32000,"message":"x"}}"#), Ok(Frame::Reply { id: 4, result: Err(-32000) }));
        assert_eq!(parse_frame(br#"{"method":"Target.targetCreated","params":{}}"#), Ok(Frame::Event));
    }

    #[test]
    fn parse_frame_refuses_malformed_wrong_types_and_big() {
        for bad in [
            &b"not json"[..],
            b"",
            b"[1,2]",
            b"\"x\"",
            b"null",
            br#"{"id":"3","result":{}}"#,
            br#"{"id":-1,"result":{}}"#,
            br#"{"id":1.5,"result":{}}"#,
            br#"{"id":3}"#,
            br#"{"id":3,"result":{},"error":{}}"#,
            br#"{"id":3,"result":[1]}"#,
            br#"{"id":3,"result":"x"}"#,
            br#"{"id":3,"error":"x"}"#,
            br#"{"id":3,"result":{},"extra":1}"#,
            br#"{"id":3,"result":{},"sessionId":5}"#,
            br#"{"params":{}}"#,
            br#"{"method":5}"#,
            br#"{"method":"x","other":1}"#,
        ] {
            assert!(parse_frame(bad).is_err(), "{}", String::from_utf8_lossy(bad));
        }
        let mut big = br#"{"id":1,"result":{"v":""#.to_vec();
        big.extend(std::iter::repeat_n(b'a', MAX_MSG));
        big.extend(br#""}}"#);
        assert_eq!(parse_frame(&big), Err("message over 1 MB"));
        // Just under the cap is read.
        let mut ok = br#"{"id":1,"result":{"v":""#.to_vec();
        ok.extend(std::iter::repeat_n(b'a', MAX_MSG - 30));
        ok.extend(br#""}}"#);
        assert!(ok.len() <= MAX_MSG);
        assert!(matches!(parse_frame(&ok), Ok(Frame::Reply { id: 1, .. })));
    }

    #[test]
    fn bridge_value_and_info() {
        assert_eq!(bridge_value(json!({"result": {"type": "string", "value": "ok"}})), Ok(json!("ok")));
        assert_eq!(bridge_value(json!({"result": {"type": "object"}, "exceptionDetails": {"text": "pw"}})), Err("the bridge threw"));
        assert!(bridge_value(json!({"result": {"type": "undefined"}})).is_err());
        assert!(bridge_value(json!([])).is_err());
        let i = parse_info(&json!({"state": "SessionKeySet", "port": true, "hello": true, "strong": true, "codes": true, "busy": false})).unwrap();
        assert_eq!(i, Info { state: Some("SessionKeySet".into()), hello: true, strong: true, codes: true });
        assert_eq!(parse_info(&json!({"state": null, "port": false, "hello": false, "strong": false, "codes": false, "busy": false})).unwrap().state, None);
        for bad in [
            json!({"state": "x", "port": true, "hello": true}),
            json!({"state": "x", "port": true, "hello": true, "busy": false, "more": 1}),
            json!({"state": 1, "port": true, "hello": true, "busy": false}),
            json!({"state": "a b", "port": true, "hello": true, "busy": false}),
            json!({"state": "x", "port": "yes", "hello": true, "busy": false}),
            json!({"state": "x", "port": true, "hello": 1, "busy": false}),
            json!({"state": "x", "port": true, "hello": true, "strong": 1, "busy": false}),
            json!({"state": "x", "port": true, "hello": true, "strong": true, "busy": false}),
            json!({"state": "x", "port": true, "hello": true, "strong": true, "codes": "true", "busy": false}),
            json!("SessionKeySet"),
        ] {
            assert!(parse_info(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn names_and_password_shapes() {
        assert_eq!(parse_names(json!({"ok": true, "names": ["a", "b"], "auth": false})), Ok(Ok((vec!["a".into(), "b".into()], false))));
        assert_eq!(parse_names(json!({"ok": true, "names": [], "auth": true})), Ok(Ok((vec![], true))));
        assert_eq!(parse_names(json!({"ok": false, "error": "unpaired"})), Ok(Err(Refused("unpaired".into()))));
        let fifty: Vec<String> = (0..MAX_NAMES).map(|i| format!("u{i}")).collect();
        assert_eq!(parse_names(json!({"ok": true, "names": fifty, "auth": false})).unwrap().unwrap().0.len(), MAX_NAMES);
        let many: Vec<String> = (0..=MAX_NAMES).map(|i| format!("u{i}")).collect();
        for bad in [
            json!({"ok": true, "names": ["a"]}),
            json!({"ok": true, "names": ["a"], "auth": "true"}),
            json!({"ok": true, "names": ["a"], "auth": 1}),
            json!({"ok": true, "names": ["a"], "auth": null}),
            json!({"ok": false, "error": "busy", "auth": true}),
            json!({"ok": true, "names": many, "auth": false}),
            json!({"ok": true, "names": ["a".repeat(MAX_NAME + 1)], "auth": false}),
            json!({"ok": true, "names": [1], "auth": false}),
            json!({"ok": true, "names": [null], "auth": false}),
            json!({"ok": true, "names": "a", "auth": false}),
            json!({"ok": true, "auth": false}),
            json!({"ok": true, "names": [], "auth": false, "passwords": ["x"]}),
            json!({"ok": "true", "names": []}),
            json!({"ok": false, "error": "Unpaired"}),
            json!({"ok": false, "error": "a\u{202E}b"}),
            json!({"ok": false, "error": ""}),
            json!({"ok": false, "error": "x".repeat(41)}),
            json!({"ok": false}),
            json!({"ok": false, "error": "busy", "names": []}),
            json!(["a"]),
        ] {
            assert!(parse_names(bad.clone()).is_err(), "{bad}");
        }
        assert_eq!(parse_password(json!({"ok": true, "password": "pw"})).unwrap().unwrap().expose(), "pw");
        assert_eq!(parse_password(json!({"ok": false, "error": "no login"})).unwrap().unwrap_err(), Refused("no login".into()));
        assert_eq!(parse_password(json!({"ok": true, "password": "x".repeat(MAX_SECRET)})).unwrap().unwrap().expose().len(), MAX_SECRET);
        for bad in [
            json!({"ok": true, "password": ""}),
            json!({"ok": true, "password": "x".repeat(MAX_SECRET + 1)}),
            json!({"ok": true, "password": 5}),
            json!({"ok": true, "password": ["pw"]}),
            json!({"ok": true, "password": "pw", "username": "u"}),
            json!({"ok": true}),
        ] {
            assert!(parse_password(bad.clone()).is_err(), "{bad}");
        }
        for good in ["0000", "123456", "0123456789"] {
            assert_eq!(parse_code(json!({"ok": true, "code": good})).unwrap().unwrap().expose(), good);
        }
        assert_eq!(parse_code(json!({"ok": false, "error": "no code"})).unwrap().unwrap_err(), Refused("no code".into()));
        // Not digits, too short or long, non-ASCII digits, spaces, not a string, extra keys.
        for bad in [json!("123"), json!("12345678901"), json!("12a456"), json!("12 456"), json!("١٢٣٤٥٦"), json!("123456\n"), json!(""), json!(123456), json!(null), json!(["123456"])] {
            assert!(parse_code(json!({"ok": true, "code": bad})).is_err(), "{bad}");
        }
        assert!(parse_code(json!({"ok": true, "code": "123456", "username": "u"})).is_err());
        assert!(parse_code(json!({"ok": true})).is_err());
        assert_eq!(parse_step(json!({"ok": true})), Ok(Ok(())));
        assert_eq!(parse_step(json!({"ok": false, "error": "bad code"})), Ok(Err(Refused("bad code".into()))));
        assert!(parse_step(json!({"ok": true, "x": 1})).is_err());
    }
}
