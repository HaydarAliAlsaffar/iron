// Browsing history: record a visit when a page commits, list, search, delete.
// Writes go through one queue and one worker thread, so a page event (which may arrive on
// the main thread) never waits for the database.
use rusqlite::{params, Connection};
use serde::Serialize;
use std::sync::mpsc::{channel, sync_channel, Sender, SyncSender, TrySendError};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager, Url};

use crate::db::{now_ms, Db};

/// Longest search text the commands accept, in characters.
pub const MAX_QUERY: usize = 200;
/// Most rows `list` returns.
pub const MAX_ROWS: i64 = 500;
const MAX_URL: usize = crate::nav::MAX_INPUT;
const MAX_TITLE: usize = 300;

#[derive(Serialize, Debug, PartialEq)]
pub struct Entry {
    pub id: i64,
    pub url: String,
    pub title: String,
    pub visit_count: i64,
    pub last_visit_ms: i64,
}

/// Only http and https pages are remembered. Error pages never commit, so they never get here.
pub fn recordable(url: &str) -> bool {
    url.len() < MAX_URL && Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https") && crate::nav::is_web_url(&u))
}

/// A visit: a new row, or one more visit on the existing row. An empty title keeps the old one.
pub fn record(c: &Connection, url: &str, title: &str, at_ms: i64) -> rusqlite::Result<()> {
    c.execute(
        "INSERT INTO history (url, title, visit_count, last_visit_ms) VALUES (?1, ?2, 1, ?3)
         ON CONFLICT(url) DO UPDATE SET visit_count = visit_count + 1, last_visit_ms = ?3,
         title = CASE WHEN ?2 <> '' THEN ?2 ELSE title END",
        params![url, title, at_ms],
    )?;
    Ok(())
}

/// Update the title of a page we already recorded. Never adds a row.
pub fn set_title(c: &Connection, url: &str, title: &str) -> rusqlite::Result<()> {
    c.execute("UPDATE history SET title = ?2 WHERE url = ?1", params![url, title])?;
    Ok(())
}

/// Newest first, only pages of one site (host, ignoring case and port). Same search as `list`.
/// Reads the whole table, then keeps the first MAX_ROWS that match: the host is read with the
/// URL parser, not matched as text, so "a.com.evil.test" never counts as "a.com".
pub fn list_site(c: &Connection, query: &str, site: &str) -> rusqlite::Result<Vec<Entry>> {
    let site = site.trim();
    let query = query.trim().to_lowercase();
    let mut stmt = c.prepare(
        "SELECT id, url, title, visit_count, last_visit_ms FROM history
         WHERE ?1 = '' OR instr(lower(url), ?1) > 0 OR instr(lower(title), ?1) > 0
         ORDER BY last_visit_ms DESC, id DESC",
    )?;
    let rows = stmt.query_map(params![query], |r| {
        Ok(Entry { id: r.get(0)?, url: r.get(1)?, title: r.get(2)?, visit_count: r.get(3)?, last_visit_ms: r.get(4)? })
    })?;
    let mut out = vec![];
    for row in rows {
        let e = row?;
        if Url::parse(&e.url).is_ok_and(|u| u.host_str().is_some_and(|h| h.eq_ignore_ascii_case(site))) {
            out.push(e);
            if out.len() as i64 >= MAX_ROWS {
                break;
            }
        }
    }
    Ok(out)
}

/// Newest first. A search matches the address or the title, ignoring case.
pub fn list(c: &Connection, query: &str) -> rusqlite::Result<Vec<Entry>> {
    let query = query.trim().to_lowercase();
    let mut stmt = c.prepare(
        "SELECT id, url, title, visit_count, last_visit_ms FROM history
         WHERE ?1 = '' OR instr(lower(url), ?1) > 0 OR instr(lower(title), ?1) > 0
         ORDER BY last_visit_ms DESC, id DESC LIMIT ?2",
    )?;
    let rows = stmt.query_map(params![query, MAX_ROWS], |r| {
        Ok(Entry { id: r.get(0)?, url: r.get(1)?, title: r.get(2)?, visit_count: r.get(3)?, last_visit_ms: r.get(4)? })
    })?;
    rows.collect()
}

/// The `n` pages visited last, newest first (the History menu).
pub fn latest(c: &Connection, n: i64) -> rusqlite::Result<Vec<Entry>> {
    let mut stmt = c.prepare("SELECT id, url, title, visit_count, last_visit_ms FROM history ORDER BY last_visit_ms DESC, id DESC LIMIT ?1")?;
    let rows = stmt.query_map([n], |r| Ok(Entry { id: r.get(0)?, url: r.get(1)?, title: r.get(2)?, visit_count: r.get(3)?, last_visit_ms: r.get(4)? }))?;
    rows.collect()
}

/// The `n` most visited pages, most visits first (ties: most recent first). For the home screen.
pub fn top(c: &Connection, n: i64) -> rusqlite::Result<Vec<Entry>> {
    let mut stmt = c.prepare(
        "SELECT id, url, title, visit_count, last_visit_ms FROM history
         ORDER BY visit_count DESC, last_visit_ms DESC, id DESC LIMIT ?1",
    )?;
    let rows = stmt.query_map([n], |r| Ok(Entry { id: r.get(0)?, url: r.get(1)?, title: r.get(2)?, visit_count: r.get(3)?, last_visit_ms: r.get(4)? }))?;
    rows.collect()
}

pub fn delete(c: &Connection, id: i64) -> rusqlite::Result<usize> {
    c.execute("DELETE FROM history WHERE id = ?1", [id])
}

/// Delete row `id`, and with `url` only if the row still has that address (ids can be reused after a
/// delete, so a list that is a little old must not remove a newer page).
pub fn delete_matching(c: &Connection, id: i64, url: Option<&str>) -> rusqlite::Result<usize> {
    match url {
        Some(u) => c.execute("DELETE FROM history WHERE id = ?1 AND url = ?2", params![id, u]),
        None => delete(c, id),
    }
}

/// Delete every row last visited in [from, to) (ms). A row's day is its last visit.
pub fn delete_range(c: &Connection, from_ms: i64, to_ms: i64) -> rusqlite::Result<usize> {
    c.execute("DELETE FROM history WHERE last_visit_ms >= ?1 AND last_visit_ms < ?2", params![from_ms, to_ms])
}

/// [start, end) in ms of the local calendar day that holds `at_ms`, by the Mac's time zone. Each
/// bound is the local date at 00:00:00 given to `mktime` with tm_isdst = -1, so the C library
/// settles a midnight that daylight saving skips or repeats (a 23 or 25 hour day). None if the
/// clock cannot be read.
pub fn day_bounds(at_ms: i64) -> Option<(i64, i64)> {
    let t = at_ms.div_euclid(1000) as libc::time_t;
    // SAFETY: `tm` is plain data that localtime_r and mktime fill in; the pointers are valid for each call.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() {
            return None;
        }
        let midnight = |add_days: i32| {
            let mut m = tm;
            (m.tm_hour, m.tm_min, m.tm_sec, m.tm_isdst) = (0, 0, 0, -1);
            m.tm_mday += add_days;
            let r = libc::mktime(&mut m);
            (r != -1).then_some(r as i64 * 1000)
        };
        let (start, end) = (midnight(0)?, midnight(1)?);
        // A skipped midnight can come out as the evening before: the day must hold the instant.
        (start <= at_ms && at_ms < end).then_some((start, end))
    }
}

pub fn clear(c: &Connection) -> rusqlite::Result<usize> {
    c.execute("DELETE FROM history", [])
}

pub enum Job {
    Visit { url: String },
    Title { url: String, title: String },
    Delete { id: i64, url: Option<String>, done: Sender<Result<(), String>> },
    Clear { done: Sender<Result<(), String>> },
    DeleteRange { from_ms: i64, to_ms: i64, done: Sender<Result<(), String>> },
    /// Answered once every job before it has been applied.
    Flush { done: Sender<()> },
}

static QUEUE: OnceLock<SyncSender<Job>> = OnceLock::new();
/// Jobs waiting for the worker. A page that floods commits loses the extra visits (logged).
const QUEUE_MAX: usize = 256;

/// The one worker that owns every history change, so they apply in the order they were
/// queued: a delete or clear can never be undone by an older visit still waiting.
fn start_worker(mut apply: impl FnMut(&Job) -> Result<(), String> + Send + 'static) -> SyncSender<Job> {
    let (tx, rx) = sync_channel::<Job>(QUEUE_MAX);
    std::thread::spawn(move || {
        for job in rx {
            let result = apply(&job);
            match job {
                Job::Delete { done, .. } | Job::Clear { done } | Job::DeleteRange { done, .. } => {
                    let _ = done.send(result);
                }
                Job::Flush { done } => {
                    let _ = done.send(());
                }
                Job::Visit { .. } | Job::Title { .. } => {}
            }
        }
    });
    tx
}

fn queue(app: &AppHandle) -> &'static SyncSender<Job> {
    QUEUE.get_or_init(|| {
        let app = app.clone();
        start_worker(move |job| {
            let db = app.state::<Db>();
            db.run(|c| match job {
                Job::Visit { url } => record(c, url, "", now_ms()),
                Job::Title { url, title } => set_title(c, url, title),
                Job::Delete { id, url, .. } => delete_matching(c, *id, url.as_deref()).map(|_| ()),
                Job::Clear { .. } => clear(c).map(|_| ()),
                Job::DeleteRange { from_ms, to_ms, .. } => delete_range(c, *from_ms, *to_ms).map(|_| ()),
                Job::Flush { .. } => Ok(()),
            })
        })
    })
}

fn enqueue_lossy(app: &AppHandle, job: Job) {
    if queue(app).try_send(job).is_err() {
        eprintln!("history: queue full, a visit was dropped");
    }
}

/// A page committed. Called from the page-load event.
pub fn visit(app: &AppHandle, url: &str) {
    if recordable(url) {
        enqueue_lossy(app, Job::Visit { url: url.to_string() });
    }
}

/// The page's title is known or changed.
pub fn title(app: &AppHandle, url: &str, title: &str) {
    if !title.is_empty() && recordable(url) {
        enqueue_lossy(app, Job::Title { url: url.to_string(), title: title.chars().take(MAX_TITLE).collect() });
    }
}

/// Delete one row, in order with the visits. Waits for the worker.
pub fn delete_entry(app: &AppHandle, id: i64, url: Option<String>) -> Result<(), String> {
    let (done, rx) = channel();
    queue(app).send(Job::Delete { id, url, done }).map_err(|_| "history is shutting down".to_string())?;
    rx.recv().map_err(|_| "history is shutting down".to_string())?
}

pub fn clear_all(app: &AppHandle) -> Result<(), String> {
    let (done, rx) = channel();
    queue(app).send(Job::Clear { done }).map_err(|_| "history is shutting down".to_string())?;
    rx.recv().map_err(|_| "history is shutting down".to_string())?
}

/// Delete the whole local day (by this Mac's clock) that holds `at_ms`, in order with the visits.
pub fn delete_day(app: &AppHandle, at_ms: i64) -> Result<(), String> {
    let (from_ms, to_ms) = day_bounds(at_ms).ok_or("could not read the clock")?;
    let (done, rx) = channel();
    queue(app).send(Job::DeleteRange { from_ms, to_ms, done }).map_err(|_| "history is shutting down".to_string())?;
    rx.recv().map_err(|_| "history is shutting down".to_string())?
}

/// Delete every row last visited at or after `since_ms` (0 is everything), in order with the visits.
pub fn clear_since(app: &AppHandle, since_ms: i64) -> Result<(), String> {
    let (done, rx) = channel();
    queue(app).send(Job::DeleteRange { from_ms: since_ms, to_ms: i64::MAX, done }).map_err(|_| "history is shutting down".to_string())?;
    rx.recv().map_err(|_| "history is shutting down".to_string())?
}

/// On quit: wait (at most `wait`) until everything queued so far has been written.
pub fn drain(wait: Duration) {
    let Some(tx) = QUEUE.get() else { return };
    drain_queue(tx, wait);
}

fn drain_queue(tx: &SyncSender<Job>, wait: Duration) {
    let deadline = Instant::now() + wait;
    let (done, rx) = channel();
    let mut job = Job::Flush { done };
    loop {
        match tx.try_send(job) {
            Ok(()) => break,
            Err(TrySendError::Full(j)) if Instant::now() < deadline => {
                job = j;
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                eprintln!("history: could not flush the queue on quit");
                return;
            }
        }
    }
    if rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).is_err() {
        eprintln!("history: queue not empty after {wait:?}, some visits are lost");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        crate::db::open(":memory:").unwrap()
    }

    #[test]
    fn only_web_pages_are_recorded() {
        for ok in ["https://example.com/a?b=1", "http://127.0.0.1:8080/"] {
            assert!(recordable(ok), "{ok}");
        }
        for bad in ["", "about:blank", "file:///etc/passwd", "javascript:alert(1)", "data:text/html,hi", "tauri://localhost/", "http://tauri.localhost/", "not a url", &format!("https://e.com/{}", "a".repeat(5000))] {
            assert!(!recordable(bad), "{bad}");
        }
    }

    #[test]
    fn visit_upserts() {
        let c = db();
        record(&c, "https://a.test/", "", 10).unwrap();
        record(&c, "https://a.test/", "Title A", 20).unwrap();
        record(&c, "https://a.test/", "", 30).unwrap(); // empty title keeps "Title A"
        record(&c, "https://b.test/", "B", 25).unwrap();
        let rows = list(&c, "").unwrap();
        assert_eq!(rows.len(), 2);
        let a = rows.iter().find(|r| r.url == "https://a.test/").unwrap();
        assert_eq!((a.visit_count, a.last_visit_ms, a.title.as_str()), (3, 30, "Title A"));
        assert_eq!(rows[0].url, "https://a.test/", "newest visit first");
    }

    #[test]
    fn most_visited_orders_by_count_then_recency_and_caps() {
        let c = db();
        for n in 0..12 {
            record(&c, &format!("https://s{n}.test/"), "", n).unwrap();
        }
        for _ in 0..3 {
            record(&c, "https://s2.test/", "", 100).unwrap();
        }
        record(&c, "https://s5.test/", "", 200).unwrap();
        let rows = top(&c, 8).unwrap();
        assert_eq!(rows.len(), 8);
        assert_eq!(rows[0].url, "https://s2.test/");
        assert_eq!(rows[1].url, "https://s5.test/");
        assert_eq!(rows[2].url, "https://s11.test/", "equal counts: newest first");
        assert!(top(&db(), 8).unwrap().is_empty());
        // A hostile text can only ever be data: it is never part of the SQL.
        record(&c, "https://x.test/'; DROP TABLE history; --", "", 300).unwrap();
        assert_eq!(top(&c, 100).unwrap().len(), 13);
    }

    #[test]
    fn latest_is_newest_first_and_capped() {
        let c = db();
        for n in 0..12 {
            record(&c, &format!("https://s{n}.test/"), "", n).unwrap();
        }
        let rows = latest(&c, 10).unwrap();
        assert_eq!((rows.len(), rows[0].url.as_str(), rows[9].url.as_str()), (10, "https://s11.test/", "https://s2.test/"));
        assert!(latest(&db(), 10).unwrap().is_empty());
    }

    #[test]
    fn title_updates_existing_rows_only() {
        let c = db();
        record(&c, "https://a.test/", "", 1).unwrap();
        set_title(&c, "https://a.test/", "Now named").unwrap();
        set_title(&c, "https://ghost.test/", "x").unwrap();
        let rows = list(&c, "").unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title, "Now named");
    }

    #[test]
    fn search_delete_clear() {
        let c = db();
        record(&c, "https://rust-lang.org/", "Rust language", 1).unwrap();
        record(&c, "https://example.com/100%_sure", "Other", 2).unwrap();
        assert_eq!(list(&c, "RUST").unwrap().len(), 1);
        assert_eq!(list(&c, "language").unwrap().len(), 1);
        assert_eq!(list(&c, "%").unwrap().len(), 1, "% is plain text, not a wildcard");
        assert_eq!(list(&c, "'; DROP TABLE history;--").unwrap().len(), 0);
        let id = list(&c, "rust").unwrap()[0].id;
        assert_eq!(delete_matching(&c, id, Some("https://other.test/")).unwrap(), 0, "id with another address");
        assert_eq!(delete(&c, id).unwrap(), 1);
        assert_eq!(delete(&c, id).unwrap(), 0);
        assert_eq!(list(&c, "").unwrap().len(), 1);
        clear(&c).unwrap();
        assert!(list(&c, "").unwrap().is_empty());
    }

    // Runs in a child process with its own TZ (see `day_bounds_in_zones`), so no other test sees it.
    #[test]
    #[ignore]
    fn day_bounds_zone_child() {
        const H: i64 = 3_600_000;
        match std::env::var("TZ").as_deref() {
            Ok("America/Santiago") => {
                // 06/09/20: clocks jump 00:00 -> 01:00, so local midnight does not exist that day.
                let (s, e) = day_bounds(1_599_400_000_000).unwrap(); // 2020-09-06 13:46 UTC
                assert_eq!((s, e), (1_599_364_800_000, 1_599_447_600_000), "starts 01:00, not the evening before");
                assert_eq!(e - s, 23 * H);
                assert_eq!(day_bounds(s - 1).unwrap().1, s, "the day before ends where this one starts");
                assert_eq!(day_bounds(e).unwrap().0, e);
            }
            Ok("America/Chicago") => {
                // 2026-11-01: clocks fall back, a 25 hour day. 2026-12-02 is a plain 24 hour day.
                let (s, e) = day_bounds(1_793_560_000_000).unwrap(); // 2026-11-01 13:06 CST
                assert_eq!(e - s, 25 * H);
                assert_eq!(s, 1_793_509_200_000, "11/01 00:00 CDT = 05:00 UTC");
                let (s, e) = day_bounds(1_796_189_000_000).unwrap();
                assert_eq!(e - s, 24 * H);
            }
            Ok("Asia/Beirut") => {
                let (s, e) = day_bounds(0).unwrap(); // 1970-01-01 02:00 local
                assert!(s <= 0 && 0 < e && e - s <= 25 * H);
            }
            Ok("UTC") => assert_eq!(day_bounds(86_400_000 + 5), Some((86_400_000, 2 * 86_400_000))),
            other => panic!("run by day_bounds_in_zones only: {other:?}"),
        }
    }

    #[test]
    fn day_bounds_in_zones() {
        for zone in ["America/Santiago", "America/Chicago", "Asia/Beirut", "UTC"] {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--ignored", "--exact", "history::tests::day_bounds_zone_child"])
                .env("TZ", zone)
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && text.contains("1 passed"), "{zone}: {text}");
        }
        // The Mac's own zone: the day holds the instant and is 23 to 25 hours long.
        let now = 1_700_000_000_000;
        let (a, b) = day_bounds(now).unwrap();
        assert!(a <= now && now < b && (23 * 3_600_000..=25 * 3_600_000).contains(&(b - a)));
    }

    #[test]
    fn delete_day_range_and_site_filter() {
        let c = db();
        record(&c, "https://a.test/1", "", 5).unwrap();
        record(&c, "https://a.test/2", "", 10).unwrap();
        record(&c, "https://a.test.evil.test/", "", 12).unwrap();
        record(&c, "http://A.test:8080/x", "", 15).unwrap();
        record(&c, "https://b.test/", "", 20).unwrap();
        let site = list_site(&c, "", "a.test").unwrap();
        assert_eq!(site.iter().map(|r| r.last_visit_ms).collect::<Vec<_>>(), [15, 10, 5], "host only, any port, newest first");
        assert_eq!(list_site(&c, "x", "a.test").unwrap().len(), 1, "search still applies");
        assert!(list_site(&c, "", "'; DROP TABLE history;--").unwrap().is_empty());
        assert_eq!(delete_range(&c, 10, 20).unwrap(), 3, "from is included, to is not");
        assert_eq!(list(&c, "").unwrap().iter().map(|r| r.last_visit_ms).collect::<Vec<_>>(), [20, 5]);
    }

    #[test]
    fn one_worker_applies_everything_in_order() {
        let conn = std::sync::Arc::new(std::sync::Mutex::new(db()));
        let c = conn.clone();
        let tx = start_worker(move |job| {
            let c = c.lock().unwrap();
            match job {
                Job::Visit { url } => record(&c, url, "", 1),
                Job::Clear { .. } => clear(&c).map(|_| ()),
                Job::Delete { id, .. } => delete(&c, *id).map(|_| ()),
                _ => Ok(()),
            }
            .map_err(|e| e.to_string())
        });
        tx.send(Job::Visit { url: "https://old.test/".into() }).unwrap();
        let (done, rx) = channel();
        tx.send(Job::Clear { done }).unwrap();
        tx.send(Job::Visit { url: "https://new.test/".into() }).unwrap();
        assert!(rx.recv().unwrap().is_ok());
        drain_queue(&tx, Duration::from_secs(2));
        let rows = list(&conn.lock().unwrap(), "").unwrap();
        assert_eq!(rows.iter().map(|r| r.url.as_str()).collect::<Vec<_>>(), ["https://new.test/"], "the old visit cannot come back after the clear");
    }
}
