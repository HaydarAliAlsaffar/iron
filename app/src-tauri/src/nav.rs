// Turns what the user typed into a URL to load. The address bar is untrusted input.
// Only http and https may load in a tab; anything else is refused.
use tauri::Url;

/// Longest input we accept. Real URLs and searches are far shorter.
pub const MAX_INPUT: usize = 4096;

const SEARCH: &str = "https://www.google.com/search";

// Hosts Tauri serves its own content and IPC on (Windows uses http://<name>.localhost).
// A tab must never load them, even over http.
const APP_HOSTS: [&str; 3] = ["tauri.localhost", "ipc.localhost", "asset.localhost"];

fn is_app_host(host: &str) -> bool {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    APP_HOSTS.iter().any(|a| h == *a || h.ends_with(&format!(".{a}")))
}

/// http or https with a host that is not one of the app's own hosts. The only URLs a
/// tab may be told to load. (tabs.rs also refuses the exact app origins.)
pub fn is_web_url(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https") && url.host_str().is_some_and(|h| !h.is_empty() && !is_app_host(h))
}

/// Address bar text to a URL: a web address, or a Google search for anything else.
pub fn parse_input(raw: &str) -> Result<Url, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("empty address".into());
    }
    if s.len() > MAX_INPUT {
        return Err("address too long".into());
    }
    if s.chars().any(char::is_whitespace) {
        return Ok(search(s));
    }
    if let Ok(url) = Url::parse(s) {
        if matches!(url.scheme(), "http" | "https") {
            return if is_web_url(&url) { Ok(url) } else { Err("address not allowed".into()) };
        }
        // "localhost:3000" and "example.com:8080/x" parse as a scheme. They are host:port.
        let rest = &s[url.scheme().len() + 1..];
        let is_port = rest.split('/').next().is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
        if !is_port {
            // "file://x" or "javascript://..." is a real URL we refuse. Without "://" it is
            // text with a colon (site:x, define:y, c++:z, even javascript:alert(1)), so search.
            return if s.contains("://") { Err(format!("scheme not allowed: {}", url.scheme())) } else { Ok(search(s)) };
        }
    }
    match Url::parse(&format!("https://{s}")) {
        Ok(url) if url.host_str().is_some_and(is_app_host) => Err("address not allowed".into()),
        Ok(url) if looks_like_host(&url) => Ok(local_http(url)),
        _ => Ok(search(s)),
    }
}

// Local and private addresses rarely have certificates, so a typed one gets http.
fn local_http(mut url: Url) -> Url {
    let host = url.host_str().unwrap_or("").trim_start_matches('[').trim_end_matches(']').to_string();
    let local = host == "localhost"
        || match host.parse::<std::net::IpAddr>() {
            Ok(std::net::IpAddr::V4(ip)) => ip.is_loopback() || ip.is_private(),
            Ok(std::net::IpAddr::V6(ip)) => ip.is_loopback(),
            Err(_) => false,
        };
    if local {
        let _ = url.set_scheme("http");
    }
    url
}

// A dotted name (example.com), localhost, or an IP address. A bare word is a search.
fn looks_like_host(url: &Url) -> bool {
    // domain() is None for IP addresses.
    match url.domain() {
        Some(d) => d == "localhost" || (d.contains('.') && !d.starts_with('.') && !d.ends_with('.')),
        None => url.host_str().is_some(),
    }
}

/// Is this one word plain search text (no address in it)? Used before anything is sent to a search engine.
/// A dot anywhere means "maybe an address" (example.com, example.com., .example.com, 1.5), so it is refused.
pub fn is_plain_search_word(w: &str) -> bool {
    !w.contains(['/', '\\', ':', '.']) && parse_input(w).is_ok_and(|u| u.as_str().starts_with(SEARCH))
}

/// The search page for a text (the encoding is the one `parse_input` uses).
pub fn search(q: &str) -> Url {
    let mut url = Url::parse(SEARCH).expect("static url");
    url.query_pairs_mut().append_pair("q", q);
    url
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(s: &str) -> String {
        parse_input(s).unwrap().to_string()
    }

    #[test]
    fn web_urls_pass_through() {
        assert_eq!(ok("https://example.com/a?b=c"), "https://example.com/a?b=c");
        assert_eq!(ok("http://example.com"), "http://example.com/");
        assert_eq!(ok("  https://example.com  "), "https://example.com/");
        assert_eq!(ok("https://localhost:8443/"), "https://localhost:8443/");
    }

    #[test]
    fn bare_hosts_get_https() {
        assert_eq!(ok("example.com"), "https://example.com/");
        assert_eq!(ok("example.com/path"), "https://example.com/path");
        assert_eq!(ok("example.com:8080/x"), "https://example.com:8080/x");
        assert_eq!(ok("8.8.8.8"), "https://8.8.8.8/");
        assert_eq!(ok("172.32.0.1"), "https://172.32.0.1/");
    }

    #[test]
    fn local_and_private_hosts_get_http() {
        assert_eq!(ok("localhost:3000"), "http://localhost:3000/");
        assert_eq!(ok("localhost"), "http://localhost/");
        assert_eq!(ok("127.0.0.1:8000"), "http://127.0.0.1:8000/");
        assert_eq!(ok("127.5.6.7"), "http://127.5.6.7/");
        assert_eq!(ok("[::1]:8080"), "http://[::1]:8080/");
        assert_eq!(ok("10.0.0.5"), "http://10.0.0.5/");
        assert_eq!(ok("172.16.0.1/admin"), "http://172.16.0.1/admin");
        assert_eq!(ok("172.31.255.255"), "http://172.31.255.255/");
        assert_eq!(ok("192.168.1.1"), "http://192.168.1.1/");
    }

    #[test]
    fn words_become_searches() {
        assert_eq!(ok("rust"), "https://www.google.com/search?q=rust");
        assert_eq!(ok("hello world"), "https://www.google.com/search?q=hello+world");
        assert_eq!(ok("a&b=c#d"), "https://www.google.com/search?q=a%26b%3Dc%23d");
        assert_eq!(ok("what is 1+1?"), "https://www.google.com/search?q=what+is+1%2B1%3F");
        assert_eq!(ok("javascript: alert(1)"), "https://www.google.com/search?q=javascript%3A+alert%281%29");
        assert_eq!(ok("مرحبا"), "https://www.google.com/search?q=%D9%85%D8%B1%D8%AD%D8%A8%D8%A7");
    }

    // Changed on purpose (review round 2): a scheme-looking word with no "://" is a search.
    #[test]
    fn search_operators_become_searches() {
        assert_eq!(ok("site:example.com"), "https://www.google.com/search?q=site%3Aexample.com");
        assert_eq!(ok("define:browser"), "https://www.google.com/search?q=define%3Abrowser");
        assert_eq!(ok("c++:x"), "https://www.google.com/search?q=c%2B%2B%3Ax");
        assert_eq!(ok("javascript:alert(1)"), "https://www.google.com/search?q=javascript%3Aalert%281%29");
        assert_eq!(ok("mailto:a@b.com"), "https://www.google.com/search?q=mailto%3Aa%40b.com");
        assert_eq!(ok("about:blank"), "https://www.google.com/search?q=about%3Ablank");
    }

    #[test]
    fn real_non_web_urls_are_refused() {
        for s in [
            "file:///etc/passwd",
            "file://localhost/etc/passwd",
            "FILE:///etc/passwd",
            "javascript://%0aalert(1)",
            "JavaScript://x/%0aalert(1)",
            "tauri://localhost/index.html",
            "ipc://localhost/new_tab",
            "asset://localhost/x",
            "blob:https://example.com/x",
            "ftp://example.com/",
        ] {
            assert!(parse_input(s).is_err(), "{s}");
        }
    }

    #[test]
    fn app_hosts_are_refused() {
        for s in [
            "http://tauri.localhost/",
            "https://ipc.localhost/new_tab",
            "http://asset.localhost/x",
            "http://TAURI.localhost./",
            "http://x.tauri.localhost/",
            "tauri.localhost",
            "ipc.localhost/new_tab",
        ] {
            assert!(parse_input(s).is_err(), "{s}");
            assert!(!is_web_url(&Url::parse(&format!("http://{}", s.split("://").last().unwrap())).unwrap()), "{s}");
        }
        assert!(is_web_url(&Url::parse("http://localhost:3000/").unwrap()));
        assert!(is_web_url(&Url::parse("https://mytauri.localhost.example.com/").unwrap()));
    }

    #[test]
    fn empty_and_huge_are_refused() {
        assert!(parse_input("").is_err());
        assert!(parse_input("   ").is_err());
        assert!(parse_input(&"a".repeat(MAX_INPUT + 1)).is_err());
        assert!(parse_input(&"a".repeat(MAX_INPUT)).is_ok());
    }

    #[test]
    fn every_result_is_a_web_url() {
        for s in ["example.com", "rust", "a b", "localhost:1", "x.y", "1.2.3.4", "javascript:alert(1)", "site:x"] {
            assert!(is_web_url(&parse_input(s).unwrap()), "{s}");
        }
    }
}
