// Address bar suggestions. Matching and ranking are pure functions (tested below). The
// command gathers candidates from open tabs, bookmarks and history, and ranks them:
// open tabs first, then bookmarks, then history by visit count and recency. At most 8.
use rusqlite::{params, Connection};
use serde::Serialize;
use tauri::AppHandle;

pub const MAX_RESULTS: usize = 8;
/// History rows fetched before ranking.
const POOL: i64 = 200;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Kind {
    Tab,
    Bookmark,
    History,
}

pub struct Candidate {
    pub kind: Kind,
    pub url: String,
    pub title: String,
    pub visits: i64,
    pub last_ms: i64,
    pub tab_id: Option<u32>,
    /// The history row, for Shift+Delete.
    pub id: Option<i64>,
}

#[derive(Serialize, Debug, PartialEq)]
pub struct Suggestion {
    pub kind: &'static str,
    pub url: String,
    pub title: String,
    pub tab_id: Option<u32>,
    pub id: Option<i64>,
}

/// Lowercase, without the scheme and a leading "www.".
fn bare(s: &str) -> String {
    let s = s.trim().to_lowercase();
    let s = s.strip_prefix("https://").or_else(|| s.strip_prefix("http://")).unwrap_or(&s);
    s.strip_prefix("www.").unwrap_or(s).to_string()
}

fn words(s: &str) -> impl Iterator<Item = String> + '_ {
    s.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_lowercase)
}

/// The address starts with the query (scheme and www ignored), or every query word starts
/// some word of the title.
pub fn matches(query: &str, url: &str, title: &str) -> bool {
    let q = bare(query);
    if q.is_empty() {
        return false;
    }
    if bare(url).starts_with(&q) {
        return true;
    }
    let title_words: Vec<String> = words(title).collect();
    let mut tokens = words(&q).peekable();
    tokens.peek().is_some() && tokens.all(|t| title_words.iter().any(|w| w.starts_with(&t)))
}

pub fn rank(query: &str, candidates: Vec<Candidate>) -> Vec<Suggestion> {
    rank_in(query, None, candidates)
}

/// `@tabs`, `@history` or `@bookmarks` first, then optional text: only that kind of row.
fn scope(q: &str) -> Option<(Kind, &str)> {
    let q = q.trim_start();
    for (tag, kind) in [("@tabs", Kind::Tab), ("@history", Kind::History), ("@bookmarks", Kind::Bookmark)] {
        if q.get(..tag.len()).is_some_and(|p| p.eq_ignore_ascii_case(tag)) {
            let rest = &q[tag.len()..];
            if rest.is_empty() || rest.starts_with(char::is_whitespace) {
                return Some((kind, rest.trim()));
            }
        }
    }
    None
}

/// With a scope and no text, every row of that kind matches.
fn rank_in(query: &str, scope: Option<Kind>, candidates: Vec<Candidate>) -> Vec<Suggestion> {
    let all = scope.is_some() && query.trim().is_empty();
    let mut hits: Vec<Candidate> = candidates
        .into_iter()
        .filter(|c| scope.is_none_or(|k| c.kind == k) && (all || matches(query, &c.url, &c.title)))
        .collect();
    // Stable sort: open tabs keep their tab order.
    hits.sort_by_key(|c| (c.kind, std::cmp::Reverse(c.visits), std::cmp::Reverse(c.last_ms)));
    let mut out: Vec<Suggestion> = vec![];
    for c in hits {
        if out.len() == MAX_RESULTS {
            break;
        }
        if out.iter().any(|s| s.url == c.url) {
            continue;
        }
        let kind = match c.kind {
            Kind::Tab => "tab",
            Kind::Bookmark => "bookmark",
            Kind::History => "history",
        };
        out.push(Suggestion { kind, url: c.url, title: c.title, tab_id: c.tab_id, id: c.id });
    }
    out
}

fn db_candidates(c: &Connection, query: &str) -> rusqlite::Result<Vec<Candidate>> {
    // A cheap substring filter in SQL; `matches` then does the exact check.
    let needle = bare(query).split_whitespace().next().unwrap_or("").to_string();
    if needle.is_empty() {
        return Ok(vec![]);
    }
    db_pool(c, &needle)
}

/// The rows whose address or title holds `needle` (an empty needle is every row, newest and most visited first).
fn db_pool(c: &Connection, needle: &str) -> rusqlite::Result<Vec<Candidate>> {
    let mut out = vec![];
    let mut stmt = c.prepare("SELECT url, title, created_ms FROM bookmarks WHERE instr(lower(url), ?1) > 0 OR instr(lower(title), ?1) > 0 ORDER BY created_ms DESC LIMIT ?2")?;
    for r in stmt.query_map(params![needle, POOL], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?)))? {
        let (url, title, ms) = r?;
        out.push(Candidate { kind: Kind::Bookmark, url, title, visits: 0, last_ms: ms, tab_id: None, id: None });
    }
    let mut stmt = c.prepare("SELECT url, title, visit_count, last_visit_ms, id FROM history WHERE instr(lower(url), ?1) > 0 OR instr(lower(title), ?1) > 0 ORDER BY visit_count DESC, last_visit_ms DESC LIMIT ?2")?;
    for r in stmt.query_map(params![needle, POOL], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?, r.get::<_, i64>(4)?)))? {
        let (url, title, visits, last_ms, id) = r?;
        out.push(Candidate { kind: Kind::History, url, title, visits, last_ms, tab_id: None, id: Some(id) });
    }
    Ok(out)
}

/// The address bar's inline fill: the whole text the bar should show for `typed` (what was typed
/// plus the fill), or None. History only. Hosts by default (scheme and "www." dropped, summed
/// visits pick the winner); a typed "/" matches whole addresses (no query or fragment).
/// No fill for a space (a search), a scheme, or nothing more to add.
pub fn fill_pick(typed: &str, history: &[Candidate]) -> Option<String> {
    if typed.is_empty() || typed.contains(char::is_whitespace) || typed.contains("://") {
        return None;
    }
    let lower = typed.to_lowercase();
    let t = lower.strip_prefix("www.").unwrap_or(&lower);
    let with_path = t.contains('/');
    let mut seen: Vec<(String, i64, i64)> = vec![];
    for c in history.iter().filter(|c| c.kind == Kind::History) {
        let b = c.url.trim();
        let b = b.strip_prefix("https://").or_else(|| b.strip_prefix("http://")).unwrap_or(b);
        let b = b.strip_prefix("www.").unwrap_or(b);
        let b = b.split(['?', '#']).next().unwrap_or("");
        let b = if with_path { b.trim_end_matches('/') } else { b.split('/').next().unwrap_or("") };
        let bl = b.to_lowercase();
        if bl.len() != b.len() || b.len() <= t.len() || !bl.starts_with(t) {
            continue;
        }
        match seen.iter_mut().find(|(h, _, _)| h == b) {
            Some(e) => (e.1, e.2) = (e.1 + c.visits, e.2.max(c.last_ms)),
            None => seen.push((b.to_string(), c.visits, c.last_ms)),
        }
    }
    let best = seen.into_iter().max_by_key(|(_, v, l)| (*v, *l))?;
    // The typed text keeps its own case; the fill is what follows it.
    Some(format!("{typed}{}", &best.0[t.len()..]))
}

pub fn autofill(app: &AppHandle, typed: &str) -> Result<Option<String>, String> {
    use tauri::Manager;
    let rows = app.state::<crate::db::Db>().run(|c| db_candidates(c, typed)).unwrap_or_default();
    Ok(fill_pick(typed, &rows))
}

/// Suggestions for what the user has typed. Runs on a worker thread (the command is async).
pub fn run(app: &AppHandle, query: &str) -> Result<Vec<Suggestion>, String> {
    use tauri::Manager;
    let mut candidates: Vec<Candidate> = crate::tabs::snapshot(app)
        .tabs
        .into_iter()
        .filter(|t| !t.url.is_empty())
        .map(|t| Candidate { kind: Kind::Tab, url: t.url, title: t.title, visits: 0, last_ms: 0, tab_id: Some(t.id), id: None })
        .collect();
    // Open tabs still match when the database is unavailable.
    if let Some((kind, rest)) = scope(query) {
        let rows = app.state::<crate::db::Db>().run(|c| if rest.is_empty() { db_pool(c, "") } else { db_candidates(c, rest) });
        candidates.extend(rows.unwrap_or_default());
        return Ok(rank_in(rest, Some(kind), candidates));
    }
    candidates.extend(app.state::<crate::db::Db>().run(|c| db_candidates(c, query)).unwrap_or_default());
    let mut out = rank(query, candidates);
    // "yt cats": a first row that searches that site.
    if let Some(e) = crate::keywords::expand(query, &crate::keywords::table(app)) {
        out.insert(0, Suggestion { kind: "search", title: format!("Search {} for {}", e.name, e.query), url: e.url.to_string(), tab_id: None, id: None });
        out.truncate(MAX_RESULTS);
    }
    // A sum: the answer is the top row. Choosing it copies the answer (App.svelte); Enter on the typed text still searches.
    if let Some(r) = crate::calc::answer(query) {
        // `url` is the sum the row was made from; choosing the row sends it back to `copy_calc`.
        out.insert(0, Suggestion { kind: "calc", title: format!("= {r}"), url: query.trim().to_string(), tab_id: None, id: None });
        out.truncate(MAX_RESULTS);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(kind: Kind, url: &str, title: &str, visits: i64, last_ms: i64) -> Candidate {
        Candidate { kind, url: url.into(), title: title.into(), visits, last_ms, tab_id: None, id: None }
    }

    #[test]
    fn matching_rules() {
        assert!(matches("exa", "https://www.example.com/", ""));
        assert!(matches("https://www.exa", "https://example.com/", ""));
        assert!(matches("EXAMPLE.com/a", "http://example.com/abc", ""));
        assert!(!matches("xample", "https://example.com/", ""), "prefix only, not substring");
        assert!(matches("rust lan", "https://x.test/", "The Rust programming language"));
        assert!(!matches("rust java", "https://x.test/", "The Rust programming language"));
        assert!(matches("lang", "https://x.test/", "Rust-language guide"));
        assert!(!matches("", "https://x.test/", "anything"));
        assert!(!matches("   ", "https://x.test/", "anything"));
        assert!(!matches("https://", "https://x.test/", "anything"));
    }

    #[test]
    fn ranking_order_dedupe_and_cap() {
        let c = vec![
            cand(Kind::History, "https://ex.test/few", "ex few", 2, 900),
            cand(Kind::History, "https://ex.test/many", "ex many", 9, 100),
            cand(Kind::History, "https://ex.test/many-new", "ex many new", 9, 500),
            cand(Kind::Bookmark, "https://ex.test/old-mark", "ex", 0, 10),
            cand(Kind::Bookmark, "https://ex.test/new-mark", "ex", 0, 20),
            cand(Kind::Tab, "https://ex.test/tab1", "ex", 0, 0),
            cand(Kind::Tab, "https://ex.test/tab2", "ex", 0, 0),
            cand(Kind::History, "https://ex.test/tab1", "ex dup", 50, 999), // same address as a tab
            cand(Kind::History, "https://nomatch.test/", "other", 99, 999),
        ];
        let urls: Vec<String> = rank("ex", c).into_iter().map(|s| s.url).collect();
        let tail = ["new-mark", "old-mark", "many-new", "many", "few"];
        let want: Vec<String> = ["tab1", "tab2"].iter().chain(tail.iter()).map(|p| format!("https://ex.test/{p}")).collect();
        assert_eq!(urls, want);
        let many: Vec<Candidate> = (0..30).map(|n| cand(Kind::History, &format!("https://ex.test/{n}"), "", n, n)).collect();
        assert_eq!(rank("ex", many).len(), MAX_RESULTS);
    }

    #[test]
    fn fill_rules() {
        let h = |u: &str, v: i64| cand(Kind::History, u, "", v, v);
        let rows = vec![
            h("https://www.youtube.com/watch?v=1", 5),
            h("https://youtube.com/feed", 4),
            h("https://yahoo.com/", 6),
            h("https://example.com/Docs/Page?x=1#f", 2),
            cand(Kind::Bookmark, "https://ubook.test/", "", 99, 99),
        ];
        assert_eq!(fill_pick("y", &rows).as_deref(), Some("youtube.com"), "hosts summed: 9 beats 6");
        assert_eq!(fill_pick("Y", &rows).as_deref(), Some("Youtube.com"), "typed case kept");
        assert_eq!(fill_pick("www.you", &rows).as_deref(), Some("www.youtube.com"));
        assert_eq!(fill_pick("youtube.com", &rows), None, "nothing left to add");
        assert_eq!(fill_pick("u", &rows), None, "history only, not bookmarks");
        assert_eq!(fill_pick("tube", &rows), None, "prefix only");
        assert_eq!(fill_pick("you tube", &rows), None, "space means search");
        assert_eq!(fill_pick("https://y", &rows), None);
        assert_eq!(fill_pick("", &rows), None);
        assert_eq!(fill_pick("exam", &rows).as_deref(), Some("example.com"), "no path without a slash");
        assert_eq!(fill_pick("example.com/D", &rows).as_deref(), Some("example.com/Docs/Page"), "slash: path, no query");
    }

    #[test]
    fn scopes_pick_one_kind() {
        assert_eq!(scope("@tabs").map(|(k, r)| (k, r.to_string())), Some((Kind::Tab, String::new())));
        assert_eq!(scope("@History  rust ").map(|(k, r)| (k, r.to_string())), Some((Kind::History, "rust".into())));
        assert_eq!(scope("@bookmarks x").map(|(k, _)| k), Some(Kind::Bookmark));
        assert!(scope("@tabsx").is_none() && scope("tabs").is_none() && scope("x @tabs").is_none());
        let c = vec![cand(Kind::Tab, "https://ex.test/t", "ex", 0, 0), cand(Kind::History, "https://ex.test/h", "ex", 1, 1), cand(Kind::Bookmark, "https://ex.test/b", "ex", 0, 2)];
        let urls = |q: &str, k| rank_in(q, Some(k), vec![cand(Kind::Tab, "https://ex.test/t", "ex", 0, 0), cand(Kind::History, "https://ex.test/h", "ex", 1, 1), cand(Kind::Bookmark, "https://ex.test/b", "ex", 0, 2)]).into_iter().map(|s| s.url).collect::<Vec<_>>();
        assert_eq!(urls("", Kind::Tab), ["https://ex.test/t"], "no text: every tab");
        assert_eq!(urls("ex", Kind::History), ["https://ex.test/h"]);
        assert_eq!(urls("zzz", Kind::History).len(), 0);
        assert_eq!(rank("ex", c).len(), 3);
    }

    #[test]
    fn an_empty_pool_needle_lists_everything() {
        let c = crate::db::open(":memory:").unwrap();
        crate::history::record(&c, "https://a.test/", "A", 5).unwrap();
        crate::bookmarks::add(&c, "https://b.test/", "B", 7).unwrap();
        assert_eq!(db_pool(&c, "").unwrap().len(), 2);
        assert_eq!(db_pool(&c, "a.test").unwrap().len(), 1);
        let h = db_pool(&c, "").unwrap().into_iter().find(|x| x.kind == Kind::History).unwrap();
        assert!(h.id.is_some());
    }

    #[test]
    fn candidates_come_from_the_database() {
        let c = crate::db::open(":memory:").unwrap();
        crate::history::record(&c, "https://www.rust-lang.org/", "Rust", 5).unwrap();
        crate::history::record(&c, "https://www.rust-lang.org/", "Rust", 6).unwrap();
        crate::bookmarks::add(&c, "https://rustacean.net/", "Ferris", 7).unwrap();
        crate::history::record(&c, "https://other.test/", "Other", 8).unwrap();
        let got = rank("rust", db_candidates(&c, "rust").unwrap());
        let urls: Vec<&str> = got.iter().map(|s| s.url.as_str()).collect();
        assert_eq!(urls, ["https://rustacean.net/", "https://www.rust-lang.org/"]);
        assert_eq!(got[0].kind, "bookmark");
        assert!(db_candidates(&c, "").unwrap().is_empty());
        assert!(db_candidates(&c, "'); DROP TABLE history;--").unwrap().is_empty());
    }
}
