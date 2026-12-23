// Web origins for Claude's tools, and the lock that makes Stop final. Iron no longer keeps any
// per-site Claude permission (Ali, 23/12/26: no approvals, no site list). Old `agent` rows in the
// `permissions` table are left as they are and never read.
// The key is the origin: scheme://host:port, the port always written out.
use std::sync::Mutex;
use tauri::Url;

/// Scheme, host and port of a web address, or None if it is not http or https with a host. One
/// trailing dot stays: `example.com.` is its own origin, never the same as `example.com` (fail closed).
fn parts(url: &Url) -> Option<(&str, String, u16)> {
    let scheme = url.scheme();
    if !matches!(scheme, "http" | "https") {
        return None;
    }
    let host = url.host_str()?.to_string();
    if host.is_empty() {
        return None;
    }
    Some((scheme, host, url.port_or_known_default()?))
}

/// Does the host end in a dot (`example.com.`)? Iron never opens such a host for Claude.
pub fn trailing_dot(url: &Url) -> bool {
    url.domain().is_some_and(|d| d.ends_with('.'))
}

/// The key of a web address: scheme://host:port, the port always written out.
pub fn origin_key(url: &Url) -> Option<String> {
    parts(url).map(|(scheme, host, port)| format!("{scheme}://{host}:{port}"))
}

/// The same origin as people read it: the port only when it is not the scheme's own. Never cut.
pub fn display_origin(url: &Url) -> Option<String> {
    let (scheme, host, port) = parts(url)?;
    let default = if scheme == "https" { 443 } else { 80 };
    Some(if port == default { format!("{scheme}://{host}") } else { format!("{scheme}://{host}:{port}") })
}

static SESSION: Mutex<()> = Mutex::new(());

/// Run `f` (a change of the Stop mark: agent.rs; a hidden store retire: hidden.rs) under one lock,
/// so a step that checks the Stop mark under it is final. Quick and memory only; holders of this
/// lock never block on anything slow.
pub fn under_session<T>(f: impl FnOnce() -> T) -> T {
    let _g = SESSION.lock().unwrap_or_else(|e| e.into_inner());
    f()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    // Tests that Stop the agent run one at a time (agent.rs's Stop test).
    pub(crate) static SERIAL: Mutex<()> = Mutex::new(());

    fn key(s: &str) -> Option<String> {
        origin_key(&Url::parse(s).unwrap())
    }

    #[test]
    fn origin_keys() {
        assert_eq!(key("https://Example.COM/a?b#c").as_deref(), Some("https://example.com:443"));
        assert_eq!(key("http://example.com/").as_deref(), Some("http://example.com:80"));
        assert_eq!(key("https://example.com:8443/x").as_deref(), Some("https://example.com:8443"));
        assert_eq!(key("https://user:pw@example.com/").as_deref(), Some("https://example.com:443"), "no user info in the key");
        assert_eq!(key("http://127.0.0.1:9/").as_deref(), Some("http://127.0.0.1:9"));
        assert_eq!(key("http://[::1]:8080/").as_deref(), Some("http://[::1]:8080"));
        assert_eq!(key("https://bücher.de/").as_deref(), Some("https://xn--bcher-kva.de:443"), "punycode, so look-alikes show");
        assert_ne!(key("https://example.com/"), key("http://example.com/"), "scheme is part of the key");
        assert_eq!(key("https://example.com./x").as_deref(), Some("https://example.com.:443"), "the exact host is the key");
        assert_ne!(key("https://example.com./x"), key("https://example.com/"), "a trailing dot is another origin");
        assert!(trailing_dot(&Url::parse("https://example.com./").unwrap()));
        assert!(!trailing_dot(&Url::parse("https://example.com/").unwrap()) && !trailing_dot(&Url::parse("http://127.0.0.1./").unwrap()));
        assert_eq!(key("http://127.0.0.1./").as_deref(), Some("http://127.0.0.1:80"), "the URL parser already makes this an IP");
        let shown = |s: &str| display_origin(&Url::parse(s).unwrap());
        assert_eq!(shown("https://Example.com.:443/a").as_deref(), Some("https://example.com."));
        assert_eq!(shown("https://example.com:8443/").as_deref(), Some("https://example.com:8443"));
        assert_eq!(shown("http://[::1]:80/").as_deref(), Some("http://[::1]"));
        assert_ne!(key("https://example.com/"), key("https://www.example.com/"), "subdomains are separate");
        for bad in ["file:///etc/passwd", "data:text/html,hi", "about:blank", "tauri://localhost/", "javascript:alert(1)", "blob:https://example.com/1"] {
            assert_eq!(key(bad), None, "{bad}");
        }
    }
}
