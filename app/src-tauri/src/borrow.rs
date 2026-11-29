// Borrowed sign-ins (Phase 4 step 3): which host, which of Ali's cookies, and which sites never.
// Portable and pure, so every rule is tested without a page. The live grants are stores in
// hidden.rs (one per owner and host); the copy itself is mac/cookies.rs (`copy_host`).
//
// The unit is the exact host Ali approves, as the URL parser gives it (lower case, an IDN as
// punycode). Iron copies only the cookies WebKit would send to that host: host-only cookies whose
// domain is exactly the host, and domain cookies on the host or on a parent of it that is not a
// public suffix. A sibling (mail.example.com after www.example.com) needs its own approval.
// Partitioned cookies are skipped. The cookie objects themselves are never rebuilt: `pick` hands
// back the very items it was given, so every attribute (path, Secure, HttpOnly, SameSite, expiry)
// stays as it was.
use std::net::Ipv4Addr;
use std::time::Duration;
use tauri::Url;

/// How long a borrow lasts.
pub const HOURS: u64 = 24;
pub const LIFE: Duration = Duration::from_secs(HOURS * 60 * 60);
/// More cookies than this for one host: refused whole.
pub const MAX_COOKIES: usize = 300;
/// The whole copy (rule list, read, every set, the read back) must finish in this long. Spike 10
/// saw one setCookie on a new store take 13 s.
pub const COPY_TIMEOUT: Duration = Duration::from_secs(20);

/// An outside call whose connection Iron cannot watch (it never lends then).
pub const NO_CONN: &str = "Iron cannot lend a sign-in over this connection.";
pub const NO_COPY: &str = "Iron could not copy the sign-in.";
pub const REFUSED: &str = "Iron does not lend sign-ins for this site.";
pub const HTTPS_ONLY: &str = "Iron lends sign-ins only for https pages.";
pub const BAD_HOST: &str = "Iron lends sign-ins only for a site name or an IPv4 address.";
pub const BUSY: &str = "Iron is already copying a sign-in for this site.";

/// A convenience list, not a boundary: sign-in hubs and password managers. Exact match on the
/// registrable domain (punycode). Every other borrow rests on Ali's click, which every borrow needs.
const REFUSED_SITES: [&str; 11] = ["google.com", "outlook.com", "live.com", "icloud.com", "apple.com", "yahoo.com", "proton.me", "1password.com", "bitwarden.com", "lastpass.com", "paypal.com"];

/// The scheme a borrowed page may use: https. The selftest build also lends the two loopback fixture
/// hosts over http (its fixture has no TLS); a normal build never does.
pub fn scheme_for(host: &str) -> &'static str {
    #[cfg(feature = "selftest")]
    if host == "127.0.0.1" || host == "localhost" {
        return "http";
    }
    let _ = host;
    "https"
}

/// The host a borrow for `url` is for, or why Iron will not lend one there. Only names made of
/// a to z, 0 to 9, dots and hyphens (punycode covers every IDN) and IPv4 addresses; never IPv6, a
/// trailing dot or an empty label.
pub fn host_for(url: &Url) -> Result<String, &'static str> {
    let host = url.host_str().unwrap_or("").to_string();
    let plain = !host.is_empty() && host.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-');
    if !plain || host.starts_with('.') || host.ends_with('.') || host.contains("..") {
        return Err(BAD_HOST);
    }
    if url.scheme() != scheme_for(&host) {
        return Err(HTTPS_ONLY);
    }
    if refused(&host) {
        return Err(REFUSED);
    }
    Ok(host)
}

/// Is `host` on the refused list (its registrable domain is listed)?
pub fn refused(host: &str) -> bool {
    psl::domain_str(host).is_some_and(|d| REFUSED_SITES.contains(&d))
}

/// Is `u` an address a borrowed page for `host` may load: its scheme and exactly its host (any port)?
pub fn same_host(u: &Url, host: &str) -> bool {
    u.scheme() == scheme_for(host) && u.host_str() == Some(host)
}

/// What `wanted` needs to know about one cookie.
pub struct Meta {
    /// The cookie's domain as WebKit keeps it: a leading dot for a domain cookie, none for host-only.
    pub domain: String,
    /// A partitioned (CHIPS) cookie, or one Iron cannot tell is not.
    pub partitioned: bool,
}

/// Would WebKit send this cookie to `host`? Host-only: the domain is exactly the host. Domain cookie
/// (`.d`): d is the host or a parent of it, and d is not a public suffix. An IP host has no parents.
/// The path never drops a cookie: every path on the host is the host's.
pub fn wanted(host: &str, c: &Meta) -> bool {
    if c.partitioned {
        return false;
    }
    let d = c.domain.to_ascii_lowercase();
    match d.strip_prefix('.') {
        None => d == host,
        Some(parent) => {
            let under = parent == host || (host.parse::<Ipv4Addr>().is_err() && host.strip_suffix(parent).is_some_and(|rest| rest.ends_with('.') && rest.len() > 1));
            !parent.is_empty() && under && !public_suffix(parent)
        }
    }
}

/// A public suffix (com, co.uk, github.io) or a name psl cannot place (it then counts as one).
fn public_suffix(d: &str) -> bool {
    psl::suffix_str(d).is_none_or(|s| s == d)
}

#[derive(Debug, PartialEq)]
pub enum Pick {
    /// No cookie for this host.
    Nothing,
    /// More than MAX_COOKIES: refused whole, nothing copied.
    TooMany,
}

/// The cookies WebKit would send to `host`, the very items given, in their order. All or nothing:
/// more than `cap` is refused whole.
pub fn pick<T>(host: &str, all: Vec<T>, cap: usize, meta: impl Fn(&T) -> Meta) -> Result<Vec<T>, Pick> {
    let kept: Vec<T> = all.into_iter().filter(|c| wanted(host, &meta(c))).collect();
    match kept.len() {
        0 => Err(Pick::Nothing),
        n if n > cap => Err(Pick::TooMany),
        _ => Ok(kept),
    }
}

/// The content rule list that holds a borrowed page to its host: block every load, then let through
/// only loads (and WebSockets) to exactly this host, on the borrow's scheme, with or without a port,
/// then the path. Spike 10 (j): on_navigation alone misses images, scripts, fetch, XHR, beacons and
/// WebSockets; this list stopped all 8 kinds. The host must be followed by `:digits/` or `/`, so a
/// user name that looks like the host (`https://host:x@other/`) is not let through. `host` comes from
/// `host_for`, so the only regex character in it is the dot.
pub fn one_host_rules(host: &str) -> String {
    let h = host.replace('.', "\\.");
    let (s, ws) = if scheme_for(host) == "https" { ("https", "wss") } else { ("http", "ws") };
    #[cfg(feature = "selftest")]
    let tail = if OLD_RULES.load(std::sync::atomic::Ordering::SeqCst) { "[:/]" } else { "(:[0-9]+)?/" };
    #[cfg(not(feature = "selftest"))]
    let tail = "(:[0-9]+)?/";
    serde_json::json!([
        {"trigger": {"url-filter": ".*"}, "action": {"type": "block"}},
        {"trigger": {"url-filter": format!("^{s}://{h}{tail}")}, "action": {"type": "ignore-previous-rules"}},
        {"trigger": {"url-filter": format!("^{ws}://{h}{tail}")}, "action": {"type": "ignore-previous-rules"}},
    ])
    .to_string()
}

/// Selftest only: build the list with the first version's `[:/]` after the host (which a user name
/// like the host got through), so the selftest shows its probe sees that hole.
#[cfg(feature = "selftest")]
pub static OLD_RULES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
mod tests {
    use super::*;

    /// A cookie as a test sees it: every attribute, so "unchanged" can be checked.
    #[derive(Clone, Debug, PartialEq)]
    struct C {
        domain: &'static str,
        name: &'static str,
        path: &'static str,
        secure: bool,
        http_only: bool,
        same_site: &'static str,
        partitioned: bool,
    }

    fn c(domain: &'static str, name: &'static str) -> C {
        C { domain, name, path: "/", secure: false, http_only: false, same_site: "", partitioned: false }
    }

    fn meta(x: &C) -> Meta {
        Meta { domain: x.domain.into(), partitioned: x.partitioned }
    }

    fn keeps(host: &str, x: &C) -> bool {
        wanted(host, &meta(x))
    }

    const WWW: &str = "www.example.com";

    #[test]
    fn host_only_cookies_need_the_exact_host() {
        assert!(keeps(WWW, &c("www.example.com", "a")), "its own host-only cookie");
        assert!(!keeps(WWW, &c("example.com", "a")), "the parent's host-only cookie is not sent to www");
        assert!(!keeps(WWW, &c("mail.example.com", "a")), "a sibling's host-only cookie");
        assert!(!keeps(WWW, &c("a.www.example.com", "a")), "a child's host-only cookie");
        assert!(keeps(WWW, &c("WWW.Example.COM", "a")), "WebKit's case does not matter");
    }

    #[test]
    fn domain_cookies_on_the_host_or_a_real_parent() {
        assert!(keeps(WWW, &c(".example.com", "a")), "a domain cookie on the registrable parent");
        assert!(keeps(WWW, &c(".www.example.com", "a")), "a domain cookie on the host itself");
        assert!(!keeps(WWW, &c(".mail.example.com", "a")), "a sibling's domain cookie");
        assert!(!keeps(WWW, &c(".a.www.example.com", "a")), "a child's domain cookie");
        assert!(keeps("a.b.example.co.uk", &c(".b.example.co.uk", "a")), "a middle parent");
        assert!(keeps("a.b.example.co.uk", &c(".example.co.uk", "a")), "the registrable parent under co.uk");
    }

    #[test]
    fn public_suffixes_never_count() {
        assert!(!keeps(WWW, &c(".com", "a")));
        assert!(!keeps("shop.example.co.uk", &c(".co.uk", "a")));
        assert!(!keeps("shop.example.co.uk", &c(".uk", "a")));
        assert!(!keeps("me.github.io", &c(".github.io", "a")), "github.io is a public suffix (private section)");
        assert!(keeps("me.github.io", &c("me.github.io", "a")));
        assert!(!keeps("box.test", &c(".test", "a")), "a name psl cannot place counts as a suffix");
        assert!(!keeps(WWW, &c(".", "a")));
        assert!(!keeps(WWW, &c("", "a")));
    }

    #[test]
    fn lookalikes_are_not_parents() {
        assert!(!keeps("evil-example.com", &c(".example.com", "a")), "a hyphen is not a dot");
        assert!(!keeps("example.com.evil.com", &c(".example.com", "a")), "a prefix is not a parent");
        assert!(!keeps("example.com.evil.com", &c("example.com", "a")));
        assert!(!keeps("www.example.com", &c(".evil.com", "a")));
        assert!(!keeps("xexample.com", &c(".example.com", "a")));
    }

    #[test]
    fn an_ip_host_has_no_parents() {
        assert!(keeps("127.0.0.1", &c("127.0.0.1", "a")));
        assert!(!keeps("127.0.0.1", &c(".0.0.1", "a")), "the end of an address is not a parent");
        assert!(!keeps("127.0.0.1", &c("localhost", "a")));
        assert!(!keeps("localhost", &c("127.0.0.1", "a")));
    }

    #[test]
    fn partitioned_cookies_are_skipped() {
        let mut p = c("www.example.com", "a");
        p.partitioned = true;
        assert!(!keeps(WWW, &p));
        let mut d = c(".example.com", "a");
        d.partitioned = true;
        assert!(!keeps(WWW, &d));
    }

    #[test]
    fn pick_hands_back_the_same_cookies_unchanged() {
        let mut deep = c("www.example.com", "deep");
        (deep.path, deep.secure, deep.http_only, deep.same_site) = ("/account/settings", true, true, "strict");
        let mut dom = c(".example.com", "dom");
        (dom.secure, dom.same_site) = (true, "lax");
        let all = vec![c("mail.example.com", "sib"), deep.clone(), c(".co.uk", "x"), dom.clone(), c(".mail.example.com", "sib2")];
        let got = pick(WWW, all, MAX_COOKIES, meta).unwrap();
        assert_eq!(got, vec![deep, dom], "kept in order, every attribute as it was (a deep path and Secure too)");
    }

    #[test]
    fn the_cap_refuses_the_whole_copy() {
        let many = |n: usize| (0..n).map(|_| c("www.example.com", "a")).collect::<Vec<_>>();
        assert_eq!(pick(WWW, many(300), MAX_COOKIES, meta).map(|v| v.len()), Ok(300));
        assert_eq!(pick(WWW, many(301), MAX_COOKIES, meta), Err(Pick::TooMany), "301 matches: none copied");
        // Cookies for other hosts do not count toward the cap.
        let mut mixed = many(300);
        mixed.extend((0..50).map(|_| c("mail.example.com", "b")));
        assert_eq!(pick(WWW, mixed, MAX_COOKIES, meta).map(|v| v.len()), Ok(300));
        assert_eq!(pick(WWW, vec![c("mail.example.com", "b")], MAX_COOKIES, meta), Err(Pick::Nothing));
        assert_eq!(pick(WWW, Vec::<C>::new(), MAX_COOKIES, meta), Err(Pick::Nothing));
    }

    #[test]
    fn the_host_is_the_exact_parsed_host() {
        let h = |s: &str| host_for(&Url::parse(s).unwrap());
        assert_eq!(h("https://WWW.Example.com:8443/x?y"), Ok("www.example.com".into()));
        assert_eq!(h("https://bücher.example/"), Ok("xn--bcher-kva.example".into()), "an IDN is lent as punycode");
        assert_eq!(h("https://[::1]/"), Err(BAD_HOST));
        assert_eq!(h("https://example.com./"), Err(BAD_HOST));
        assert_eq!(h("https://93.184.216.34/"), Ok("93.184.216.34".into()));
        #[cfg(not(feature = "selftest"))]
        assert_eq!(h("http://127.0.0.1:8080/"), Err(HTTPS_ONLY), "a normal build lends https only");
        assert_eq!(h("http://www.example.com/"), Err(HTTPS_ONLY));
    }

    #[test]
    fn the_refused_list_is_exact_on_the_registrable_domain() {
        let h = |s: &str| host_for(&Url::parse(s).unwrap());
        assert_eq!(h("https://google.com/"), Err(REFUSED));
        assert_eq!(h("https://mail.google.com/"), Err(REFUSED), "a subdomain of a listed domain");
        assert_eq!(h("https://accounts.google.com/"), Err(REFUSED));
        assert_eq!(h("https://www.paypal.com/"), Err(REFUSED));
        assert_eq!(h("https://google.com.evil.com/"), Ok("google.com.evil.com".into()), "a lookalike is not listed");
        assert_eq!(h("https://googIe.com/"), Ok("googie.com".into()), "a capital I becomes i, not l: not listed");
        assert_eq!(h("https://xn--ggle-0nda.com/"), Ok("xn--ggle-0nda.com".into()), "a punycode lookalike is not listed");
        assert!(!refused("google.co.uk"), "exact domains only");
        assert!(!refused("github.com"));
    }

    #[test]
    fn the_rule_list_lets_only_the_host_through() {
        let r: serde_json::Value = serde_json::from_str(&one_host_rules("www.example.com")).unwrap();
        assert_eq!(r[0]["trigger"]["url-filter"], ".*");
        assert_eq!(r[0]["action"]["type"], "block");
        assert_eq!(r[1]["trigger"]["url-filter"], "^https://www\\.example\\.com(:[0-9]+)?/");
        assert_eq!(r[2]["trigger"]["url-filter"], "^wss://www\\.example\\.com(:[0-9]+)?/");
        assert_eq!(r[1]["action"]["type"], "ignore-previous-rules");
        assert_eq!(r.as_array().map(Vec::len), Some(3));
    }

    #[test]
    fn same_host_is_exact() {
        let u = |s: &str| Url::parse(s).unwrap();
        assert!(same_host(&u("https://www.example.com:444/a"), WWW));
        assert!(!same_host(&u("https://mail.example.com/"), WWW));
        assert!(!same_host(&u("http://www.example.com/"), WWW), "another scheme");
        assert!(!same_host(&u("https://www.example.com.evil.com/"), WWW));
        assert!(!same_host(&u("about:blank"), WWW));
    }
}
