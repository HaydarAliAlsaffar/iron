// SQLite: open, safety options, migrations, and the shared handle the commands use.
use std::fmt;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, TransactionBehavior};

const MIGRATIONS: &[&str] = &[r#"
    CREATE TABLE history (
        id INTEGER PRIMARY KEY,
        url TEXT NOT NULL UNIQUE,
        title TEXT NOT NULL,
        visit_count INTEGER NOT NULL,
        last_visit_ms INTEGER NOT NULL
    );
    CREATE INDEX history_last_visit_ms ON history(last_visit_ms);
    CREATE TABLE bookmarks (
        id INTEGER PRIMARY KEY,
        url TEXT NOT NULL UNIQUE,
        title TEXT NOT NULL,
        created_ms INTEGER NOT NULL
    );
    CREATE TABLE downloads (
        id INTEGER PRIMARY KEY,
        url TEXT NOT NULL,
        path TEXT NOT NULL,
        state TEXT NOT NULL,
        bytes INTEGER NOT NULL,
        started_ms INTEGER NOT NULL,
        finished_ms INTEGER
    );
    CREATE TABLE permissions (
        origin TEXT NOT NULL,
        kind TEXT NOT NULL,
        decision TEXT NOT NULL,
        updated_ms INTEGER NOT NULL,
        PRIMARY KEY (origin, kind)
    );
"#, crate::sync::MIGRATION, "CREATE TABLE site_zoom (site TEXT PRIMARY KEY, zoom REAL NOT NULL);", "CREATE TABLE favicons (host TEXT PRIMARY KEY, data BLOB NOT NULL, fetched_ms INTEGER NOT NULL);", crate::keywords::MIGRATION, crate::bookmarks::MIGRATION, crate::history::MIGRATION, crate::downloads::MIGRATION];

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Database,
    NewerVersion,
    Incomplete,
}

/// Callers only see a fixed message. The real cause is kept in a private field, reachable
/// through `source()`, and logged on stderr when the error is made.
#[derive(Debug)]
pub struct Error {
    kind: Kind,
    cause: Option<rusqlite::Error>,
}

impl Error {
    fn newer() -> Self {
        Self { kind: Kind::NewerVersion, cause: None }
    }

    fn incomplete() -> Self {
        eprintln!("db: a migration slot is empty, refusing to open");
        Self { kind: Kind::Incomplete, cause: None }
    }

    #[cfg(test)]
    pub fn is_newer_version(&self) -> bool {
        self.kind == Kind::NewerVersion
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind {
            Kind::Database => f.write_str("database operation failed"),
            Kind::NewerVersion => f.write_str("database version is newer than this app supports"),
            Kind::Incomplete => f.write_str("this build is incomplete (an empty migration slot)"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.cause.as_ref().map(|e| e as &(dyn std::error::Error + 'static))
    }
}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        eprintln!("db: {e}");
        Self { kind: Kind::Database, cause: Some(e) }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        eprintln!("db: {e}");
        Self { kind: Kind::Database, cause: None }
    }
}

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// Where browser.db, the session files and the home screen files live (managed app state).
pub struct DataDir(pub std::path::PathBuf);

/// The one connection, shared by every command. Work on it runs on worker threads,
/// never the main thread (commands are async, and history writes go through one queue).
/// If the database could not be opened, there is no connection: every call fails with
/// a message saying why, and nothing is saved (see `failure`).
pub struct Db {
    connection: Option<Mutex<Connection>>,
    failure: Option<String>,
}

impl Db {
    pub fn new(connection: Connection) -> Self {
        Self { connection: Some(Mutex::new(connection)), failure: None }
    }

    #[cfg(test)]
    pub fn failed(reason: &str) -> Self {
        Self { connection: None, failure: Some(reason.to_string()) }
    }

    /// The database file in `dir`. On failure (cannot open, migration failed, or the file
    /// is from a newer version) there is no fallback to memory: the chrome shows the
    /// reason and saving is off. A newer-version file is never changed.
    pub fn open_or_failed(dir: &Path) -> Self {
        match open_private(&dir.join("browser.db")) {
            Ok(connection) => Self::new(connection),
            Err(e) => {
                eprintln!("db: cannot use the database: {e}");
                Self { connection: None, failure: Some(e.to_string()) }
            }
        }
    }

    /// Why saving is off, or None if the database works.
    pub fn failure(&self) -> Option<String> {
        self.failure.as_ref().map(|r| format!("History and bookmarks can't be saved: {r}"))
    }

    /// Run `f` on the connection. A failure is logged here and callers get a fixed message.
    pub fn run<T>(&self, f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T, String> {
        let Some(connection) = &self.connection else {
            return Err(self.failure().unwrap_or_else(|| "database not available".into()));
        };
        let connection = connection.lock().unwrap_or_else(|e| e.into_inner());
        f(&connection).map_err(|e| {
            eprintln!("db: {e}");
            "database operation failed".to_string()
        })
    }
}

/// An exclusive lock on `app.lock` in the data folder, held for as long as the returned
/// file lives. The OS drops it when the process ends, even after kill -9. A second app on
/// the same folder gets an error and must not touch any data.
pub fn lock_dir(dir: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options.open(dir.join("app.lock"))?;
    file.try_lock().map_err(|e| match e {
        std::fs::TryLockError::WouldBlock => std::io::Error::new(std::io::ErrorKind::WouldBlock, "another Iron is using this data folder"),
        std::fs::TryLockError::Error(e) => e,
    })?;
    Ok(file)
}

/// Create the folder (and parents) and make it owner-only.
pub fn make_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Like `open`, but the database file (and its -wal and -shm) are owner-only (0600).
pub fn open_private(path: &Path) -> Result<Connection, Error> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().create(true).append(true).mode(0o600).open(path)?;
    }
    let connection = open(path)?;
    #[cfg(unix)]
    for suffix in ["", "-wal", "-shm"] {
        use std::os::unix::fs::PermissionsExt;
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        // The side files exist only while the database is in use.
        let _ = std::fs::set_permissions(&name, std::fs::Permissions::from_mode(0o600));
    }
    Ok(connection)
}

pub fn open(path: impl AsRef<Path>) -> Result<Connection, Error> {
    // Unit tests, and the selftest build on a temp database (or in memory), may have empty slots. A selftest
    // build started with no flags must not open the real database with them.
    let allow = cfg!(test) || allows_empty(path.as_ref(), &std::env::temp_dir(), cfg!(feature = "selftest"));
    open_with(path.as_ref(), MIGRATIONS, allow)
}

/// A selftest build may leave migration slots empty only on a database inside `temp` (or in memory).
fn allows_empty(path: &Path, temp: &Path, selftest_build: bool) -> bool {
    if !selftest_build {
        return false;
    }
    if path == Path::new(":memory:") {
        return true;
    }
    let (Ok(temp), Some(parent)) = (std::fs::canonicalize(temp), path.parent()) else { return false };
    let parent = if parent.as_os_str().is_empty() { Path::new(".") } else { parent };
    std::fs::canonicalize(parent).is_ok_and(|p| p.starts_with(&temp) && p != temp)
}

fn open_with(path: &Path, migrations: &[&str], allow_empty: bool) -> Result<Connection, Error> {
    // Refuse before touching the file: an empty slot would stamp a real database with a
    // version whose step never ran, and it would never get that step later.
    if !allow_empty && migrations.iter().any(|sql| sql.trim().is_empty()) {
        return Err(Error::incomplete());
    }
    let mut connection = Connection::open(path)?;
    connection.busy_timeout(Duration::from_millis(5000))?;
    connection.pragma_update(None, "foreign_keys", true)?;
    backup_before_migrate(&connection, path, migrations.len() as i64)?;
    migrate_with(&mut connection, migrations)?;
    connection.pragma_update(None, "journal_mode", "WAL")?;
    Ok(connection)
}

/// Copy the database to `<file>.v<old>.bak` before an upgrade, so a bad migration can be undone
/// by hand. Only for a real file that is old (0 < version < latest). A finished `.bak` is kept.
fn backup_before_migrate(connection: &Connection, path: &Path, latest: i64) -> Result<(), Error> {
    let old: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if !path.is_file() || old <= 0 || old >= latest {
        return Ok(());
    }
    let with_suffix = |suffix: String| {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        std::path::PathBuf::from(name)
    };
    let done = with_suffix(format!(".v{old}.bak"));
    if done.exists() {
        return Ok(());
    }
    let temp = with_suffix(format!(".v{old}.bak.tmp"));
    match std::fs::remove_file(&temp) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(&temp)?; // empty file: VACUUM INTO accepts it
    let copied = copy_into(connection, &temp);
    if copied.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    copied?;
    std::fs::rename(&temp, &done)?;
    Ok(())
}

fn copy_into(connection: &Connection, temp: &Path) -> Result<(), Error> {
    connection.execute("VACUUM INTO ?1", [temp.to_string_lossy().as_ref()])?;
    std::fs::OpenOptions::new().write(true).open(temp)?.sync_all()?;
    Ok(())
}

// Each step runs in its own transaction. If a step fails, its tables and the version
// number roll back together, and the steps before it stay applied.
fn migrate_with(connection: &mut Connection, migrations: &[&str]) -> Result<(), Error> {
    for (index, sql) in migrations.iter().enumerate() {
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current: i64 = transaction.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if current > migrations.len() as i64 {
            return Err(Error::newer());
        }
        let version = (index + 1) as i64;
        if current < version {
            transaction.execute_batch(sql)?;
            transaction.pragma_update(None, "user_version", version)?;
        }
        transaction.commit()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);

    struct TestDb(std::path::PathBuf);

    impl TestDb {
        fn new() -> Self {
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("iron-db-{}-{id}", std::process::id()));
            std::fs::create_dir(&dir).expect("create test directory");
            Self(dir.join("test.db"))
        }
    }

    impl Drop for TestDb {
        fn drop(&mut self) {
            if let Some(dir) = self.0.parent() {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    }

    fn check_schema(connection: &Connection) {
        let version: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0)).unwrap();
        assert_eq!(version, MIGRATIONS.len() as i64);
        for name in ["history", "bookmarks", "downloads", "permissions", "sync_meta", "sync_versions", "sync_removed", "sync_ops", "sync_outbox", "sync_seen", "site_zoom", "favicons", "search_keywords"] {
            let count: i64 = connection.query_row(
                "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                [name], |row| row.get(0),
            ).unwrap();
            assert_eq!(count, 1, "missing {name}");
        }
    }

    #[test]
    fn migrates_and_reopens() {
        let db = TestDb::new();
        let connection = open(&db.0).unwrap();
        check_schema(&connection);
        let journal: String = connection.pragma_query_value(None, "journal_mode", |row| row.get(0)).unwrap();
        let foreign_keys: i64 = connection.pragma_query_value(None, "foreign_keys", |row| row.get(0)).unwrap();
        let timeout: i64 = connection.pragma_query_value(None, "busy_timeout", |row| row.get(0)).unwrap();
        assert_eq!(journal, "wal");
        assert_eq!(foreign_keys, 1);
        assert_eq!(timeout, 5000);
        drop(connection);
        check_schema(&open(&db.0).unwrap());
    }

    #[test]
    fn refuses_newer_version() {
        let db = TestDb::new();
        let connection = Connection::open(&db.0).unwrap();
        connection.pragma_update(None, "user_version", 99).unwrap();
        drop(connection);
        assert!(open(&db.0).is_err_and(|e| e.is_newer_version()));
    }

    #[test]
    fn hostile_url_round_trips() {
        let db = TestDb::new();
        let connection = open(&db.0).unwrap();
        let url = "'); DROP TABLE history;--";
        connection.execute(
            "INSERT INTO history (url, title, visit_count, last_visit_ms) VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![url, "title", 1, 0],
        ).unwrap();
        let stored: String = connection.query_row("SELECT url FROM history WHERE url = ?1", [url], |row| row.get(0)).unwrap();
        assert_eq!(stored, url);
        check_schema(&connection);
    }

    #[test]
    fn failing_step_rolls_back_version_and_tables() {
        let db = TestDb::new();
        let mut connection = Connection::open(&db.0).unwrap();
        let good = "CREATE TABLE a (x);";
        let bad = "CREATE TABLE b (x); INSERT INTO missing_table VALUES (1);";
        let table = |c: &Connection, name: &str| -> i64 {
            c.query_row("SELECT count(*) FROM sqlite_master WHERE name = ?1", [name], |r| r.get(0)).unwrap()
        };
        let version = |c: &Connection| -> i64 { c.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap() };
        assert!(migrate_with(&mut connection, &[good, bad]).is_err());
        assert_eq!(version(&connection), 1, "step 1 stays, step 2 rolls back");
        assert_eq!((table(&connection, "a"), table(&connection, "b")), (1, 0));
        let other = TestDb::new();
        let mut connection = Connection::open(&other.0).unwrap();
        assert!(migrate_with(&mut connection, &[bad]).is_err());
        assert_eq!(version(&connection), 0);
        assert_eq!(table(&connection, "b"), 0);
    }

    #[test]
    fn row_survives_reopen() {
        let db = TestDb::new();
        let connection = open(&db.0).unwrap();
        connection
            .execute("INSERT INTO bookmarks (url, title, created_ms) VALUES ('https://a.test/', 'A', 5)", [])
            .unwrap();
        drop(connection);
        let connection = open(&db.0).unwrap();
        let title: String = connection.query_row("SELECT title FROM bookmarks WHERE url = 'https://a.test/'", [], |r| r.get(0)).unwrap();
        assert_eq!(title, "A");
    }

    #[test]
    fn error_hides_cause_but_keeps_it() {
        let db = TestDb::new();
        let connection = open(&db.0).unwrap();
        let err: Error = connection.execute("INSERT INTO nope VALUES (1)", []).unwrap_err().into();
        assert_eq!(err.to_string(), "database operation failed");
        let cause = std::error::Error::source(&err).expect("cause kept").to_string();
        assert!(cause.contains("nope"), "{cause}");
    }

    #[cfg(unix)]
    #[test]
    fn files_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let db = TestDb::new();
        let dir = db.0.parent().unwrap().join("data");
        make_private_dir(&dir).unwrap();
        let path = dir.join("browser.db");
        let connection = open_private(&path).unwrap();
        connection.execute("INSERT INTO bookmarks (url, title, created_ms) VALUES ('https://a.test/', 'A', 5)", []).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        for suffix in ["", "-wal", "-shm"] {
            let mut name = path.as_os_str().to_owned();
            name.push(suffix);
            assert_eq!(mode(Path::new(&name)), 0o600, "{suffix}");
        }
    }

    #[test]
    fn a_second_lock_on_the_folder_fails() {
        let db = TestDb::new();
        let dir = db.0.parent().unwrap();
        let first = lock_dir(dir).unwrap();
        let second = lock_dir(dir).expect_err("second lock must fail");
        assert_eq!(second.kind(), std::io::ErrorKind::WouldBlock);
        drop(first);
        assert!(lock_dir(dir).is_ok(), "free again once the first is gone");
    }

    #[test]
    fn newer_database_is_not_used_and_not_changed() {
        let db = TestDb::new();
        let path = db.0.with_file_name("browser.db");
        let connection = Connection::open(&path).unwrap();
        connection.pragma_update(None, "user_version", 99).unwrap();
        drop(connection);
        let before = std::fs::read(&path).unwrap();
        let state = Db::open_or_failed(db.0.parent().unwrap());
        let message = state.run(|c| c.execute("DELETE FROM history", [])).unwrap_err();
        assert!(message.starts_with("History and bookmarks can't be saved: "), "{message}");
        assert!(message.contains("newer"), "{message}");
        assert_eq!(std::fs::read(&path).unwrap(), before, "file untouched");
        assert!(Db::failed("x").failure().is_some());
        assert!(Db::new(open(":memory:").unwrap()).failure().is_none());
    }

    const M1: &str = "CREATE TABLE a (x);";
    const M2: &str = "CREATE TABLE b (x);";
    const M3: &str = "CREATE TABLE c (x);";

    fn version(c: &Connection) -> i64 {
        c.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap()
    }

    /// A real file at version 2 holding one row.
    fn old_db(db: &TestDb) {
        let mut c = Connection::open(&db.0).unwrap();
        migrate_with(&mut c, &[M1, M2]).unwrap();
        c.execute("INSERT INTO a VALUES (7)", []).unwrap();
    }

    fn bak(db: &TestDb, v: i64) -> std::path::PathBuf {
        db.0.with_file_name(format!("test.db.v{v}.bak"))
    }

    #[test]
    fn backup_before_migrate_is_private_and_old() {
        let db = TestDb::new();
        old_db(&db);
        let c = open_with(&db.0, &[M1, M2, M3], false).unwrap();
        assert_eq!(version(&c), 3);
        let copy = Connection::open(bak(&db, 2)).unwrap();
        assert_eq!(version(&copy), 2, "copy is the old version");
        assert_eq!(copy.query_row("SELECT x FROM a", [], |r| r.get::<_, i64>(0)).unwrap(), 7);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(bak(&db, 2)).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert!(!db.0.with_file_name("test.db.v2.bak.tmp").exists());
    }

    #[test]
    fn no_backup_for_fresh_current_or_memory() {
        let db = TestDb::new();
        open_with(&db.0, &[M1, M2], false).unwrap();
        let before = std::fs::read(&db.0).unwrap();
        drop(open_with(&db.0, &[M1, M2], false).unwrap());
        assert!(!bak(&db, 0).exists() && !bak(&db, 2).exists());
        let _ = before;
        open_with(Path::new(":memory:"), &[M1, M2], false).unwrap();
        let dir = db.0.parent().unwrap();
        assert_eq!(std::fs::read_dir(dir).unwrap().filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().contains(".bak")).count(), 0);
    }

    #[test]
    fn existing_bak_kept_and_migrates() {
        let db = TestDb::new();
        old_db(&db);
        std::fs::write(bak(&db, 2), b"keep me").unwrap();
        let c = open_with(&db.0, &[M1, M2, M3], false).unwrap();
        assert_eq!(version(&c), 3);
        assert_eq!(std::fs::read(bak(&db, 2)).unwrap(), b"keep me");
    }

    #[test]
    fn stale_tmp_replaced() {
        let db = TestDb::new();
        old_db(&db);
        let tmp = db.0.with_file_name("test.db.v2.bak.tmp");
        std::fs::write(&tmp, b"junk").unwrap();
        open_with(&db.0, &[M1, M2, M3], false).unwrap();
        assert!(!tmp.exists());
        assert_eq!(version(&Connection::open(bak(&db, 2)).unwrap()), 2);
    }

    #[test]
    fn backup_failure_leaves_version() {
        let db = TestDb::new();
        old_db(&db);
        // A folder where the temp file goes makes the backup fail.
        std::fs::create_dir(db.0.with_file_name("test.db.v2.bak.tmp")).unwrap();
        assert!(open_with(&db.0, &[M1, M2, M3], false).is_err());
        assert_eq!(version(&Connection::open(&db.0).unwrap()), 2);
        assert!(!bak(&db, 2).exists());
    }

    #[test]
    fn empty_slot_refuses_outside_tests() {
        let db = TestDb::new();
        old_db(&db);
        let err = open_with(&db.0, &[M1, M2, ""], false).unwrap_err();
        assert!(err.to_string().contains("incomplete"));
        assert_eq!(version(&Connection::open(&db.0).unwrap()), 2, "version unchanged");
        assert!(!bak(&db, 2).exists(), "refused before any backup");
        assert!(!db.0.with_file_name("fresh.db").exists());
        assert!(open_with(&db.0.with_file_name("fresh.db"), &[M1, ""], false).is_err());
        assert!(!db.0.with_file_name("fresh.db").exists(), "no file made");
        assert!(open_with(&db.0, &[M1, M2, ""], true).is_ok(), "tests may open with empty slots");
    }

    #[test]
    fn filled_db_at_current_version_is_not_touched() {
        let db = TestDb::new();
        old_db(&db);
        drop(open_with(&db.0, &[M1, M2], false).unwrap());
        let before = std::fs::read(&db.0).unwrap();
        drop(open_with(&db.0, &[M1, M2], false).unwrap());
        assert_eq!(std::fs::read(&db.0).unwrap(), before);
        assert!(!bak(&db, 2).exists());
    }
}
