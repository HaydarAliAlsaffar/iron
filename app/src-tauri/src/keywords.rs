// Search keywords for the address bar: "yt cats" searches YouTube. The table lives in the
// database (search_keywords); this file reads it and expands a typed line. Pure `expand` is
// tested below. The typed text is untrusted: it goes into the template percent-encoded, never raw.
use rusqlite::Connection;
use tauri::{AppHandle, Url};

/// Migration 5. Seeds a few keywords. Templates are https only and hold one %s.
pub const MIGRATION: &str = "CREATE TABLE search_keywords (keyword TEXT PRIMARY KEY, name TEXT NOT NULL, url TEXT NOT NULL);
INSERT INTO search_keywords (keyword, name, url) VALUES
 ('g', 'Google', 'https://www.google.com/search?q=%s'),
 ('yt', 'YouTube', 'https://www.youtube.com/results?search_query=%s'),
 ('w', 'Wikipedia', 'https://en.wikipedia.org/w/index.php?search=%s'),
 ('gh', 'GitHub', 'https://github.com/search?q=%s'),
 ('maps', 'Google Maps', 'https://www.google.com/maps/search/?api=1&query=%s');";

pub struct Keyword {
    pub keyword: String,
    pub name: String,
    pub url: String,
}

/// A matched keyword: the page to load, the site's name and what you searched for.
pub struct Expanded {
    pub url: Url,
    pub name: String,
    pub query: String,
}

pub fn load(c: &Connection) -> rusqlite::Result<Vec<Keyword>> {
    let mut stmt = c.prepare("SELECT keyword, name, url FROM search_keywords ORDER BY keyword")?;
    let rows = stmt.query_map([], |r| Ok(Keyword { keyword: r.get(0)?, name: r.get(1)?, url: r.get(2)? }))?;
    rows.collect()
}

#[cfg(feature = "selftest")]
fn control(name: &str) -> bool {
    std::env::var("IRON_QOLB_CONTROL").is_ok_and(|v| v == name)
}
#[cfg(not(feature = "selftest"))]
fn control(_: &str) -> bool {
    false
}

/// Everything but letters, digits and `-._~` becomes %XX, so the text cannot add a parameter
/// (& =), end the query (#) or change the path (/ ?).
fn encode(s: &str) -> String {
    if control("rawquery") {
        return s.to_string(); // selftest only: the line "an injected &x= stays encoded" must fail
    }
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// https, and exactly one %s that sits in the query (after the first `?`, before any `#`). The scheme,
/// host and path are fixed text, so the typed text can never change where the page is, and a "." or
/// ".." can never be folded into the path.
fn template_ok(t: &str) -> bool {
    let Some((head, query)) = t.split_once('?') else { return false };
    let query = query.split('#').next().unwrap_or("");
    t.starts_with("https://") && !head.contains("%s") && query.matches("%s").count() == 1 && t.matches("%s").count() == 1
}

/// "kw rest" with a known keyword and some text after it. None for anything else.
/// The template must be https with exactly one %s, and the result a web address.
pub fn expand(input: &str, table: &[Keyword]) -> Option<Expanded> {
    let (first, rest) = input.trim().split_once(char::is_whitespace)?;
    let rest = rest.trim();
    if rest.is_empty() {
        return None;
    }
    let k = table.iter().find(|k| k.keyword.eq_ignore_ascii_case(first))?;
    if !template_ok(&k.url) {
        return None;
    }
    let url = Url::parse(&k.url.replace("%s", &encode(rest))).ok().filter(|u| u.scheme() == "https" && crate::nav::is_web_url(u))?;
    Some(Expanded { url, name: k.name.clone(), query: rest.to_string() })
}

/// The table, or an empty one if the database is not there (typing still works).
pub fn table(app: &AppHandle) -> Vec<Keyword> {
    use tauri::Manager;
    app.state::<crate::db::Db>().run(load).unwrap_or_default()
}

/// Address bar text to a URL: a keyword search if the first word is a keyword, else `nav::parse_input`.
pub fn parse(app: &AppHandle, input: &str) -> Result<Url, String> {
    if input.len() <= crate::nav::MAX_INPUT {
        if let Some(e) = expand(input, &table(app)) {
            return Ok(e.url);
        }
    }
    crate::nav::parse_input(input)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t() -> Vec<Keyword> {
        let c = crate::db::open(":memory:").unwrap();
        load(&c).unwrap()
    }

    #[test]
    fn seeded_keywords_expand_with_the_query_encoded() {
        let t = t();
        assert_eq!(t.len(), 5);
        assert_eq!(expand("yt cats", &t).unwrap().url.as_str(), "https://www.youtube.com/results?search_query=cats");
        assert_eq!(expand("  YT  big cats ", &t).unwrap().url.as_str(), "https://www.youtube.com/results?search_query=big%20cats");
        assert_eq!(expand("maps a/b?c", &t).unwrap().url.as_str(), "https://www.google.com/maps/search/?api=1&query=a%2Fb%3Fc");
        for dots in ["maps ..", "maps ../x"] {
            let u = expand(dots, &t).unwrap().url;
            assert_eq!(u.path(), "/maps/search/", "{dots}: the path stays put");
            assert_eq!(u.query_pairs().count(), 2, "{dots}");
        }
        let e = expand("gh a&x=1#f", &t).unwrap();
        assert_eq!(e.url.as_str(), "https://github.com/search?q=a%26x%3D1%23f");
        assert_eq!((e.name.as_str(), e.query.as_str()), ("GitHub", "a&x=1#f"));
        assert_eq!(expand("w \u{e9}", &t).unwrap().url.query(), Some("search=%C3%A9"));
    }

    #[test]
    fn only_a_known_first_word_with_text_after_it() {
        let t = t();
        assert!(expand("yt", &t).is_none(), "no text after it");
        assert!(expand("yt   ", &t).is_none());
        assert!(expand("cats yt", &t).is_none(), "keyword must be first");
        assert!(expand("ytx cats", &t).is_none());
        assert!(expand("", &t).is_none());
    }

    #[test]
    fn bad_templates_are_ignored() {
        let k = |u: &str| vec![Keyword { keyword: "x".into(), name: "X".into(), url: u.into() }];
        assert!(expand("x a", &k("http://a.test/?q=%s")).is_none(), "https only");
        assert!(expand("x a", &k("javascript:%s")).is_none());
        assert!(expand("x a", &k("https://a.test/")).is_none(), "no %s");
        assert!(expand("x a", &k("https://a.test/%s%s")).is_none(), "two %s");
        assert!(expand("x a", &k("https://tauri.localhost/?q=%s")).is_none(), "app host");
        assert!(expand("x a", &k("https://%s.evil.test/")).is_none(), "%s in the host");
        assert!(expand("x a", &k("https://%s.evil.test/?q=%s")).is_none(), "%s in the host and the query");
        assert!(expand("x a", &k("https://x/%s")).is_none(), "%s in the path");
        assert!(expand("x a", &k("https://x/%s?q=1")).is_none());
        assert!(expand("x a", &k("https://x/?q=1#%s")).is_none(), "%s in the fragment");
        assert!(expand("x a", &k("https://x/?q=%s&r=%s")).is_none());
        assert!(expand("x a", &k("https://a.test/?q=%s")).is_some());
    }
}
