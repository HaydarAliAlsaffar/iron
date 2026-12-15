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

/// A visit that came from a link (the default).
pub fn record(c: &Connection, url: &str, title: &str, at_ms: i64) -> rusqlite::Result<()> {
    record_as(c, url, title, at_ms, "link")
}

/// A visit: a new row or one more visit on the existing row, plus one row in `visits`, in one
/// transaction. An empty title keeps the old one. `transition` is one of TRANSITIONS (anything else
/// is stored as "link"; the table's CHECK would refuse it).
pub fn record_as(c: &Connection, url: &str, title: &str, at_ms: i64, transition: &str) -> rusqlite::Result<()> {
    let transition = if TRANSITIONS.contains(&transition) { transition } else { "link" };
    let tx = c.unchecked_transaction()?;
    let id: i64 = tx.query_row(
        "INSERT INTO history (url, title, visit_count, last_visit_ms) VALUES (?1, ?2, 1, ?3)
         ON CONFLICT(url) DO UPDATE SET visit_count = visit_count + 1, last_visit_ms = ?3,
         title = CASE WHEN ?2 <> '' THEN ?2 ELSE title END RETURNING id",
        params![url, title, at_ms],
        |r| r.get(0),
    )?;
    tx.execute("INSERT INTO visits (url_id, at_ms, transition) VALUES (?1, ?2, ?3)", params![id, at_ms, transition])?;
    tx.commit()
}

/// Import visits from another browser (Windows Import from Brave): (address, title, time ms), in one
/// transaction. A visit already here (same address and time) is skipped, so a second import adds
/// nothing. Addresses Iron would not record are skipped. Passing `deadline` rolls back. (added, skipped)
pub fn import_visits(c: &Connection, items: &[(String, String, i64)], deadline: std::time::Instant) -> rusqlite::Result<(usize, usize)> {
    let tx = c.unchecked_transaction()?;
    let (mut added, mut skipped) = (0, 0);
    for (url, title, at) in items {
        if std::time::Instant::now() > deadline {
            return Err(rusqlite::Error::InvalidParameterName("import took too long".into()));
        }
        let have: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM visits v JOIN history h ON h.id = v.url_id WHERE h.url = ?1 AND v.at_ms = ?2)", params![url, at], |r| r.get(0))?;
        if !recordable(url) || have {
            skipped += 1;
            continue;
        }
        let title: String = title.chars().filter(|c| !c.is_control()).take(1000).collect();
        let id: i64 = tx.query_row(
            "INSERT INTO history (url, title, visit_count, last_visit_ms) VALUES (?1, ?2, 1, ?3)
             ON CONFLICT(url) DO UPDATE SET visit_count = visit_count + 1, last_visit_ms = MAX(last_visit_ms, ?3),
             title = CASE WHEN title = '' THEN ?2 ELSE title END RETURNING id",
            params![url, title, at],
            |r| r.get(0),
        )?;
        tx.execute("INSERT INTO visits (url_id, at_ms, transition) VALUES (?1, ?2, 'link')", params![id, at])?;
        added += 1;
    }
    tx.commit()?;
    Ok((added, skipped))
}

/// The kinds of visit. Information only: nothing decides anything from it.
pub const TRANSITIONS: [&str; 5] = ["link", "typed", "bookmark", "reload", "back_forward"];
/// Visits older than this are dropped, then the oldest ones past MAX_VISITS.
const KEEP_MS: i64 = 90 * 86_400_000;
const MAX_VISITS: i64 = 300_000;
/// How often the expiry runs: every this many visits, and at start.
const EXPIRE_EVERY: u64 = 1000;

#[derive(Serialize, Debug, PartialEq)]
pub struct VisitEntry {
    pub id: i64,
    pub url_id: i64,
    pub at_ms: i64,
    pub url: String,
    pub title: String,
    pub transition: String,
}

/// Newest visit first, at most MAX_ROWS. `before` (at_ms, id) is the last row of the page before:
/// the next page starts strictly after it. Both parts or neither.
pub fn list_visits(c: &Connection, before: Option<(i64, i64)>) -> rusqlite::Result<Vec<VisitEntry>> {
    let (b_at, b_id) = before.unzip();
    let mut stmt = c.prepare(
        "SELECT v.id, v.url_id, v.at_ms, h.url, h.title, v.transition FROM visits v JOIN history h ON h.id = v.url_id
         WHERE ?1 IS NULL OR v.at_ms < ?1 OR (v.at_ms = ?1 AND v.id < ?2)
         ORDER BY v.at_ms DESC, v.id DESC LIMIT ?3",
    )?;
    let rows = stmt.query_map(params![b_at, b_id, MAX_ROWS], |r| {
        Ok(VisitEntry { id: r.get(0)?, url_id: r.get(1)?, at_ms: r.get(2)?, url: r.get(3)?, title: r.get(4)?, transition: r.get(5)? })
    })?;
    rows.collect()
}

/// After `deleted` visits of page `url_id` were deleted: a page row lives only while it has visits.
/// None left: the row goes. Some left: the last time follows the latest remaining visit and the count
/// (a display number, not history) drops by `deleted`, never below 1. No time is ever invented.
fn fixup(tx: &Connection, url_id: i64, deleted: i64) -> rusqlite::Result<()> {
    let last: Option<i64> = tx.query_row("SELECT max(at_ms) FROM visits WHERE url_id = ?1", [url_id], |r| r.get(0))?;
    match last {
        None => tx.execute("DELETE FROM history WHERE id = ?1", [url_id])?,
        Some(at) => tx.execute("UPDATE history SET last_visit_ms = ?2, visit_count = max(1, visit_count - ?3) WHERE id = ?1", params![url_id, at, deleted])?,
    };
    Ok(())
}

/// Delete one visit. It must match the id, the page and the time, so a list that is a little old
/// cannot remove another visit. Returns how many rows went (0 or 1).
pub fn delete_visit(c: &Connection, id: i64, url_id: i64, at_ms: i64) -> rusqlite::Result<usize> {
    let tx = c.unchecked_transaction()?;
    let n = tx.execute("DELETE FROM visits WHERE id = ?1 AND url_id = ?2 AND at_ms = ?3", params![id, url_id, at_ms])?;
    if n == 1 {
        fixup(&tx, url_id, 1)?;
    }
    tx.commit()?;
    Ok(n)
}

/// Drop visits older than `cutoff_ms`, then the oldest ones past `cap`. Page rows stay (with their real
/// last time), so search, suggestions and top sites still find them. Returns the visits removed.
pub fn expire_with(c: &Connection, cutoff_ms: i64, cap: i64) -> rusqlite::Result<usize> {
    let a = c.execute("DELETE FROM visits WHERE at_ms < ?1", [cutoff_ms])?;
    let b = c.execute(
        "DELETE FROM visits WHERE id IN (SELECT id FROM visits ORDER BY at_ms, id LIMIT max(0, (SELECT count(*) FROM visits) - ?1))",
        [cap],
    )?;
    Ok(a + b)
}

pub fn expire(c: &Connection, now_ms: i64) -> rusqlite::Result<usize> {
    expire_with(c, now_ms - KEEP_MS, MAX_VISITS)
}

/// False when the clock cannot be trusted: it reads 0, or it is earlier than the newest visit (it went
/// back). Then the age trim and the backup removal by age are skipped. Visits stamped more than a day
/// ahead of now are ignored here, so a stray future visit cannot stop upkeep for years.
fn clock_ok(c: &Connection, now: i64) -> rusqlite::Result<bool> {
    if now <= 0 {
        return Ok(false);
    }
    let newest: Option<i64> = c.query_row("SELECT max(at_ms) FROM visits WHERE at_ms <= ?1", [now.saturating_add(86_400_000)], |r| r.get(0))?;
    Ok(newest.is_none_or(|n| now >= n))
}

/// The start-up and every-1000th-visit job: apply the cap, and (unless the clock looks wrong) trim old
/// visits and remove 7 day old backups. A failed backup removal is logged (inside `remove_backups`) and not reported.
fn expire_job(c: &Connection, dir: Option<&std::path::Path>, now: i64) -> rusqlite::Result<()> {
    if !clock_ok(c, now)? {
        // The cap does not depend on the clock; the age trim and the backup removal do.
        eprintln!("history: clock looks wrong, no age trim");
        expire_with(c, i64::MIN, MAX_VISITS)?;
        return Ok(());
    }
    expire(c, now)?;
    if let Some(dir) = dir {
        let _ = remove_backups(dir, Some(Duration::from_secs(BACKUP_DAYS * 86_400)));
    }
    Ok(())
}

/// A visit that happens now. A clock that reads 0 records nothing.
fn visit_now(c: &Connection, url: &str, transition: &str, now: i64) -> rusqlite::Result<()> {
    if now <= 0 {
        return Ok(());
    }
    record_as(c, url, "", now, transition)
}

/// Remove the database backups (`browser.db.v<n>.bak`, and a half-made `.bak.tmp`) in `dir`: they
/// hold old history. With `older_than`, only files at least that old (by modified time). Only plain
/// files with exactly that name shape. A failure is logged and returned. Returns how many went.
pub fn remove_backups(dir: &std::path::Path, older_than: Option<Duration>) -> std::io::Result<usize> {
    let mut n = 0;
    let r = (|| {
        for e in std::fs::read_dir(dir)? {
            let e = e?;
            let name = e.file_name();
            let Some(rest) = name.to_str().and_then(|s| s.strip_prefix("browser.db.v")) else { continue };
            let Some(num) = rest.strip_suffix(".bak").or_else(|| rest.strip_suffix(".bak.tmp")) else { continue };
            if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) || !e.file_type()?.is_file() {
                continue;
            }
            if let Some(min) = older_than {
                // A clock or time we cannot read keeps the file (fail safe: it is only a backup).
                let age = e.metadata()?.modified().ok().and_then(|m| m.elapsed().ok());
                if !age.is_some_and(|a| a >= min) {
                    continue;
                }
            }
            std::fs::remove_file(e.path())?;
            n += 1;
        }
        Ok(n)
    })();
    if let Err(e) = &r {
        eprintln!("history: could not remove old database backups: {e}");
    }
    r
}

/// A database backup lives this long at most.
const BACKUP_DAYS: u64 = 7;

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

/// Delete every visit in [from, to) (ms), then fix each page they belonged to (see `fixup`): a page
/// visited at 09:00 and 11:30 keeps its 09:00 visit when the last hour is cleared at 11:45. A page
/// with no visits left goes. (A row with no visit rows at all, which only a hand-made database has,
/// goes when its last time is in the range.) The whole range (0 to the end) is a full clear.
/// Returns the rows touched.
pub fn delete_range(c: &Connection, from_ms: i64, to_ms: i64) -> rusqlite::Result<usize> {
    if from_ms <= 0 && to_ms == i64::MAX {
        return clear(c);
    }
    let tx = c.unchecked_transaction()?;
    let mut gone = tx.execute(
        "DELETE FROM history WHERE last_visit_ms >= ?1 AND last_visit_ms < ?2 AND NOT EXISTS (SELECT 1 FROM visits WHERE url_id = history.id)",
        params![from_ms, to_ms],
    )?;
    let hit: Vec<(i64, i64)> = {
        let mut st = tx.prepare("SELECT url_id, count(*) FROM visits WHERE at_ms >= ?1 AND at_ms < ?2 GROUP BY url_id")?;
        let rows = st.query_map(params![from_ms, to_ms], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    gone += tx.execute("DELETE FROM visits WHERE at_ms >= ?1 AND at_ms < ?2", params![from_ms, to_ms])?;
    for (url_id, n) in hit {
        fixup(&tx, url_id, n)?;
    }
    tx.commit()?;
    Ok(gone)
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
        #[cfg(unix)]
        if libc::localtime_r(&t, &mut tm).is_null() {
            return None;
        }
        #[cfg(windows)]
        if libc::localtime_s(&mut tm, &t) != 0 {
            return None;
        }
        let midnight = |add_days: i32| {
            let mut m = tm;
            (m.tm_hour, m.tm_min, m.tm_sec, m.tm_isdst) = (0, 0, 0, -1);
            m.tm_mday += add_days;
            #[cfg(unix)]
            let r = libc::mktime(&mut m);
            // The C runtime's 64-bit mktime (Windows' libc crate has no `mktime`).
            #[cfg(windows)]
            let r = {
                extern "C" {
                    fn _mktime64(t: *mut libc::tm) -> i64;
                }
                _mktime64(&mut m)
            };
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
    Visit { url: String, transition: &'static str },
    /// Drop old visits (see `expire`).
    Expire,
    DeleteVisit { id: i64, url_id: i64, at_ms: i64, done: Sender<Result<(), String>> },
    Title { url: String, title: String },
    Delete { id: i64, url: Option<String>, done: Sender<Result<(), String>> },
    Clear { done: Sender<Result<(), String>> },
    /// `backups`: also remove the database backups now (Clear Browsing Data).
    DeleteRange { from_ms: i64, to_ms: i64, backups: bool, done: Sender<Result<(), String>> },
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
                Job::Delete { done, .. } | Job::Clear { done } | Job::DeleteRange { done, .. } | Job::DeleteVisit { done, .. } => {
                    let _ = done.send(result);
                }
                Job::Flush { done } => {
                    let _ = done.send(());
                }
                Job::Visit { .. } | Job::Title { .. } | Job::Expire => {}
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
            let dir = app.try_state::<crate::db::DataDir>().map(|d| d.0.clone());
            db.run(|c| Ok(apply(c, dir.as_deref(), job))).and_then(|r| r)
        })
    })
}

/// One job on the connection. After any delete the old database backups go too (they hold the
/// deleted history); if they cannot be removed the job reports it.
fn apply(c: &Connection, dir: Option<&std::path::Path>, job: &Job) -> Result<(), String> {
    // Backups hold old history: Clear all and Clear Browsing Data remove them now; a single visit, page,
    // day or range delete leaves them (they go by age, see `Job::Expire`).
    let backups_now = matches!(job, Job::Clear { .. } | Job::DeleteRange { backups: true, .. });
    match job {
        Job::Visit { url, transition } => visit_now(c, url, transition, now_ms()),
        Job::Title { url, title } => set_title(c, url, title).map(|_| ()),
        Job::Delete { id, url, .. } => delete_matching(c, *id, url.as_deref()).map(|_| ()),
        Job::Clear { .. } => clear(c).map(|_| ()),
        Job::DeleteRange { from_ms, to_ms, .. } => delete_range(c, *from_ms, *to_ms).map(|_| ()),
        Job::DeleteVisit { id, url_id, at_ms, .. } => delete_visit(c, *id, *url_id, *at_ms).map(|_| ()),
        Job::Expire => expire_job(c, dir, now_ms()),
        Job::Flush { .. } => Ok(()),
    }
    .map_err(|e| e.to_string())?;
    if let Some(dir) = dir {
        if backups_now {
            remove_backups(dir, None).map_err(|e| format!("History is deleted, but old database backups could not be removed: {e}"))?;
        }
    }
    Ok(())
}

fn enqueue_lossy(app: &AppHandle, job: Job) {
    if queue(app).try_send(job).is_err() {
        eprintln!("history: queue full, a visit was dropped");
    }
}

/// A page committed. Called from the page-load event.
pub fn visit(app: &AppHandle, url: &str, transition: &'static str) {
    if recordable(url) && now_ms() > 0 {
        enqueue_lossy(app, Job::Visit { url: url.to_string(), transition });
        // Every 1000th visit, old visits are trimmed (there is no timer).
        if VISITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % EXPIRE_EVERY == EXPIRE_EVERY - 1 {
            enqueue_lossy(app, Job::Expire);
        }
    }
}

static VISITS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// At start: trim old visits once.
pub fn start(app: &AppHandle) {
    enqueue_lossy(app, Job::Expire);
}

/// Delete one visit, in order with the other jobs. Waits for the worker.
pub fn delete_visit_job(app: &AppHandle, id: i64, url_id: i64, at_ms: i64) -> Result<(), String> {
    let (done, rx) = channel();
    queue(app).send(Job::DeleteVisit { id, url_id, at_ms, done }).map_err(|_| "history is shutting down".to_string())?;
    rx.recv().map_err(|_| "history is shutting down".to_string())?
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
    queue(app).send(Job::DeleteRange { from_ms, to_ms, backups: false, done }).map_err(|_| "history is shutting down".to_string())?;
    rx.recv().map_err(|_| "history is shutting down".to_string())?
}

/// Delete every row last visited at or after `since_ms` (0 is everything), in order with the visits.
pub fn clear_since(app: &AppHandle, since_ms: i64) -> Result<(), String> {
    let (done, rx) = channel();
    queue(app).send(Job::DeleteRange { from_ms: since_ms, to_ms: i64::MAX, backups: true, done }).map_err(|_| "history is shutting down".to_string())?;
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


    fn visits_of(c: &Connection) -> Vec<(i64, String)> {
        let mut st = c.prepare("SELECT v.at_ms, h.url FROM visits v JOIN history h ON h.id = v.url_id ORDER BY v.at_ms, v.id").unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(|r| r.unwrap()).collect()
    }

    fn url_id(c: &Connection, url: &str) -> i64 {
        c.query_row("SELECT id FROM history WHERE url = ?1", [url], |r| r.get(0)).unwrap()
    }

    #[test]
    fn record_adds_visit_row() {
        let c = db();
        record_as(&c, "https://a.test/", "A", 10, "typed").unwrap();
        record_as(&c, "https://a.test/", "", 20, "reload").unwrap();
        record_as(&c, "https://a.test/", "", 30, "nonsense").unwrap(); // unknown kind is a link
        let kinds: Vec<String> = c.prepare("SELECT transition FROM visits ORDER BY at_ms").unwrap().query_map([], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect();
        assert_eq!(kinds, ["typed", "reload", "link"]);
        let rows = list(&c, "").unwrap();
        assert_eq!((rows.len(), rows[0].visit_count, rows[0].last_visit_ms), (1, 3, 30), "per-URL row kept working");
        assert!(c.execute("INSERT INTO visits (url_id, at_ms, transition) VALUES (1, 1, 'bad')", []).is_err(), "the table refuses a bad kind");
    }

    #[test]
    fn backfill_one_visit_per_row() {
        // Build a v6 database by hand, add rows, then let the real migration run on it.
        let dir = std::env::temp_dir().join(format!("iron-hist-backfill-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("browser.db");
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch(
                "CREATE TABLE history (id INTEGER PRIMARY KEY, url TEXT NOT NULL UNIQUE, title TEXT NOT NULL, visit_count INTEGER NOT NULL, last_visit_ms INTEGER NOT NULL);
                 INSERT INTO history VALUES (1, 'https://a.test/', '', 5, 100), (2, 'https://b.test/', '', 1, 200);",
            )
            .unwrap();
            c.execute_batch(MIGRATION).unwrap();
            assert_eq!(visits_of(&c), [(100, "https://a.test/".to_string()), (200, "https://b.test/".to_string())]);
            let kinds: i64 = c.query_row("SELECT count(*) FROM visits WHERE transition = 'link'", [], |r| r.get(0)).unwrap();
            assert_eq!(kinds, 2);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_visit_exact_and_fixup() {
        let c = db();
        for t in [10, 20, 30] {
            record(&c, "https://a.test/", "", t).unwrap();
        }
        let id = url_id(&c, "https://a.test/");
        let v: i64 = c.query_row("SELECT id FROM visits WHERE at_ms = 30", [], |r| r.get(0)).unwrap();
        assert_eq!(delete_visit(&c, v, id, 29).unwrap(), 0, "wrong time");
        assert_eq!(delete_visit(&c, v, id + 1, 30).unwrap(), 0, "wrong page");
        assert_eq!(delete_visit(&c, v + 100, id, 30).unwrap(), 0, "wrong id");
        assert_eq!(visits_of(&c).len(), 3);
        assert_eq!(delete_visit(&c, v, id, 30).unwrap(), 1);
        let r = &list(&c, "").unwrap()[0];
        assert_eq!((r.visit_count, r.last_visit_ms), (2, 20), "last time follows the latest remaining visit");
    }

    #[test]
    fn delete_last_visit_drops_row() {
        let c = db();
        record(&c, "https://a.test/", "", 10).unwrap();
        let id = url_id(&c, "https://a.test/");
        let v: i64 = c.query_row("SELECT id FROM visits", [], |r| r.get(0)).unwrap();
        delete_visit(&c, v, id, 10).unwrap();
        assert!(list(&c, "").unwrap().is_empty());
    }

    #[test]
    fn range_keeps_earlier_visit() {
        let c = db();
        let h = 3_600_000;
        record(&c, "https://a.test/", "", 9 * h).unwrap();
        record(&c, "https://a.test/", "", 11 * h + h / 2).unwrap();
        record(&c, "https://b.test/", "", 11 * h + 40 * 60_000).unwrap();
        delete_range(&c, 11 * h + 45 * 60_000 - h, i64::MAX).unwrap(); // last hour at 11:45
        let rows = list(&c, "").unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].url.as_str(), rows[0].last_visit_ms, rows[0].visit_count), ("https://a.test/", 9 * h, 1));
        assert_eq!(visits_of(&c).len(), 1);
    }

    #[test]
    fn range_drops_visitless_legacy_row() {
        let c = db();
        let ins = |u: &str, n: i64, t: i64| c.execute("INSERT INTO history (url, title, visit_count, last_visit_ms) VALUES (?1, '', ?2, ?3)", params![u, n, t]).unwrap();
        ins("https://old.test/", 3, 500);
        ins("https://older.test/", 1, 50);
        delete_range(&c, 100, 1000).unwrap();
        let urls: Vec<String> = list(&c, "").unwrap().into_iter().map(|e| e.url).collect();
        assert_eq!(urls, ["https://older.test/"], "in range goes, out of range stays");
        delete_range(&c, 0, i64::MAX).unwrap();
        assert!(list(&c, "").unwrap().is_empty(), "the whole range is a full clear");
    }

    #[test]
    fn last_visit_delete_removes_the_page_and_no_time_is_made_up() {
        // A migrated page: 5 visits counted, one backfilled visit row. Older times were never stored.
        let c = db();
        c.execute("INSERT INTO history (url, title, visit_count, last_visit_ms) VALUES ('https://m.test/', 'M', 5, 1000)", []).unwrap();
        c.execute("INSERT INTO visits (url_id, at_ms, transition) SELECT id, 1000, 'link' FROM history", []).unwrap();
        let id = url_id(&c, "https://m.test/");
        let v: i64 = c.query_row("SELECT id FROM visits", [], |r| r.get(0)).unwrap();
        assert_eq!(delete_visit(&c, v, id, 1000).unwrap(), 1);
        assert!(list(&c, "").unwrap().is_empty(), "no visits left, so no page row");
        // By a range, and with two pages: every surviving row's time is a real visit time.
        for t in [100, 200, 300] {
            record(&c, "https://r.test/", "", t).unwrap();
        }
        record(&c, "https://s.test/", "", 250).unwrap();
        delete_range(&c, 150, 280).unwrap();
        let rows = list(&c, "").unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].url.as_str(), rows[0].last_visit_ms, rows[0].visit_count), ("https://r.test/", 300, 2));
        let times: Vec<i64> = visits_of(&c).iter().map(|v| v.0).collect();
        assert!(list(&c, "").unwrap().iter().all(|r| times.contains(&r.last_visit_ms)), "every page time is a visit time");
    }

    #[test]
    fn expire_keeps_url_rows() {
        let c = db();
        record(&c, "https://a.test/", "", 10).unwrap();
        record(&c, "https://a.test/", "", 5_000).unwrap();
        record(&c, "https://b.test/", "", 20).unwrap();
        assert_eq!(expire_with(&c, 100, 300_000).unwrap(), 2);
        assert_eq!(visits_of(&c).len(), 1);
        assert_eq!(expire_with(&c, 10_000, 300_000).unwrap(), 1);
        assert!(visits_of(&c).is_empty());
        let rows = list(&c, "").unwrap();
        assert_eq!(rows.len(), 2, "pages stay, searchable");
        let a = rows.iter().find(|r| r.url == "https://a.test/").unwrap();
        assert_eq!((a.visit_count, a.last_visit_ms), (2, 5_000), "real count and time, nothing moved");
        // A page with no visits is deleted only by a range that holds its real last time.
        delete_range(&c, 0, 1_000).unwrap();
        assert_eq!(list(&c, "").unwrap().len(), 1);
        delete_range(&c, 1_000, 10_000).unwrap();
        assert!(list(&c, "").unwrap().is_empty());
    }

    #[test]
    fn clock_back_or_zero_skips_expiry_and_backup_removal() {
        let dir = std::env::temp_dir().join(format!("iron-hist-clock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let bak = dir.join("browser.db.v5.bak");
        std::fs::write(&bak, b"x").unwrap();
        let old = std::time::SystemTime::now() - Duration::from_secs(9 * 86_400);
        std::fs::File::options().write(true).open(&bak).unwrap().set_modified(old).unwrap();
        let c = db();
        let day = 86_400_000;
        record(&c, "https://old.test/", "", 1_000).unwrap();
        record(&c, "https://new.test/", "", 200 * day).unwrap();
        expire_job(&c, Some(&dir), 200 * day - day / 2).unwrap(); // the clock is earlier than the newest visit (by under a day)
        expire_job(&c, Some(&dir), 0).unwrap(); // reads 0
        assert_eq!((visits_of(&c).len(), bak.exists()), (2, true), "nothing trimmed, backup kept");
        expire_job(&c, Some(&dir), 201 * day).unwrap(); // a sane clock: the 1 000 ms visit is over 90 days old
        assert_eq!((visits_of(&c).len(), bak.exists()), (1, false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_cap_runs_even_when_the_clock_is_wrong() {
        let c = db();
        for t in 1..=5 {
            record(&c, &format!("https://s{t}.test/"), "", t * 1000).unwrap();
        }
        // The clock is behind every visit (and 0): no age trim, but the cap still trims. Cap 300 000 here, so
        // test the function the job uses with a small cap.
        assert!(!clock_ok(&c, 10).unwrap() && !clock_ok(&c, 0).unwrap());
        assert_eq!(expire_with(&c, i64::MIN, 2).unwrap(), 3);
        assert_eq!(visits_of(&c).iter().map(|v| v.0).collect::<Vec<_>>(), [4000, 5000]);
        expire_job(&c, None, 0).unwrap(); // does not panic, and nothing else goes at the real cap
        assert_eq!(visits_of(&c).len(), 2);
    }

    #[test]
    fn a_future_stamped_visit_does_not_stop_upkeep() {
        let c = db();
        let day = 86_400_000;
        let now = 400 * day;
        record(&c, "https://old.test/", "", 1_000).unwrap();
        record(&c, "https://future.test/", "", now + 30 * day).unwrap(); // far ahead of now
        assert!(clock_ok(&c, now).unwrap(), "a visit more than a day ahead is ignored");
        record(&c, "https://soon.test/", "", now + day / 2).unwrap(); // within a day: the clock may have gone back
        assert!(!clock_ok(&c, now).unwrap());
        expire_job(&c, None, now).unwrap();
        assert_eq!(visits_of(&c).len(), 3, "no age trim while the clock looks back");
        let ids: Vec<i64> = c.prepare("SELECT id FROM visits WHERE at_ms = ?1").unwrap().query_map([now + day / 2], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect();
        c.execute("DELETE FROM visits WHERE id = ?1", [ids[0]]).unwrap();
        expire_job(&c, None, now).unwrap();
        let kept: Vec<String> = visits_of(&c).into_iter().map(|v| v.1).collect();
        assert_eq!(kept, ["https://future.test/"], "the old visit went");
    }

    #[test]
    fn a_zero_clock_records_nothing() {
        let c = db();
        visit_now(&c, "https://a.test/", "link", 0).unwrap();
        assert!(list(&c, "").unwrap().is_empty() && visits_of(&c).is_empty());
        visit_now(&c, "https://a.test/", "link", 5).unwrap();
        assert_eq!(visits_of(&c).len(), 1);
    }

    #[test]
    fn cap_trims_oldest() {
        let c = db();
        for t in 1..=10 {
            record(&c, &format!("https://s{t}.test/"), "", t).unwrap();
        }
        assert_eq!(expire_with(&c, 0, 4).unwrap(), 6);
        assert_eq!(visits_of(&c).iter().map(|v| v.0).collect::<Vec<_>>(), [7, 8, 9, 10]);
        assert_eq!(expire_with(&c, 0, 4).unwrap(), 0);
        assert_eq!(list(&c, "").unwrap().len(), 10, "pages stay");
    }

    #[test]
    fn reused_id_has_no_stale_visits() {
        let c = db();
        record(&c, "https://a.test/", "", 10).unwrap();
        let id = url_id(&c, "https://a.test/");
        assert_eq!(delete(&c, id).unwrap(), 1);
        assert!(visits_of(&c).is_empty(), "the page's visits went with it");
        record(&c, "https://b.test/", "", 20).unwrap();
        assert_eq!(url_id(&c, "https://b.test/"), id, "SQLite reused the id");
        assert_eq!(visits_of(&c), [(20, "https://b.test/".to_string())]);
        clear(&c).unwrap();
        assert!(visits_of(&c).is_empty());
    }

    #[test]
    fn list_visits_pages_newest_first() {
        let c = db();
        for t in 1..=5 {
            record(&c, "https://a.test/", "", t % 3).unwrap(); // ties on time
        }
        let all = list_visits(&c, None).unwrap();
        assert_eq!(all.len(), 5);
        assert!(all.windows(2).all(|w| (w[0].at_ms, w[0].id) > (w[1].at_ms, w[1].id)));
        let second = list_visits(&c, Some((all[1].at_ms, all[1].id))).unwrap();
        assert_eq!(second.iter().map(|v| v.id).collect::<Vec<_>>(), all[2..].iter().map(|v| v.id).collect::<Vec<_>>());
    }

    #[test]
    fn backups_removed_by_clears_and_by_age_only() {
        let dir = std::env::temp_dir().join(format!("iron-hist-bak-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let touch = |n: &str| std::fs::write(dir.join(n), b"x").unwrap();
        let names = ["browser.db.v5.bak", "browser.db.v12.bak", "browser.db.v5.bak.tmp"];
        let keep = ["browser.db", "browser.db-wal", "browser.db.v.bak", "browser.db.v5.bakk", "browser.db.vx.bak", "other.v5.bak"];
        let c = db();
        record(&c, "https://a.test/", "", 10).unwrap();
        for n in names.iter().chain(&keep) {
            touch(n);
        }
        let (done, _rx) = channel();
        let job = |i: usize| match i {
            0 => Job::Visit { url: "https://b.test/".into(), transition: "link" },
            1 => Job::Delete { id: 1, url: None, done: done.clone() },
            2 => Job::DeleteRange { from_ms: 0, to_ms: 5, backups: false, done: done.clone() },
            3 => Job::DeleteVisit { id: 1, url_id: 1, at_ms: 10, done: done.clone() },
            4 => Job::Expire, // fresh files are younger than 7 days
            5 => Job::DeleteRange { from_ms: 0, to_ms: i64::MAX, backups: true, done: done.clone() },
            _ => Job::Clear { done: done.clone() },
        };
        for i in 0..5 {
            apply(&c, Some(&dir), &job(i)).unwrap();
            assert!(names.iter().all(|n| dir.join(n).exists()), "job {i} left the backups alone");
        }
        // Old enough: Expire removes them (and only them).
        let old = std::time::SystemTime::now() - Duration::from_secs(8 * 86_400);
        for n in names {
            std::fs::File::options().write(true).open(dir.join(n)).unwrap().set_modified(old).unwrap();
        }
        touch("browser.db.v9.bak"); // a fresh one stays
        apply(&c, Some(&dir), &Job::Expire).unwrap();
        assert!(names.iter().all(|n| !dir.join(n).exists()) && dir.join("browser.db.v9.bak").exists());
        assert!(keep.iter().all(|n| dir.join(n).exists()));
        // Clear all and Clear Browsing Data remove them at once.
        for i in [5, 6] {
            touch("browser.db.v5.bak");
            apply(&c, Some(&dir), &job(i)).unwrap();
            assert!(!dir.join("browser.db.v5.bak").exists() && !dir.join("browser.db.v9.bak").exists(), "job {i}");
            touch("browser.db.v9.bak");
        }
        assert!(keep.iter().all(|n| dir.join(n).exists()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_backup_removal_error_is_kept() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("iron-hist-baderr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("browser.db.v5.bak"), b"x").unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap(); // cannot unlink inside
        let c = db();
        record(&c, "https://a.test/", "", 10).unwrap();
        let (done, _rx) = channel();
        let r = apply(&c, Some(&dir), &Job::Clear { done });
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let still = dir.join("browser.db.v5.bak").exists();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(list(&c, "").unwrap().is_empty(), "the history itself was cleared");
        assert!(still && r.as_ref().is_err_and(|e| e.contains("could not be removed")), "the error comes back: {r:?}");
    }

    #[test]
    fn page_delete_needs_the_address_to_match() {
        let c = db();
        record(&c, "https://a.test/", "", 10).unwrap();
        let id = url_id(&c, "https://a.test/");
        assert_eq!(delete_matching(&c, id, Some("https://other.test/")).unwrap(), 0, "a reused id with another address");
        assert_eq!(delete_matching(&c, id, Some("https://a.test/")).unwrap(), 1);
        assert!(visits_of(&c).is_empty());
    }

    #[test]
    fn one_worker_applies_everything_in_order() {
        let conn = std::sync::Arc::new(std::sync::Mutex::new(db()));
        let c = conn.clone();
        let tx = start_worker(move |job| {
            let c = c.lock().unwrap();
            match job {
                Job::Visit { url, .. } => record(&c, url, "", 1),
                Job::Clear { .. } => clear(&c).map(|_| ()),
                Job::Delete { id, .. } => delete(&c, *id).map(|_| ()),
                _ => Ok(()),
            }
            .map_err(|e| e.to_string())
        });
        tx.send(Job::Visit { url: "https://old.test/".into(), transition: "link" }).unwrap();
        let (done, rx) = channel();
        tx.send(Job::Clear { done }).unwrap();
        tx.send(Job::Visit { url: "https://new.test/".into(), transition: "link" }).unwrap();
        assert!(rx.recv().unwrap().is_ok());
        drain_queue(&tx, Duration::from_secs(2));
        let rows = list(&conn.lock().unwrap(), "").unwrap();
        assert_eq!(rows.iter().map(|r| r.url.as_str()).collect::<Vec<_>>(), ["https://new.test/"], "the old visit cannot come back after the clear");
    }
}

/// Schema step 7: one row per visit. CASCADE is right here: history ids are reused, so a deleted page's
/// visits must never attach to a new page. The backfill gives every existing page one "link" visit at
/// its last visit time. Additive only: `history` is not changed.
pub const MIGRATION: &str = "CREATE TABLE visits (id INTEGER PRIMARY KEY AUTOINCREMENT,
  url_id INTEGER NOT NULL REFERENCES history(id) ON DELETE CASCADE, at_ms INTEGER NOT NULL,
  transition TEXT NOT NULL CHECK (transition IN ('link','typed','bookmark','reload','back_forward')));
CREATE INDEX visits_at ON visits(at_ms);
CREATE INDEX visits_url ON visits(url_id);
INSERT INTO visits (url_id, at_ms, transition) SELECT id, last_visit_ms, 'link' FROM history;";
