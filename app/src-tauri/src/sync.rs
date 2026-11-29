// Sync v1 (docs/SYNC-SPEC.md): bookmarks only, over a plain folder (iCloud Drive by default).
// Every bookmark state is a version with a random id. Two sets only grow: versions and removed
// versions. A bookmark shows if it has a version that is not removed. Joining is a union, so order,
// gaps, duplicates and missing files cannot change the result, and a missing file deletes nothing.
// Local changes are recorded at the two write paths (bookmarks.rs) in the same transaction as the
// row, published through a durable outbox, and never rewritten. Nothing is ever deleted from the
// folder: Compact moves files into the profile's sync/archive. This file has no Tauri code; the
// worker, menu and alerts are in sync_app.rs.
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::bookmarks::{self, MAX_BOOKMARKS};
use crate::db::Db;

pub const FORMAT: u32 = 1;
/// Largest sync file read (checked with stat first, and again while reading).
pub const MAX_FILE: u64 = 8 * 1024 * 1024;
/// Most live versions of one address (concurrent renames stay until the next edit).
pub const MAX_LIVE_PER_URL: usize = 32;
/// Most names in the folder before sync pauses and asks for a Compact (counted before any read).
pub const MAX_NAMES: usize = 50_000;
/// Most new bytes one run (or the check view) reads: checked on the listed sizes before any read,
/// and again on the bytes read. Files are read one at a time and only their checked items are kept,
/// so a run holds at most this much data plus one file. Over it, sync pauses and asks for a Compact.
pub const RUN_BYTES: u64 = 32 * 1024 * 1024;
/// Most items (versions plus removed versions) one run keeps in memory.
pub const RUN_ITEMS: usize = 200_000;
/// A join removing more than this many bookmarks, and more than 10 percent, waits for Ali.
const HOLD_OVER: usize = 25;
/// Backups kept in sync/backup (older ones are removed).
const BACKUPS: usize = 10;
/// A publication stays well under MAX_FILE; more ops go in the next one.
const PUB_BYTES: usize = 6 * 1024 * 1024;
const GROUP_FILE: &str = "group.json";
const MAX_MAC: usize = 64;

// ---------- the file format ----------

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Version {
    pub url: String,
    pub vid: String,
    pub title: String,
    pub created_ms: i64,
    pub counter: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
pub struct Removed {
    pub url: String,
    pub vid: String,
}

/// The bytes the sha256 covers: every field but the hash, in this order.
#[derive(Serialize)]
struct Body<'a> {
    format: u32,
    group: &'a str,
    replica: &'a str,
    mac: &'a str,
    kind: &'a str,
    versions: &'a [Version],
    removed: &'a [Removed],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OnDisk {
    format: u32,
    group: String,
    replica: String,
    mac: String,
    kind: String,
    versions: Vec<Version>,
    removed: Vec<Removed>,
    sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupFile {
    format: u32,
    group: String,
}

/// A whole sync file that passed `validate`.
#[derive(Debug, Clone)]
pub struct Parsed {
    pub versions: Vec<Version>,
    pub removed: Vec<Removed>,
}

pub fn sha_hex(b: &[u8]) -> String {
    hex(&Sha256::digest(b))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn is_id(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// 16 random bytes as 32 hex characters.
pub fn new_id() -> String {
    let mut b = [0u8; 16];
    #[cfg(target_os = "macos")]
    // SAFETY: the buffer is valid for 16 bytes.
    unsafe {
        libc::arc4random_buf(b.as_mut_ptr().cast(), b.len())
    };
    // shortcut: not a crypto source off the Mac (ids only need to be unique); use the OS RNG in 2c.
    #[cfg(not(target_os = "macos"))]
    {
        use std::hash::{BuildHasher, Hasher};
        for half in b.chunks_mut(8) {
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
            half.copy_from_slice(&h.finish().to_le_bytes());
        }
    }
    hex(&b)
}

/// The bytes of a sync file and the sha256 of those whole bytes.
pub fn encode(group: &str, replica: &str, mac: &str, kind: &str, versions: &[Version], removed: &[Removed]) -> (Vec<u8>, String) {
    let body = Body { format: FORMAT, group, replica, mac, kind, versions, removed };
    let mut bytes = serde_json::to_vec(&body).expect("plain data serializes");
    let sha = sha_hex(&bytes);
    bytes.pop(); // the closing brace
    bytes.extend_from_slice(format!(",\"sha256\":\"{sha}\"}}").as_bytes());
    let whole = sha_hex(&bytes);
    (bytes, whole)
}

/// Check a whole file before any of it is used. One bad item rejects the file.
pub fn validate(bytes: &[u8], group: &str) -> Result<Parsed, String> {
    if bytes.len() as u64 > MAX_FILE {
        return Err("too big".into());
    }
    let d: OnDisk = serde_json::from_slice(bytes).map_err(|_| "not a sync file".to_string())?;
    if d.format > FORMAT {
        return Err("made by a newer Iron".into());
    }
    if d.format != FORMAT {
        return Err("unknown format".into());
    }
    if d.group != group {
        return Err("from another sync group".into());
    }
    if !is_id(&d.replica) {
        return Err("bad replica id".into());
    }
    if d.mac.chars().count() > MAX_MAC || bookmarks::valid("https://mac.invalid/", &d.mac).is_err() {
        return Err("bad Mac name".into());
    }
    if d.kind != "delta" && d.kind != "snapshot" {
        return Err("unknown kind".into());
    }
    let body = Body { format: d.format, group: &d.group, replica: &d.replica, mac: &d.mac, kind: &d.kind, versions: &d.versions, removed: &d.removed };
    let canonical = serde_json::to_vec(&body).map_err(|_| "not a sync file".to_string())?;
    #[cfg(feature = "selftest")]
    let skip = control("validation");
    #[cfg(not(feature = "selftest"))]
    let skip = false;
    if sha_hex(&canonical) != d.sha256 {
        return Err("checksum does not match".into());
    }
    if !skip {
        for v in &d.versions {
            if bookmarks::valid(&v.url, &v.title).is_err() || !is_id(&v.vid) || !(0..=100_000_000_000_000).contains(&v.created_ms) || !(0..=(1i64 << 53)).contains(&v.counter) {
                return Err(format!("bad bookmark item ({})", short(&v.url)));
            }
        }
        for r in &d.removed {
            if bookmarks::valid(&r.url, "").is_err() || !is_id(&r.vid) {
                return Err(format!("bad removal item ({})", short(&r.url)));
            }
        }
        let gone: BTreeSet<(&str, &str)> = d.removed.iter().map(|r| (r.url.as_str(), r.vid.as_str())).collect();
        let mut per: BTreeMap<&str, usize> = BTreeMap::new();
        for v in &d.versions {
            if !gone.contains(&(v.url.as_str(), v.vid.as_str())) {
                *per.entry(&v.url).or_default() += 1;
            }
        }
        if per.values().any(|&n| n > MAX_LIVE_PER_URL) {
            return Err("too many versions of one address".into());
        }
    }
    if clash_guard() {
        let mut ids: BTreeMap<(&str, &str), &Version> = BTreeMap::new();
        for v in &d.versions {
            if ids.insert((&v.url, &v.vid), v).is_some_and(|o| o != v) {
                return Err(format!("two different versions with one id ({})", short(&v.url)));
            }
        }
    }
    Ok(Parsed { versions: d.versions, removed: d.removed })
}

/// An address cut short for a status line.
fn short(s: &str) -> String {
    let t: String = s.chars().take(60).collect();
    if t.len() < s.len() {
        format!("{t}\u{2026}")
    } else {
        t
    }
}

fn lower_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A file name Iron reads from the folder: `<replica>.<n>.<8 hex>.json`, as every Iron writes them,
/// or a sync tool's copy of one (`... 2.json`). Anything else (group.json, "group 2.json", other
/// apps' files) is ignored: never read, never shown, and it never blocks Compact. So a name shown in
/// a status or alert is plain hex and digits.
pub fn sync_name(n: &str) -> bool {
    let Some(stem) = n.strip_suffix(".json") else { return false };
    let stem = match stem.rsplit_once(' ') {
        Some((s, d)) if (1..=3).contains(&d.len()) && d.bytes().all(|b| b.is_ascii_digit()) => s,
        _ => stem,
    };
    let mut part = stem.split('.');
    match (part.next(), part.next(), part.next(), part.next()) {
        (Some(r), Some(num), Some(x), None) => is_id(r) && (1..=19).contains(&num.len()) && num.bytes().all(|b| b.is_ascii_digit()) && lower_hex(x, 8),
        _ => false,
    }
}

// ---------- the pure state: two growing sets ----------

/// (counter, version id): the higher one gives the title shown.
fn rank(v: &Version) -> (i64, &str) {
    (v.counter, v.vid.as_str())
}

#[derive(Default, Clone, Debug, PartialEq)]
pub struct State {
    pub versions: BTreeMap<(String, String), Version>,
    pub removed: BTreeSet<(String, String)>,
}

impl State {
    pub fn join(&mut self, versions: &[Version], removed: &[Removed]) {
        for v in versions {
            self.versions.entry((v.url.clone(), v.vid.clone())).or_insert_with(|| v.clone());
        }
        for r in removed {
            self.removed.insert((r.url.clone(), r.vid.clone()));
        }
    }

    #[cfg(test)]
    pub fn join_state(&mut self, o: &State) {
        for (k, v) in &o.versions {
            self.versions.entry(k.clone()).or_insert_with(|| v.clone());
        }
        self.removed.extend(o.removed.iter().cloned());
    }

    fn is_live(&self, v: &Version) -> bool {
        !self.removed.contains(&(v.url.clone(), v.vid.clone()))
    }

    /// The bookmark each address shows: its live version with the highest (counter, id).
    pub fn shown(&self) -> BTreeMap<String, Version> {
        let mut out: BTreeMap<String, Version> = BTreeMap::new();
        for v in self.versions.values().filter(|v| self.is_live(v)) {
            match out.get(&v.url) {
                Some(o) if rank(o) >= rank(v) => {}
                _ => {
                    out.insert(v.url.clone(), v.clone());
                }
            }
        }
        out
    }

    /// A version held here under the same id with other contents (a damaged or altered file).
    pub fn clashes(&self, vs: &[Version]) -> bool {
        clash_guard() && vs.iter().any(|v| self.versions.get(&(v.url.clone(), v.vid.clone())).is_some_and(|o| o != v))
    }

    pub fn live_of(&self, url: &str) -> Vec<&Version> {
        self.versions.range((url.to_string(), String::new())..).take_while(|((u, _), _)| u == url).map(|(_, v)| v).filter(|v| self.is_live(v)).collect()
    }

    pub fn has_removals(&self, url: &str) -> bool {
        self.removed.range((url.to_string(), String::new())..).next().is_some_and(|(u, _)| u == url)
    }

    /// First 8 hex of sha256 over the sorted live versions and removed versions. Two Macs with the
    /// same code hold the same sync state (Compact asks Ali to compare it).
    pub fn code(&self) -> String {
        let mut h = Sha256::new();
        for v in self.versions.values().filter(|v| self.is_live(v)) {
            h.update(format!("v\t{}\t{}\t{}\t{}\t{}\n", v.url, v.vid, v.title, v.created_ms, v.counter).as_bytes());
        }
        for (u, id) in &self.removed {
            h.update(format!("r\t{u}\t{id}\n").as_bytes());
        }
        hex(&h.finalize())[..8].to_string()
    }
}

// ---------- local state in browser.db ----------

pub const MIGRATION: &str = r#"
    CREATE TABLE sync_meta (
        one INTEGER PRIMARY KEY CHECK (one = 1),
        grp TEXT NOT NULL,
        folder TEXT NOT NULL,
        replica TEXT NOT NULL,
        mac TEXT NOT NULL,
        counter INTEGER NOT NULL,
        next_n INTEGER NOT NULL,
        last_op INTEGER NOT NULL,
        identity TEXT NOT NULL,
        enabled INTEGER NOT NULL,
        checking TEXT,
        stall TEXT
    );
    CREATE TABLE sync_versions (
        url TEXT NOT NULL,
        vid TEXT NOT NULL,
        title TEXT NOT NULL,
        created_ms INTEGER NOT NULL,
        counter INTEGER NOT NULL,
        PRIMARY KEY (url, vid)
    ) WITHOUT ROWID;
    CREATE TABLE sync_removed (
        url TEXT NOT NULL,
        vid TEXT NOT NULL,
        PRIMARY KEY (url, vid)
    ) WITHOUT ROWID;
    CREATE TABLE sync_ops (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        removed INTEGER NOT NULL,
        url TEXT NOT NULL,
        vid TEXT NOT NULL
    );
    CREATE TABLE sync_outbox (
        n INTEGER PRIMARY KEY,
        name TEXT NOT NULL UNIQUE,
        bytes BLOB NOT NULL,
        sha TEXT NOT NULL,
        last_op INTEGER NOT NULL
    );
    CREATE TABLE sync_seen (
        name TEXT PRIMARY KEY,
        sha TEXT NOT NULL
    ) WITHOUT ROWID;
"#;

#[derive(Debug, Clone, PartialEq)]
pub struct Meta {
    pub group: String,
    pub folder: PathBuf,
    pub replica: String,
    pub mac: String,
    pub counter: i64,
    pub next_n: i64,
    pub last_op: i64,
    pub identity: String,
    pub enabled: bool,
    /// Why "Sync needs a check" is open ("join", "identity", "flagged"), or None.
    pub checking: Option<String>,
    /// The file a coordinated read stalled on before the last relaunch (read last).
    pub stall: Option<String>,
}

pub fn meta(c: &Connection) -> rusqlite::Result<Option<Meta>> {
    c.query_row("SELECT grp, folder, replica, mac, counter, next_n, last_op, identity, enabled, checking, stall FROM sync_meta WHERE one = 1", [], |r| {
        Ok(Meta {
            group: r.get(0)?,
            folder: PathBuf::from(r.get::<_, String>(1)?),
            replica: r.get(2)?,
            mac: r.get(3)?,
            counter: r.get(4)?,
            next_n: r.get(5)?,
            last_op: r.get(6)?,
            identity: r.get(7)?,
            enabled: r.get(8)?,
            checking: r.get(9)?,
            stall: r.get(10)?,
        })
    })
    .optional()
}

fn put_meta(c: &Connection, m: &Meta) -> rusqlite::Result<()> {
    c.execute(
        "INSERT OR REPLACE INTO sync_meta (one, grp, folder, replica, mac, counter, next_n, last_op, identity, enabled, checking, stall)
         VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![m.group, m.folder.to_string_lossy(), m.replica, m.mac, m.counter, m.next_n, m.last_op, m.identity, m.enabled, m.checking, m.stall],
    )?;
    Ok(())
}

pub fn is_on(c: &Connection) -> bool {
    meta(c).ok().flatten().is_some_and(|m| m.enabled)
}

/// Sync is still on (Turn Off writes the flag without waiting for a run; a run checks it between files).
fn still_on(env: &Env) -> bool {
    #[cfg(feature = "selftest")]
    if control("offwait") {
        return true;
    }
    env.db.run(|c| Ok(is_on(c))).unwrap_or(false)
}

fn live_vids(c: &Connection, url: &str) -> rusqlite::Result<Vec<(String, String, i64)>> {
    let mut s = c.prepare_cached(
        "SELECT v.vid, v.title, v.counter FROM sync_versions v WHERE v.url = ?1
         AND NOT EXISTS (SELECT 1 FROM sync_removed r WHERE r.url = v.url AND r.vid = v.vid)",
    )?;
    let rows = s.query_map([url], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    rows.collect()
}

fn best_live(c: &Connection, url: &str) -> rusqlite::Result<Option<Version>> {
    c.query_row(
        "SELECT v.url, v.vid, v.title, v.created_ms, v.counter FROM sync_versions v WHERE v.url = ?1
         AND NOT EXISTS (SELECT 1 FROM sync_removed r WHERE r.url = v.url AND r.vid = v.vid)
         ORDER BY v.counter DESC, v.vid DESC LIMIT 1",
        [url],
        |r| Ok(Version { url: r.get(0)?, vid: r.get(1)?, title: r.get(2)?, created_ms: r.get(3)?, counter: r.get(4)? }),
    )
    .optional()
}

fn remove_op(c: &Connection, url: &str, vid: &str) -> rusqlite::Result<()> {
    c.execute("INSERT OR IGNORE INTO sync_removed (url, vid) VALUES (?1, ?2)", params![url, vid])?;
    c.execute("INSERT INTO sync_ops (removed, url, vid) VALUES (1, ?1, ?2)", params![url, vid])?;
    Ok(())
}

/// A new version of `url` made on this Mac, with its op. Returns the new counter.
fn version_op(c: &Connection, url: &str, title: &str, created_ms: i64, counter: i64) -> rusqlite::Result<()> {
    let vid = new_id();
    c.execute("INSERT INTO sync_versions (url, vid, title, created_ms, counter) VALUES (?1, ?2, ?3, ?4, ?5)", params![url, vid, title, created_ms, counter])?;
    c.execute("INSERT INTO sync_ops (removed, url, vid) VALUES (0, ?1, ?2)", params![url, vid])?;
    c.execute("UPDATE sync_meta SET counter = max(counter, ?1) WHERE one = 1", [counter])?;
    Ok(())
}

/// The database version under this id differs from `v` (same rule as State::clashes).
fn clashes(c: &Connection, v: &Version) -> rusqlite::Result<bool> {
    if !clash_guard() {
        return Ok(false);
    }
    let o: Option<(String, i64, i64)> = c
        .query_row("SELECT title, created_ms, counter FROM sync_versions WHERE url = ?1 AND vid = ?2", params![v.url, v.vid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    Ok(o.is_some_and(|(t, created, n)| t != v.title || created != v.created_ms || n != v.counter))
}

/// Why sync pauses on a version id clash (Iron's random ids never repeat, so one file is damaged or altered).
fn clash_text(name: &str) -> String {
    format!("Sync is paused: {name} disagrees with a file joined before (one version id, other contents). One of them is damaged or altered.")
}

fn next_counter(c: &Connection) -> rusqlite::Result<i64> {
    c.query_row("SELECT counter + 1 FROM sync_meta WHERE one = 1", [], |r| r.get(0))
}

/// bookmarks::add with sync on: a new version; a rename also removes the versions this Mac saw.
/// Runs inside the add's transaction.
pub fn record_add(tx: &Transaction, url: &str, title: &str, _at_ms: i64) -> rusqlite::Result<()> {
    if !is_on(tx) {
        return Ok(());
    }
    let live = live_vids(tx, url)?;
    let best = live.iter().max_by(|a, b| (a.2, &a.0).cmp(&(b.2, &b.0)));
    if live.len() == 1 && best.is_some_and(|b| b.1 == title) {
        return Ok(()); // the same bookmark again: nothing changed
    }
    for (vid, _, _) in &live {
        remove_op(tx, url, vid)?;
    }
    let created: i64 = tx.query_row("SELECT created_ms FROM bookmarks WHERE url = ?1", [url], |r| r.get(0))?;
    version_op(tx, url, title, created, next_counter(tx)?)?;
    fault("edit").map_err(|_| rusqlite::Error::InvalidQuery)
}

/// bookmarks::remove with sync on: removal of the versions this Mac saw. Inside the remove's transaction.
pub fn record_remove(tx: &Transaction, url: &str) -> rusqlite::Result<()> {
    if !is_on(tx) {
        return Ok(());
    }
    for (vid, _, _) in live_vids(tx, url)? {
        remove_op(tx, url, &vid)?;
    }
    fault("edit").map_err(|_| rusqlite::Error::InvalidQuery)
}

pub fn load_state(c: &Connection) -> rusqlite::Result<State> {
    let mut st = State::default();
    let mut s = c.prepare("SELECT url, vid, title, created_ms, counter FROM sync_versions")?;
    for v in s.query_map([], |r| Ok(Version { url: r.get(0)?, vid: r.get(1)?, title: r.get(2)?, created_ms: r.get(3)?, counter: r.get(4)? }))? {
        let v = v?;
        st.versions.insert((v.url.clone(), v.vid.clone()), v);
    }
    let mut s = c.prepare("SELECT url, vid FROM sync_removed")?;
    for r in s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))? {
        st.removed.insert(r?);
    }
    Ok(st)
}

fn rows(c: &Connection) -> rusqlite::Result<BTreeMap<String, (String, i64)>> {
    let mut s = c.prepare("SELECT url, title, created_ms FROM bookmarks")?;
    let r = s.query_map([], |r| Ok((r.get::<_, String>(0)?, (r.get::<_, String>(1)?, r.get::<_, i64>(2)?))))?;
    r.collect()
}

fn reset_tables(c: &Connection) -> rusqlite::Result<()> {
    c.execute_batch("DELETE FROM sync_versions; DELETE FROM sync_removed; DELETE FROM sync_ops; DELETE FROM sync_outbox; DELETE FROM sync_seen; DELETE FROM sync_meta;")
}

fn immediate(c: &Connection) -> rusqlite::Result<Transaction<'_>> {
    Transaction::new_unchecked(c, TransactionBehavior::Immediate)
}

// ---------- fault hook (crash tests) ----------

#[cfg(any(test, feature = "selftest"))]
thread_local! {
    /// The boundary to fail at, and whether to abort the process there (a real crash) or return an error.
    pub static FAULT: std::cell::RefCell<Option<(&'static str, bool)>> = const { std::cell::RefCell::new(None) };
}

/// A crash point: in test and selftest builds a test can make this fail or abort the process.
#[cfg(any(test, feature = "selftest"))]
pub fn fault(at: &'static str) -> Result<(), String> {
    match FAULT.with(|f| *f.borrow()) {
        Some((p, abort)) if p == at => {
            if abort {
                // A crash: the process ends here with no cleanup (no Drop, no close). _exit, not
                // abort, so the test leaves no crash report behind.
                eprintln!("sync: fault at {at}, crashing");
                // SAFETY: ends the process; nothing after it runs.
                unsafe { libc::_exit(134) };
            }
            Err(format!("fault at {at}"))
        }
        _ => Ok(()),
    }
}
#[cfg(not(any(test, feature = "selftest")))]
#[inline(always)]
pub fn fault(_: &'static str) -> Result<(), String> {
    Ok(())
}

/// Selftest negative controls: IRON_SYNC_CONTROL=<validation|outbox|restore|compact|digest|clash|budget>
/// turns one guard off.
#[cfg(feature = "selftest")]
pub fn control(name: &str) -> bool {
    std::env::var("IRON_SYNC_CONTROL").is_ok_and(|v| v == name)
}

/// The version id clash checks are on (off only for the "clash" negative control).
fn clash_guard() -> bool {
    #[cfg(feature = "selftest")]
    return !control("clash");
    #[cfg(not(feature = "selftest"))]
    true
}

/// The read budget is on (off only for the "budget" negative control).
fn budget_guard() -> bool {
    #[cfg(feature = "selftest")]
    return !control("budget");
    #[cfg(not(feature = "selftest"))]
    true
}

// ---------- the folder ----------

pub struct Entry {
    pub name: String,
    pub size: u64,
}

/// The shared folder. The app uses `DirFolder` (coordinated on the Mac); tests use a simulated one.
pub trait Folder: Send + Sync {
    /// Regular files (name, size), and the count of names that do not start with a dot (for the
    /// 50,000 cap and the empty-folder check). Stops counting past MAX_NAMES.
    fn list(&self) -> std::io::Result<(Vec<Entry>, usize)>;
    /// Where a file is written before its move into the folder, on the folder's own disk so the
    /// move never crosses volumes. None: the profile's sync/out (the simulated folder in tests).
    fn staging(&self) -> Option<PathBuf> {
        None
    }
    fn read(&self, name: &str) -> std::io::Result<Vec<u8>>;
    /// Move a staged file into the folder as `name`. Never replaces: an existing name is AlreadyExists.
    fn put(&self, staged: &Path, name: &str) -> std::io::Result<()>;
    /// Move `name` out of the folder to `to` (Compact). A name already gone is NotFound.
    fn take(&self, name: &str, to: &Path) -> std::io::Result<()>;
}

/// A real folder. Reads and moves go through NSFileCoordinator on the Mac (mac/syncfs.rs).
pub struct DirFolder {
    pub path: PathBuf,
}

/// The read in progress and when it started, for "Sync stalled" (sync_app.rs).
pub static READING: std::sync::Mutex<Option<(String, std::time::Instant)>> = std::sync::Mutex::new(None);

fn read_capped(p: &Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut o = std::fs::OpenOptions::new();
    o.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut o, libc::O_NOFOLLOW);
    let f = o.open(p)?;
    if !f.metadata()?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    let mut b = Vec::new();
    f.take(MAX_FILE + 1).read_to_end(&mut b)?;
    Ok(b)
}

fn move_excl(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    return crate::mac::syncfs::move_file(from, to);
    #[cfg(not(target_os = "macos"))]
    {
        // shortcut: not atomic no-replace off the Mac (exists check, then rename); fix in Windows 2c.
        if to.exists() {
            return Err(std::io::ErrorKind::AlreadyExists.into());
        }
        std::fs::rename(from, to)
    }
}

impl Folder for DirFolder {
    fn list(&self) -> std::io::Result<(Vec<Entry>, usize)> {
        let (mut out, mut total, mut all) = (vec![], 0, 0);
        for e in std::fs::read_dir(&self.path)? {
            let e = e?;
            all += 1;
            if all > MAX_NAMES {
                return Ok((vec![], MAX_NAMES + 1)); // a huge folder costs no more than this
            }
            if !e.file_name().as_encoded_bytes().starts_with(b".") {
                total += 1;
            }
            let Ok(name) = e.file_name().into_string() else { continue };
            let Ok(m) = e.metadata() else { continue }; // DirEntry::metadata does not follow links
            if m.is_file() {
                out.push(Entry { name, size: m.len() });
            }
        }
        Ok((out, total))
    }

    fn read(&self, name: &str) -> std::io::Result<Vec<u8>> {
        let p = self.path.join(name);
        *READING.lock().unwrap_or_else(|e| e.into_inner()) = Some((name.to_string(), std::time::Instant::now()));
        #[cfg(target_os = "macos")]
        let r = crate::mac::syncfs::read(&p, read_capped);
        #[cfg(not(target_os = "macos"))]
        let r = read_capped(&p);
        *READING.lock().unwrap_or_else(|e| e.into_inner()) = None;
        r
    }

    fn put(&self, staged: &Path, name: &str) -> std::io::Result<()> {
        move_excl(staged, &self.path.join(name))
    }

    fn staging(&self) -> Option<PathBuf> {
        Some(self.path.join(".iron-tmp"))
    }

    fn take(&self, name: &str, to: &Path) -> std::io::Result<()> {
        move_excl(&self.path.join(name), to)
    }
}

// ---------- the engine ----------

/// What one sync run needs: the profile's database, its data folder (for sync/out, backup and
/// archive), the shared folder, and this database file's identity facts now.
pub struct Env<'a> {
    pub db: &'a Db,
    pub dir: &'a Path,
    pub folder: &'a dyn Folder,
    pub identity: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    Off,
    /// Every listed file joined. Wall clock in ms, for display only.
    Synced(i64),
    /// Some files were not joined: the reason, naming the file.
    Waiting(String),
    NeedsCheck,
    /// A join would remove this many bookmarks out of that many; it waits for Ali. The digest names
    /// exactly those removals: Apply passes it back, and a different set asks again.
    Held(usize, usize, String),
    /// Sync stopped until something changes: the reason.
    Paused(String),
}

pub const CAP_TEXT: &str = "Your Macs together have over 10,000 bookmarks. Delete some, then Sync Now.";

fn sub(dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    let p = dir.join("sync").join(name);
    crate::db::make_private_dir(&p)?;
    Ok(p)
}

fn write_synced(p: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true); // never follows a link, never writes into an existing file
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let mut f = o.open(p)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    if let Some(d) = p.parent() {
        std::fs::File::open(d)?.sync_all()?;
    }
    Ok(())
}

/// Today as DD-MM-YY (local time), for archive folder names.
pub fn today() -> String {
    #[cfg(unix)]
    {
        // SAFETY: valid pointers; tm is plain data.
        let tm = unsafe {
            let t = libc::time(std::ptr::null_mut());
            let mut tm: libc::tm = std::mem::zeroed();
            libc::localtime_r(&t, &mut tm);
            tm
        };
        format!("{:02}-{:02}-{:02}", tm.tm_mday, tm.tm_mon + 1, tm.tm_year % 100)
    }
    #[cfg(not(unix))]
    "00-00-00".to_string()
}

/// Move a file of ours out of the way into sync/archive (Iron never deletes in sync).
fn archive_own(dir: &Path, p: &Path) {
    let Some(name) = p.file_name() else { return };
    if let Ok(a) = sub(dir, &format!("archive/{}", today())) {
        let _ = std::fs::rename(p, a.join(format!("{}-{}", crate::db::now_ms(), name.to_string_lossy())));
    }
}

#[derive(Debug)]
pub struct OutRow {
    n: i64,
    name: String,
    bytes: Vec<u8>,
    sha: String,
    last_op: i64,
}

fn outbox_first(c: &Connection) -> rusqlite::Result<Option<OutRow>> {
    c.query_row("SELECT n, name, bytes, sha, last_op FROM sync_outbox ORDER BY n LIMIT 1", [], |r| {
        Ok(OutRow { n: r.get(0)?, name: r.get(1)?, bytes: r.get(2)?, sha: r.get(3)?, last_op: r.get(4)? })
    })
    .optional()
}

/// Reserve publication N and store its bytes in the outbox (one transaction). None if there is
/// nothing to publish. Only one row at a time: the outbox must be empty first.
fn prepare(c: &Connection) -> rusqlite::Result<Option<OutRow>> {
    let tx = immediate(c)?;
    let Some(m) = meta(&tx)? else { return Ok(None) };
    if outbox_first(&tx)?.is_some() {
        return Ok(None);
    }
    let mut versions = vec![];
    let mut removed = vec![];
    let mut size = 0usize;
    let mut last = m.last_op;
    {
        let mut s = tx.prepare("SELECT o.id, o.removed, o.url, o.vid, v.title, v.created_ms, v.counter FROM sync_ops o LEFT JOIN sync_versions v ON v.url = o.url AND v.vid = o.vid WHERE o.id > ?1 ORDER BY o.id")?;
        let mut q = s.query([m.last_op])?;
        while let Some(r) = q.next()? {
            let (id, rem, url, vid): (i64, bool, String, String) = (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
            size += url.len() + 120 + if rem { 0 } else { r.get::<_, Option<String>>(4)?.map_or(0, |t| t.len() * 2) };
            if size > PUB_BYTES && last > m.last_op {
                break;
            }
            if rem {
                removed.push(Removed { url, vid });
            } else if let (Some(title), Some(created_ms), Some(counter)) = (r.get(4)?, r.get(5)?, r.get(6)?) {
                versions.push(Version { url, vid, title, created_ms, counter });
            }
            last = id;
        }
    }
    if last == m.last_op {
        return Ok(None);
    }
    let n = m.next_n;
    let name = format!("{}.{n}.{}.json", m.replica, &new_id()[..8]);
    let (bytes, sha) = encode(&m.group, &m.replica, &m.mac, "delta", &versions, &removed);
    tx.execute("INSERT INTO sync_outbox (n, name, bytes, sha, last_op) VALUES (?1, ?2, ?3, ?4, ?5)", params![n, name, bytes, sha, last])?;
    tx.execute("UPDATE sync_meta SET next_n = ?1 WHERE one = 1", [n + 1])?;
    tx.commit()?;
    Ok(Some(OutRow { n, name, bytes, sha, last_op: last }))
}

/// A temp file path for `slot`: in the folder's hidden .iron-tmp (same disk as the folder), else
/// the profile's sync/out.
fn stage(env: &Env, slot: &str) -> Result<PathBuf, String> {
    let d = match env.folder.staging() {
        Some(d) => {
            // Anyone who can write the shared folder could plant a link here: one level only (never
            // makes the folder itself), 0700, and it must be a real folder.
            let made = {
                let mut b = std::fs::DirBuilder::new();
                #[cfg(unix)]
                std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
                b.create(&d)
            };
            match made {
                Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(format!("Sync can't write to the sync folder: {e}")),
                _ => {}
            }
            if !std::fs::symlink_metadata(&d).is_ok_and(|m| m.is_dir()) {
                return Err("Sync can't write to the sync folder: .iron-tmp is not a folder.".into());
            }
            d
        }
        None => sub(env.dir, "out").map_err(|e| format!("Sync can't use its own folder: {e}"))?,
    };
    let p = d.join(slot);
    // A stale slot from a crash (its bytes are in the outbox) or a planted link: unlink it (a link
    // goes, never its target), then create the file new.
    let _ = std::fs::remove_file(&p);
    Ok(p)
}

/// Write the outbox row's bytes to a temp file, fsync, move into the folder. An existing name with the
/// same bytes counts as done (a crash after the move); with other bytes it is an error, row kept.
fn send(env: &Env, row: &OutRow) -> Result<(), String> {
    // One temp slot per replica: a retry after a crash rewrites it, so at most one is ever left.
    let staged = stage(env, &format!("{}.tmp", row.name.split('.').next().unwrap_or("out")))?;
    write_synced(&staged, &row.bytes).map_err(|e| format!("Sync can't write its file: {e}"))?;
    fault("temp")?;
    match env.folder.put(&staged, &row.name) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let there = env.folder.read(&row.name).map_err(|e| format!("Sync can't read {}: {e}", row.name))?;
            if sha_hex(&there) != row.sha {
                return Err(format!("A different file named {} is already in the sync folder.", row.name));
            }
            archive_own(env.dir, &staged);
        }
        Err(e) => return Err(format!("Sync can't write to the sync folder: {e}")),
    }
    fault("move")?;
    Ok(())
}

fn finish(c: &Connection, row: &OutRow) -> Result<(), String> {
    let run = || -> rusqlite::Result<()> {
        let tx = immediate(c)?;
        tx.execute("DELETE FROM sync_outbox WHERE n = ?1", [row.n])?;
        tx.execute("UPDATE sync_meta SET last_op = max(last_op, ?1) WHERE one = 1", [row.last_op])?;
        tx.execute("INSERT OR REPLACE INTO sync_seen (name, sha) VALUES (?1, ?2)", params![row.name, row.sha])?;
        fault("finish").map_err(|_| rusqlite::Error::InvalidQuery)?;
        tx.commit()
    };
    run().map_err(|e| format!("database: {e}"))
}

/// Retry every outbox row (a restart), then publish new ops until none are left.
fn publish_all(env: &Env) -> Result<(), String> {
    #[cfg(feature = "selftest")]
    if control("outbox") {
        // Negative control: forget the stored rows (a restart loses the unsent publication).
        let _ = env.db.run(|c| c.execute("DELETE FROM sync_outbox", []));
    }
    for _ in 0..1000 {
        let row = match env.db.run(outbox_first)? {
            Some(r) => r,
            None => match env.db.run(prepare)? {
                Some(r) => {
                    fault("outbox")?;
                    r
                }
                None => return Ok(()),
            },
        };
        send(env, &row)?;
        env.db.run(|c| finish(c, &row).map_err(|_| rusqlite::Error::InvalidQuery))?;
    }
    Ok(())
}

/// group.json in the folder: Ok(Some(group)), Ok(None) if missing, Err for anything else.
fn read_group(folder: &dyn Folder) -> Result<Option<String>, String> {
    match folder.read(GROUP_FILE) {
        Ok(b) => {
            let g: GroupFile = serde_json::from_slice(&b).map_err(|_| "group.json in the sync folder is damaged.".to_string())?;
            if g.format > FORMAT {
                return Err("The sync folder was made by a newer Iron. Update Iron on this Mac.".into());
            }
            if g.format != FORMAT || !is_id(&g.group) {
                return Err("group.json in the sync folder is damaged.".into());
            }
            Ok(Some(g.group))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("Sync can't read the sync folder: {e}")),
    }
}

/// Files in the folder not yet joined, read and checked whole, within the run's limits.
struct Read {
    ok: Vec<(String, String, Parsed)>,
    /// Rejected files with reasons (not marked seen; tried again next run).
    bad: Vec<String>,
    /// The folder is over a limit: nothing is joined and this is the status.
    pause: Option<String>,
}

pub const NAMES_TEXT: &str = "The sync folder has over 50,000 files. Run File > Sync > Compact Sync Folder.";
pub const BUDGET_TEXT: &str = "The sync folder has more new data than Iron reads at once (32 MB or 200,000 items). Run File > Sync > Compact Sync Folder on a Mac that says Last synced.";

fn read_new(env: &Env, m: &Meta, all: bool) -> Result<Read, String> {
    let pause = |why: &str| Ok(Read { ok: vec![], bad: vec![], pause: Some(why.to_string()) });
    let (entries, total) = env.folder.list().map_err(|e| format!("Sync can't read the sync folder: {e}"))?;
    if total > MAX_NAMES {
        return pause(NAMES_TEXT);
    }
    let seen: BTreeSet<String> = if all {
        BTreeSet::new()
    } else {
        env.db.run(|c| c.prepare("SELECT name FROM sync_seen")?.query_map([], |r| r.get(0))?.collect())?
    };
    let mut todo: Vec<&Entry> = entries.iter().filter(|e| sync_name(&e.name) && !seen.contains(&e.name)).collect();
    if budget_guard() && todo.iter().filter(|e| e.size <= MAX_FILE).map(|e| e.size).sum::<u64>() > RUN_BYTES {
        return pause(BUDGET_TEXT);
    }
    // The file a read stalled on before the last relaunch goes last.
    todo.sort_by_key(|e| (Some(&e.name) == m.stall.as_ref(), e.name.clone()));
    let (mut ok, mut bad) = (vec![], vec![]);
    let (mut bytes, mut items) = (0u64, 0usize);
    for e in todo {
        if !still_on(env) {
            break; // Turn Off: the caller sees sync off and joins nothing
        }
        if e.size > MAX_FILE {
            bad.push(format!("{} (too big)", e.name));
            continue;
        }
        match env.folder.read(&e.name) {
            Ok(b) => {
                // A file can grow after the listing: count what was read too.
                bytes += b.len() as u64;
                match validate(&b, &m.group) {
                    Ok(p) => {
                        items += p.versions.len() + p.removed.len();
                        ok.push((e.name.clone(), sha_hex(&b), p));
                    }
                    Err(why) => bad.push(format!("{} ({why})", e.name)),
                }
                if budget_guard() && (bytes > RUN_BYTES || items > RUN_ITEMS) {
                    return pause(BUDGET_TEXT);
                }
            }
            Err(err) => bad.push(format!("{} ({err})", e.name)),
        }
    }
    Ok(Read { ok, bad, pause: None })
}

pub enum Joined {
    Done,
    Held(usize, usize, String),
    Cap,
    /// This file (index) pushed an address over MAX_LIVE_PER_URL.
    Bad(usize),
    /// This file (index) holds a version whose id is already taken by other contents.
    Clash(usize),
}

fn put_backup(dir: &Path, before: &BTreeMap<String, (String, i64)>) -> std::io::Result<()> {
    let b = sub(dir, "backup")?;
    let list: Vec<_> = before.iter().map(|(u, (t, c))| serde_json::json!({"url": u, "title": t, "created_ms": c})).collect();
    write_synced(&b.join(format!("{}.json", crate::db::now_ms())), serde_json::to_vec(&list).unwrap_or_default().as_slice())?;
    let mut names: Vec<PathBuf> = std::fs::read_dir(&b)?.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "json")).collect();
    names.sort();
    // Only the last BACKUPS are kept (Iron's own copies; each is a whole bookmark list).
    while names.len() > BACKUPS {
        let _ = std::fs::remove_file(names.remove(0));
    }
    Ok(())
}

/// Join files into browser.db in one IMMEDIATE transaction: versions, removals, bookmark rows,
/// counter, seen. A removal deletes a bookmark only if the address had a live version before.
/// Joins make no ops and publish nothing.
pub fn join_files(c: &Connection, dir: &Path, files: &[(String, String, Parsed)], approve: Option<&str>) -> Result<Joined, String> {
    let run = || -> Result<Joined, String> {
        let e = |e: rusqlite::Error| format!("database: {e}");
        let tx = immediate(c).map_err(e)?;
        let before = rows(&tx).map_err(e)?;
        let mut touched: BTreeSet<&str> = BTreeSet::new();
        for (_, _, p) in files {
            touched.extend(p.versions.iter().map(|v| v.url.as_str()));
            touched.extend(p.removed.iter().map(|r| r.url.as_str()));
        }
        let mut had_live: BTreeSet<&str> = BTreeSet::new();
        for u in &touched {
            if !live_vids(&tx, u).map_err(e)?.is_empty() {
                had_live.insert(u);
            }
        }
        let mut top = 0i64;
        for (i, (name, sha, p)) in files.iter().enumerate() {
            for v in &p.versions {
                if clashes(&tx, v).map_err(e)? {
                    return Ok(Joined::Clash(i)); // the transaction rolls back: nothing from this run joins
                }
                tx.execute("INSERT OR IGNORE INTO sync_versions (url, vid, title, created_ms, counter) VALUES (?1, ?2, ?3, ?4, ?5)", params![v.url, v.vid, v.title, v.created_ms, v.counter]).map_err(e)?;
                top = top.max(v.counter);
            }
            for r in &p.removed {
                tx.execute("INSERT OR IGNORE INTO sync_removed (url, vid) VALUES (?1, ?2)", params![r.url, r.vid]).map_err(e)?;
            }
            tx.execute("INSERT OR REPLACE INTO sync_seen (name, sha) VALUES (?1, ?2)", params![name, sha]).map_err(e)?;
            for v in &p.versions {
                if live_vids(&tx, &v.url).map_err(e)?.len() > MAX_LIVE_PER_URL {
                    return Ok(Joined::Bad(i));
                }
            }
        }
        tx.execute("UPDATE sync_meta SET counter = max(counter, ?1) WHERE one = 1", [top]).map_err(e)?;
        let mut removed = 0;
        let mut gone = Sha256::new();
        for u in &touched {
            match best_live(&tx, u).map_err(e)? {
                Some(v) => {
                    tx.execute(
                        "INSERT INTO bookmarks (url, title, created_ms) VALUES (?1, ?2, ?3) ON CONFLICT(url) DO UPDATE SET title = excluded.title",
                        params![v.url, v.title, v.created_ms],
                    )
                    .map_err(e)?;
                }
                None if had_live.contains(u) && before.contains_key(*u) => {
                    tx.execute("DELETE FROM bookmarks WHERE url = ?1", [u]).map_err(e)?;
                    removed += 1;
                    gone.update(format!("{}\n{u}\n", u.len()).as_bytes()); // touched is sorted, so the digest is too
                }
                None => {}
            }
        }
        let total: i64 = tx.query_row("SELECT count(*) FROM bookmarks", [], |r| r.get(0)).map_err(e)?;
        if total > MAX_BOOKMARKS {
            return Ok(Joined::Cap);
        }
        let digest = hex(&gone.finalize());
        #[cfg(feature = "selftest")]
        let approved = approve.is_some_and(|a| control("held") || a == digest);
        #[cfg(not(feature = "selftest"))]
        let approved = approve == Some(digest.as_str());
        if removed > HOLD_OVER && removed * 10 > before.len() && !approved {
            return Ok(Joined::Held(removed, before.len(), digest));
        }
        if removed > 0 {
            put_backup(dir, &before).map_err(|e| format!("Sync can't save a backup first: {e}"))?;
        }
        fault("join")?;
        tx.commit().map_err(e)?;
        Ok(Joined::Done)
    };
    run()
}

/// One sync run: identity check, group check, publish, read new files, join. `approve` is the
/// digest of a held join Ali said Apply to: only that exact set of removals goes through.
pub fn tick(env: &Env, approve: Option<&str>) -> Result<Status, String> {
    let Some(m) = env.db.run(meta)? else { return Ok(Status::Off) };
    if !m.enabled {
        return Ok(Status::Off);
    }
    #[cfg(feature = "selftest")]
    let same = control("restore") || m.identity == env.identity;
    #[cfg(not(feature = "selftest"))]
    let same = m.identity == env.identity;
    if m.checking.is_none() && !same {
        env.db.run(|c| c.execute("UPDATE sync_meta SET checking = 'identity' WHERE one = 1", []))?;
        return Ok(Status::NeedsCheck);
    }
    if m.checking.is_some() {
        return Ok(Status::NeedsCheck);
    }
    match read_group(env.folder) {
        Ok(Some(g)) if g == m.group => {}
        Ok(Some(_)) => return Ok(Status::Paused("The sync folder belongs to another sync group. Pick the right folder, or turn sync off and on.".into())),
        Ok(None) => return Ok(Status::Paused("The sync folder has no group.json (moved or emptied?). Sync is paused.".into())),
        Err(why) => return Ok(Status::Paused(why)),
    }
    // A publish that fails (folder full, a name taken by other bytes) is reported, but reading and
    // joining other Macs' files go on.
    let published = publish_all(env);
    let read = read_new(env, &m, false)?;
    if !still_on(env) {
        return Ok(Status::Off);
    }
    if let Some(why) = read.pause {
        return Ok(Status::Paused(why));
    }
    let (mut files, mut bad) = (read.ok, read.bad);
    loop {
        if files.is_empty() {
            break;
        }
        match env.db.run(|c| join_files(c, env.dir, &files, approve).map_err(|_| rusqlite::Error::InvalidQuery)) {
            Ok(Joined::Done) => break,
            Ok(Joined::Held(n, of, d)) => return Ok(Status::Held(n, of, d)),
            Ok(Joined::Cap) => return Ok(Status::Paused(CAP_TEXT.into())),
            Ok(Joined::Bad(i)) => {
                let (name, _, _) = files.remove(i);
                bad.push(format!("{name} (too many versions of one address)"));
            }
            Ok(Joined::Clash(i)) => return Ok(Status::Paused(clash_text(&files[i].0))),
            Err(e) => return Err(e),
        }
    }
    env.db.run(|c| c.execute("UPDATE sync_meta SET stall = NULL WHERE one = 1 AND stall IS NOT NULL", []))?;
    if let Err(why) = published {
        return Ok(Status::Waiting(why));
    }
    if let Some(first) = bad.first() {
        let more = if bad.len() > 1 { format!(" and {} more", bad.len() - 1) } else { String::new() };
        return Ok(Status::Waiting(format!("Sync skipped {first}{more}.")));
    }
    Ok(Status::Synced(crate::db::now_ms()))
}

/// This Mac's display name (host name without ".local"), cleaned, at most 64 characters.
pub fn mac_name() -> String {
    let mut b = [0u8; 256];
    #[cfg(unix)]
    // SAFETY: a valid buffer and its length.
    let ok = unsafe { libc::gethostname(b.as_mut_ptr().cast(), b.len()) } == 0;
    #[cfg(not(unix))]
    let ok = false;
    let raw = if ok { String::from_utf8_lossy(&b[..b.iter().position(|&x| x == 0).unwrap_or(0)]).to_string() } else { String::new() };
    let raw = raw.strip_suffix(".local").unwrap_or(&raw);
    let name: String = bookmarks::clean_title(raw).chars().take(MAX_MAC).collect();
    if name.is_empty() {
        "Mac".into()
    } else {
        name
    }
}

/// The identity facts of the database file: a hash of this Mac's hardware UUID, the file's device,
/// inode and birth time. A restore, a copy or a moved disk changes it (spike 17: cp, cp -p, ditto
/// and clones all get a new inode).
pub fn identity(db_file: &Path) -> String {
    let mut h = Sha256::new();
    #[cfg(target_os = "macos")]
    if let Some(id) = crate::mac::syncfs::host_uuid() {
        h.update(id);
    }
    #[cfg(unix)]
    if let Ok(m) = std::fs::metadata(db_file) {
        use std::os::unix::fs::MetadataExt;
        h.update(format!("{}:{}", m.dev(), m.ino()).as_bytes());
        #[cfg(target_os = "macos")]
        {
            use std::os::macos::fs::MetadataExt as _;
            h.update(format!(":{}.{}", m.st_birthtime(), m.st_birthtime_nsec()).as_bytes());
        }
    }
    let _ = db_file;
    hex(&h.finalize())[..32].to_string()
}

#[derive(Debug, PartialEq)]
pub enum Started {
    /// A new group: every bookmark got a version. `flagged` rows could not be published.
    Created { flagged: usize },
    /// An existing group: "Sync needs a check" opens before anything is joined or published.
    Joined,
}

/// Turn sync on for `folder` (Ali picked it). A folder with group.json joins that group; an empty
/// one starts a new group. Off before: the tables are kept if the group is the same.
pub fn enable(env: &Env, folder: &Path, mac: &str) -> Result<Started, String> {
    let group = read_group(env.folder)?;
    let old = env.db.run(meta)?;
    let joined = group.is_some();
    let group = match group {
        Some(g) => g,
        None => {
            let g = new_id();
            let (_, visible) = env.folder.list().map_err(|e| format!("Sync can't read that folder: {e}"))?;
            if visible > 0 {
                return Err("That folder is not empty. Pick an empty folder (make one with New Folder), or the folder your other Macs already sync to.".into());
            }
            let staged = stage(env, &format!("group-{}.tmp", &new_id()[..8]))?;
            write_synced(&staged, format!("{{\"format\":{FORMAT},\"group\":\"{g}\"}}").as_bytes()).map_err(|e| e.to_string())?;
            match env.folder.put(&staged, GROUP_FILE) {
                Ok(()) => g,
                // Another Mac made the group a moment ago: join it instead.
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    archive_own(env.dir, &staged);
                    return enable(env, folder, mac);
                }
                Err(e) => return Err(format!("Sync can't write to that folder: {e}")),
            }
        }
    };
    env.db.run(|c| {
        let tx = immediate(c)?;
        let keep = old.as_ref().is_some_and(|o| o.group == group);
        if !keep {
            reset_tables(&tx)?;
        }
        let mut m = Meta {
            group: group.clone(),
            folder: folder.to_path_buf(),
            replica: new_id(),
            mac: mac.to_string(),
            counter: old.as_ref().filter(|_| keep).map_or(0, |o| o.counter),
            next_n: 1,
            last_op: old.as_ref().filter(|_| keep).map_or(0, |o| o.last_op),
            identity: env.identity.clone(),
            enabled: true,
            checking: Some("join".into()),
            stall: None,
        };
        let mut flagged = 0;
        if !joined {
            m.checking = None;
            put_meta(&tx, &m)?;
            for (url, (title, created)) in rows(&tx)? {
                if bookmarks::valid(&url, &title).is_ok() {
                    version_op(&tx, &url, &title, created, next_counter(&tx)?)?;
                } else {
                    flagged += 1;
                }
            }
            if flagged > 0 {
                tx.execute("UPDATE sync_meta SET checking = 'flagged' WHERE one = 1", [])?;
            }
        } else {
            put_meta(&tx, &m)?;
        }
        tx.commit()?;
        Ok(if joined { Started::Joined } else { Started::Created { flagged } })
    })
}

/// Turn sync off. Local data, the tables and the shared files stay.
pub fn disable(db: &Db) -> Result<(), String> {
    db.run(|c| c.execute("UPDATE sync_meta SET enabled = 0 WHERE one = 1", [])).map(|_| ())
}

// ---------- "Sync needs a check" ----------

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct Item {
    pub url: String,
    /// "here" (only on this Mac), "deleted" (deleted since it last synced: on another Mac, or after
    /// a backup), "gone" (deleted on this Mac while sync was off), "added" (added on another Mac),
    /// "name" (name differs), "flagged" (not synced: rename it).
    pub kind: &'static str,
    /// The pick the view starts with: what the union says (deleted and gone stay deleted, a name
    /// takes the other Macs' title, added and here are kept). Done with no change applies these.
    pub keep: bool,
    /// This Mac's title, or the other Macs' title for "added".
    pub title: String,
    /// The other Macs' title for "name".
    pub other: String,
}

#[derive(Serialize, Debug)]
pub struct Check {
    pub reason: String,
    pub items: Vec<Item>,
    /// Files that could not be read or failed the check (they are left out).
    pub skipped: Vec<String>,
    /// A hash of exactly what the list shows (see `digest`). Apply refuses if it changed.
    pub digest: String,
}

/// What the check view shows, as a hash: the reason, every item (address, kind, names) and the
/// live version ids behind it (what a Keep or Drop acts on).
fn digest(reason: &str, st: &State, items: &[Item]) -> String {
    let parts: Vec<(&Item, Vec<&str>)> = items.iter().map(|i| (i, st.live_of(&i.url).iter().map(|v| v.vid.as_str()).collect())).collect();
    sha_hex(&serde_json::to_vec(&(reason, parts)).unwrap_or_default())
}

pub const CHANGED_TEXT: &str = "The list changed. Here is the new one.";

/// The default pick per kind (see Item::keep).
fn default_keep(kind: &str) -> bool {
    #[cfg(feature = "selftest")]
    if control("defaults") {
        return true; // negative control: the old "Keep everything" start
    }
    !matches!(kind, "deleted" | "gone" | "name")
}

/// `joined`: this Mac's tables plus the folder. `local`: this Mac's tables alone (before the folder).
fn classify(joined: &State, local: &State, rows: &BTreeMap<String, (String, i64)>) -> Vec<Item> {
    let shown = joined.shown();
    let mut items = vec![];
    for (url, (title, _)) in rows {
        let item = |kind, other: &str| Item { url: url.clone(), kind, keep: default_keep(kind), title: title.clone(), other: other.to_string() };
        if bookmarks::valid(url, title).is_err() {
            items.push(item("flagged", ""));
        } else if let Some(v) = shown.get(url) {
            if &v.title != title {
                items.push(item("name", &v.title));
            }
        } else if joined.has_removals(url) || joined.versions.range((url.clone(), String::new())..).next().is_some_and(|((u, _), _)| u == url) {
            items.push(item("deleted", ""));
        } else {
            items.push(item("here", ""));
        }
    }
    for (url, v) in &shown {
        if !rows.contains_key(url) {
            // Every live version was already in this Mac's tables, yet the row is gone: it was
            // deleted here while sync was off (with sync on a delete removes its versions).
            let here = joined.live_of(url).iter().all(|v| local.versions.contains_key(&(v.url.clone(), v.vid.clone())));
            let kind = if here { "gone" } else { "added" };
            items.push(Item { url: url.clone(), kind, keep: default_keep(kind), title: v.title.clone(), other: String::new() });
        }
    }
    items
}

/// The check view's list, from an in-memory join of this Mac's tables and every file in the folder.
/// Nothing is written.
pub fn check_list(env: &Env) -> Result<Check, String> {
    let m = env.db.run(meta)?.ok_or("Sync is off.")?;
    let reason = m.checking.clone().unwrap_or_default();
    let read = read_new(env, &m, true)?;
    if let Some(why) = read.pause {
        return Err(why);
    }
    let (mut st, rows) = env.db.run(|c| Ok((load_state(c)?, rows(c)?)))?;
    if !still_on(env) {
        return Err("Sync is off.".into());
    }
    let local = st.clone();
    for (name, _, p) in &read.ok {
        if st.clashes(&p.versions) {
            return Err(clash_text(name));
        }
        st.join(&p.versions, &p.removed);
    }
    let items = classify(&st, &local, &rows);
    Ok(Check { digest: digest(&reason, &st, &items), reason, items, skipped: read.bad })
}

/// Ali's picks (address to Keep true or Drop false) for every item, and the digest of the list he
/// saw. Joins every readable file, turns each pick into a normal local op, rebuilds the bookmark
/// rows and closes the check. If the list changed since Ali saw it (any item, kind, name or version
/// behind it), nothing is applied and the error says so.
pub fn check_apply(env: &Env, picks: &BTreeMap<String, bool>, shown: &str) -> Result<(), String> {
    let m = env.db.run(meta)?.ok_or("Sync is off.")?;
    if m.checking.is_none() {
        return Err("Nothing needs a check.".into());
    }
    let read = read_new(env, &m, true)?;
    if let Some(why) = read.pause {
        return Err(why);
    }
    if !still_on(env) {
        return Err("Sync is off.".into());
    }
    let files = read.ok;
    let dir = env.dir;
    let reason = m.checking.clone().unwrap_or_default();
    let mut why: Option<String> = None;
    let r = env.db.run(|c| {
        let tx = immediate(c)?;
        let before = rows(&tx)?;
        let local = load_state(&tx)?;
        for (name, sha, p) in &files {
            for v in &p.versions {
                if clashes(&tx, v)? {
                    why = Some(clash_text(name));
                    return Err(rusqlite::Error::InvalidQuery);
                }
                tx.execute("INSERT OR IGNORE INTO sync_versions (url, vid, title, created_ms, counter) VALUES (?1, ?2, ?3, ?4, ?5)", params![v.url, v.vid, v.title, v.created_ms, v.counter])?;
                tx.execute("UPDATE sync_meta SET counter = max(counter, ?1) WHERE one = 1", [v.counter])?;
            }
            for r in &p.removed {
                tx.execute("INSERT OR IGNORE INTO sync_removed (url, vid) VALUES (?1, ?2)", params![r.url, r.vid])?;
            }
            tx.execute("INSERT OR REPLACE INTO sync_seen (name, sha) VALUES (?1, ?2)", params![name, sha])?;
        }
        let st = load_state(&tx)?;
        let items = classify(&st, &local, &before);
        #[cfg(feature = "selftest")]
        let same = control("digest") || digest(&reason, &st, &items) == shown;
        #[cfg(not(feature = "selftest"))]
        let same = digest(&reason, &st, &items) == shown;
        if !same || items.iter().any(|i| !picks.contains_key(&i.url)) {
            why = Some(CHANGED_TEXT.into());
            return Err(rusqlite::Error::InvalidQuery);
        }
        let mut keep_unsynced: BTreeSet<String> = BTreeSet::new();
        for i in &items {
            let keep = picks[&i.url];
            let local = before.get(&i.url);
            match (i.kind, keep) {
                ("here" | "deleted", true) => {
                    let (t, created) = local.expect("a local row");
                    version_op(&tx, &i.url, t, *created, next_counter(&tx)?)?;
                }
                ("added" | "gone", false) => {
                    for v in st.live_of(&i.url) {
                        remove_op(&tx, &i.url, &v.vid)?;
                    }
                }
                ("name", true) => {
                    for v in st.live_of(&i.url) {
                        remove_op(&tx, &i.url, &v.vid)?;
                    }
                    let (t, created) = local.expect("a local row");
                    version_op(&tx, &i.url, t, *created, next_counter(&tx)?)?;
                }
                ("flagged", true) => {
                    keep_unsynced.insert(i.url.clone());
                }
                _ => {} // here/deleted/flagged Drop: the row goes below. added/gone Keep, name Drop: the folder's version shows.
            }
        }
        // Rebuild the rows: an address with a live version shows it; any other row goes, unless
        // Ali kept it as "not synced".
        let st = load_state(&tx)?;
        let shown = st.shown();
        let mut removed_any = false;
        for url in before.keys() {
            if !shown.contains_key(url) && !keep_unsynced.contains(url) {
                tx.execute("DELETE FROM bookmarks WHERE url = ?1", [url])?;
                removed_any = true;
            }
        }
        for v in shown.values() {
            tx.execute("INSERT INTO bookmarks (url, title, created_ms) VALUES (?1, ?2, ?3) ON CONFLICT(url) DO UPDATE SET title = excluded.title", params![v.url, v.title, v.created_ms])?;
        }
        let total: i64 = tx.query_row("SELECT count(*) FROM bookmarks", [], |r| r.get(0))?;
        if total > MAX_BOOKMARKS {
            why = Some(CAP_TEXT.into());
            return Err(rusqlite::Error::InvalidQuery);
        }
        if m.checking.as_deref() == Some("identity") || m.identity != env.identity {
            // A restored or copied database: a new replica id from here on, and its new identity.
            tx.execute("UPDATE sync_meta SET replica = ?1, next_n = 1, identity = ?2 WHERE one = 1", params![new_id(), env.identity])?;
        }
        tx.execute("UPDATE sync_meta SET checking = NULL, stall = NULL WHERE one = 1", [])?;
        if removed_any {
            put_backup(dir, &before).map_err(|_| rusqlite::Error::InvalidQuery)?;
        }
        tx.commit()
    });
    r.map_err(|e| why.unwrap_or(e))
}

// ---------- Compact ----------

/// This Mac's state code (shown in File > Sync).
pub fn state_code(db: &Db) -> Result<String, String> {
    db.run(|c| Ok(load_state(c)?.code()))
}

/// Why Compact can't run now, or the state code to compare across Macs. `held` is true while a held
/// join waits for Ali.
pub fn compact_check(env: &Env, held: bool) -> Result<String, String> {
    let m = env.db.run(meta)?.filter(|m| m.enabled).ok_or("Sync is off.")?;
    if m.checking.is_some() {
        return Err("Sync needs a check first (File > Sync > Sync Needs a Check).".into());
    }
    if held {
        return Err("A sync change is waiting for your OK first.".into());
    }
    let (outbox, unpublished): (i64, i64) = env.db.run(|c| {
        Ok((c.query_row("SELECT count(*) FROM sync_outbox", [], |r| r.get(0))?, c.query_row("SELECT count(*) FROM sync_ops WHERE id > ?1", [m.last_op], |r| r.get(0))?))
    })?;
    if outbox > 0 || unpublished > 0 {
        return Err("This Mac still has changes to publish. Sync Now, then try again.".into());
    }
    let (entries, _) = env.folder.list().map_err(|e| format!("Sync can't read the sync folder: {e}"))?;
    let seen: BTreeSet<String> = env.db.run(|c| c.prepare("SELECT name FROM sync_seen")?.query_map([], |r| r.get(0))?.collect())?;
    #[cfg(feature = "selftest")]
    let skip = control("compact");
    #[cfg(not(feature = "selftest"))]
    let skip = false;
    if !skip {
        if let Some(e) = entries.iter().find(|e| sync_name(&e.name) && !seen.contains(&e.name)) {
            return Err(format!("{} in the sync folder is not read yet (still downloading, rejected or new). Sync Now and wait until File > Sync says Last synced.", e.name));
        }
    }
    state_code(env.db)
}

/// Publish a snapshot (all versions and removed versions), read it back, then move every file this
/// Mac joined into sync/archive/<DD-MM-YY>. Files it never saw stay. Returns how many moved.
pub fn compact(env: &Env, held: bool) -> Result<usize, String> {
    compact_check(env, held)?;
    let m = env.db.run(meta)?.ok_or("Sync is off.")?;
    let st = env.db.run(load_state)?;
    // Removed versions travel as (address, id) only; their titles are not needed anywhere.
    let versions: Vec<Version> = st.versions.values().filter(|v| st.is_live(v)).cloned().collect();
    let removed: Vec<Removed> = st.removed.iter().map(|(u, v)| Removed { url: u.clone(), vid: v.clone() }).collect();
    // Parts, so each stays under PUB_BYTES. Union makes any split safe.
    let mut parts: Vec<(Vec<Version>, Vec<Removed>)> = vec![(vec![], vec![])];
    let mut size = 0;
    for v in versions {
        size += v.url.len() + v.title.len() * 2 + 120;
        if size > PUB_BYTES {
            parts.push((vec![], vec![]));
            size = 0;
        }
        parts.last_mut().expect("one part").0.push(v);
    }
    for r in removed {
        size += r.url.len() + 80;
        if size > PUB_BYTES {
            parts.push((vec![], vec![]));
            size = 0;
        }
        parts.last_mut().expect("one part").1.push(r);
    }
    let mut mine = BTreeSet::new();
    for (vs, rs) in &parts {
        let row = env.db.run(|c| {
            let tx = immediate(c)?;
            let n: i64 = tx.query_row("SELECT next_n FROM sync_meta WHERE one = 1", [], |r| r.get(0))?;
            let name = format!("{}.{n}.{}.json", m.replica, &new_id()[..8]);
            let (bytes, sha) = encode(&m.group, &m.replica, &m.mac, "snapshot", vs, rs);
            tx.execute("INSERT INTO sync_outbox (n, name, bytes, sha, last_op) VALUES (?1, ?2, ?3, ?4, ?5)", params![n, name, bytes, sha, m.last_op])?;
            tx.execute("UPDATE sync_meta SET next_n = ?1 WHERE one = 1", [n + 1])?;
            tx.commit()?;
            Ok(OutRow { n, name, bytes, sha, last_op: m.last_op })
        })?;
        send(env, &row)?;
        env.db.run(|c| finish(c, &row).map_err(|_| rusqlite::Error::InvalidQuery))?;
        let back = env.folder.read(&row.name).map_err(|e| format!("Sync can't read its snapshot back: {e}"))?;
        if sha_hex(&back) != row.sha {
            return Err("The snapshot read back differs. Nothing was moved.".into());
        }
        mine.insert(row.name);
    }
    fault("compact")?;
    let seen: BTreeSet<String> = env.db.run(|c| c.prepare("SELECT name FROM sync_seen")?.query_map([], |r| r.get(0))?.collect())?;
    let (entries, _) = env.folder.list().map_err(|e| format!("Sync can't read the sync folder: {e}"))?;
    let to = sub(env.dir, &format!("archive/{}", today())).map_err(|e| e.to_string())?;
    let mut moved = 0;
    for e in entries.iter().filter(|e| sync_name(&e.name) && seen.contains(&e.name) && !mine.contains(&e.name)) {
        match env.folder.take(&e.name, &to.join(&e.name)) {
            Ok(()) => moved += 1,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {} // another Mac moved it
            Err(err) => return Err(format!("Compact stopped at {}: {err}. Nothing is lost; run it again later.", e.name)),
        }
    }
    Ok(moved)
}

/// The folder's own files (tests): seen names.
#[cfg(test)]
fn seen_names(db: &Db) -> BTreeSet<String> {
    db.run(|c| c.prepare("SELECT name FROM sync_seen")?.query_map([], |r| r.get(0))?.collect()).unwrap()
}

#[cfg(test)]
#[path = "sync_tests.rs"]
mod tests;
