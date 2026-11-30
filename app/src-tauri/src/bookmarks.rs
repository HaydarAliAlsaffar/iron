// Bookmarks: add, remove, list. Same address twice is one bookmark.
// `add` and `remove` are the only writers. With sync on (sync.rs), each also records its versions or
// removals and a sync op in the same transaction as the bookmark row.
use rusqlite::{params, Connection, Transaction, TransactionBehavior};
use serde::Serialize;

/// Most bookmarks kept. Stops a runaway caller from filling the disk.
pub const MAX_BOOKMARKS: i64 = 10_000;
/// Longest title kept, in characters.
pub const MAX_TITLE: usize = 300;

#[derive(Serialize, Debug, PartialEq)]
pub struct Bookmark {
    pub id: i64,
    pub url: String,
    pub title: String,
    pub created_ms: i64,
}

/// Bidi controls: they can make text read differently from what it is.
fn bidi(c: char) -> bool {
    matches!(c, '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

fn bad_char(c: char) -> bool {
    c.is_control() || bidi(c)
}

/// The one check for a bookmark, used by add_bookmark, sync's check of existing rows, and every item
/// in an incoming sync file. URL: parses, http or https, at most nav::MAX_INPUT bytes, no control or
/// bidi characters in the text. Title: at most MAX_TITLE characters, no control or bidi characters.
pub fn valid(url: &str, title: &str) -> Result<(), &'static str> {
    if url.is_empty() || url.len() > crate::nav::MAX_INPUT || url.chars().any(bad_char) {
        return Err("bad address");
    }
    let parsed = tauri::Url::parse(url).map_err(|_| "not a web address")?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err("not a web address");
    }
    if title.chars().count() > MAX_TITLE || title.chars().any(bad_char) {
        return Err("bad title");
    }
    Ok(())
}

/// A page title made fit for `valid`: control and bidi characters dropped, cut to MAX_TITLE.
pub fn clean_title(title: &str) -> String {
    title.chars().filter(|&c| !bad_char(c)).take(MAX_TITLE).collect()
}

fn write_tx(c: &Connection) -> rusqlite::Result<Transaction<'_>> {
    Transaction::new_unchecked(c, TransactionBehavior::Immediate)
}

/// Add, or rename an existing bookmark for the same address. Returns its id.
pub fn add(c: &Connection, url: &str, title: &str, at_ms: i64) -> rusqlite::Result<i64> {
    if valid(url, title).is_err() {
        return Err(rusqlite::Error::InvalidParameterName("bad bookmark".into()));
    }
    let tx = write_tx(c)?;
    let id = insert_in(&tx, url, title, at_ms)?;
    tx.commit()?;
    Ok(id)
}

/// The body of `add`, inside the caller's transaction (also the sync record). Over the cap, a new
/// address fails with StatementChangedRows(0) before anything is written.
fn insert_in(tx: &Transaction, url: &str, title: &str, at_ms: i64) -> rusqlite::Result<i64> {
    let count: i64 = tx.query_row("SELECT count(*) FROM bookmarks", [], |r| r.get(0))?;
    let known: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM bookmarks WHERE url = ?1)", [url], |r| r.get(0))?;
    if count >= MAX_BOOKMARKS && !known {
        return Err(rusqlite::Error::StatementChangedRows(0));
    }
    tx.execute(
        "INSERT INTO bookmarks (url, title, created_ms) VALUES (?1, ?2, ?3)
         ON CONFLICT(url) DO UPDATE SET title = excluded.title",
        params![url, title, at_ms],
    )?;
    crate::sync::record_add(tx, url, title, at_ms)?;
    tx.query_row("SELECT id FROM bookmarks WHERE url = ?1", [url], |r| r.get(0))
}

/// Import: add every (url, title, at_ms) not bookmarked yet, in ONE transaction with the same sync
/// records `add` writes. Returns (added, skipped); skipped are known addresses and ones over the cap.
/// Any other error, or passing `deadline`, rolls everything back and is returned: no half imports.
pub fn add_batch(c: &Connection, items: &[(String, String, i64)], deadline: std::time::Instant) -> rusqlite::Result<(usize, usize)> {
    let tx = write_tx(c)?;
    let (mut added, mut skipped) = (0, 0);
    for (url, title, at) in items {
        if std::time::Instant::now() > deadline {
            return Err(rusqlite::Error::InvalidParameterName("import took too long".into()));
        }
        if valid(url, title).is_err() || tx.query_row("SELECT EXISTS(SELECT 1 FROM bookmarks WHERE url = ?1)", [url], |r| r.get::<_, bool>(0))? {
            skipped += 1;
            continue;
        }
        match insert_in(&tx, url, title, *at) {
            Ok(_) => added += 1,
            Err(rusqlite::Error::StatementChangedRows(0)) => skipped += 1,
            Err(e) => return Err(e),
        }
    }
    tx.commit()?;
    Ok((added, skipped))
}

pub fn remove(c: &Connection, id: i64) -> rusqlite::Result<usize> {
    let tx = write_tx(c)?;
    let url: Option<String> = tx.query_row("SELECT url FROM bookmarks WHERE id = ?1", [id], |r| r.get(0)).ok();
    let n = tx.execute("DELETE FROM bookmarks WHERE id = ?1", [id])?;
    if let Some(url) = url {
        crate::sync::record_remove(&tx, &url)?;
    }
    tx.commit()?;
    Ok(n)
}

/// Newest first.
pub fn list(c: &Connection) -> rusqlite::Result<Vec<Bookmark>> {
    let mut stmt = c.prepare("SELECT id, url, title, created_ms FROM bookmarks ORDER BY created_ms DESC, id DESC")?;
    let rows = stmt.query_map([], |r| Ok(Bookmark { id: r.get(0)?, url: r.get(1)?, title: r.get(2)?, created_ms: r.get(3)? }))?;
    rows.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_list_remove() {
        let c = crate::db::open(":memory:").unwrap();
        let a = add(&c, "https://a.test/", "A", 1).unwrap();
        let again = add(&c, "https://a.test/", "A renamed", 2).unwrap();
        assert_eq!(a, again, "same address is one bookmark");
        add(&c, "https://b.test/", "B", 3).unwrap();
        let rows = list(&c).unwrap();
        assert_eq!(rows.iter().map(|b| b.title.as_str()).collect::<Vec<_>>(), ["B", "A renamed"]);
        assert_eq!(remove(&c, a).unwrap(), 1);
        assert_eq!(remove(&c, a).unwrap(), 0);
        assert_eq!(list(&c).unwrap().len(), 1);
    }

    #[test]
    fn valid_rules() {
        assert!(valid("https://a.test/x?y=1", "A title").is_ok());
        assert!(valid("http://a.test/", "").is_ok());
        assert!(valid(&format!("https://a.test/{}", "x".repeat(crate::nav::MAX_INPUT)), "t").is_err(), "too long");
        for bad in ["", "a.test", "javascript:alert(1)", "file:///etc/passwd", "data:text/html,x", "https://a.test/\u{202E}x", "https://a.test/\nx", "ftp://a.test/"] {
            assert!(valid(bad, "t").is_err(), "{bad:?}");
        }
        for bad in ["a\u{202E}b", "a\u{2066}b", "a\u{200F}", "a\u{0}b", "a\nb", "a\u{7f}", "a\u{85}b", "a\u{061C}"] {
            assert!(valid("https://a.test/", bad).is_err(), "{bad:?}");
        }
        assert!(valid("https://a.test/", &"t".repeat(MAX_TITLE)).is_ok());
        assert!(valid("https://a.test/", &"t".repeat(MAX_TITLE + 1)).is_err());
        assert_eq!(clean_title("Hi\u{202E}\nthere"), "Hithere");
        assert_eq!(clean_title(&"é".repeat(MAX_TITLE + 5)).chars().count(), MAX_TITLE);
        let c = crate::db::open(":memory:").unwrap();
        assert!(add(&c, "https://a.test/", "a\u{202E}b", 1).is_err(), "the write path refuses too");
        assert!(list(&c).unwrap().is_empty());
    }
}
