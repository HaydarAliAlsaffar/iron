// IRON_ONLY_SYNC (Phase 7 item 6, docs/SYNC-SPEC.md section 10): sync over a temp folder, hidden.
// A is this running Iron (its real menu, worker, alerts with scripted answers). B and C are second
// and third data dirs driven through the same engine in this process, on the same shared folder,
// with real coordinated reads and moves. Crash lines run a child process (`--sync-crash`) that
// aborts at one boundary; the "restart" opens its database again here.
// IRON_SYNC_CONTROL=<validation|outbox|restore|compact|digest|clash|budget|defaults|held|timeout|
// offwait> turns one guard off (negative controls).
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use tauri::Manager;

use crate::db::{DataDir, Db};
use crate::sync::{self, DirFolder, Env, Status};
use crate::sync_app;

/// A data dir driven through the engine directly (B, C, crash peers).
pub struct Peer {
    pub dir: PathBuf,
    pub db: Db,
    pub folder: DirFolder,
}

impl Peer {
    pub fn open(dir: &Path, shared: &Path) -> Self {
        crate::db::make_private_dir(dir).expect("peer dir");
        let db = Db::new(crate::db::open_private(&dir.join("browser.db")).expect("peer db"));
        Self { dir: dir.to_path_buf(), db, folder: DirFolder { path: shared.to_path_buf() } }
    }
    pub fn env(&self) -> Env<'_> {
        Env { db: &self.db, dir: &self.dir, folder: &self.folder, identity: sync::identity(&self.dir.join("browser.db")) }
    }
    pub fn tick(&self) -> Result<Status, String> {
        sync::tick(&self.env(), None)
    }
    pub fn rows(&self) -> BTreeMap<String, String> {
        rows(&self.db)
    }
    pub fn add(&self, url: &str, title: &str) -> Result<i64, String> {
        self.db.run(|c| crate::bookmarks::add(c, url, title, crate::db::now_ms()))
    }
    pub fn del(&self, url: &str) -> Result<(), String> {
        del(&self.db, url)
    }
    /// Join the group in the folder: Keep all in the check view.
    pub fn join(&self) -> Result<(), String> {
        sync::enable(&self.env(), &self.folder.path, "Peer")?;
        let ch = sync::check_list(&self.env())?;
        sync::check_apply(&self.env(), &ch.items.iter().map(|i| (i.url.clone(), true)).collect(), &ch.digest)?;
        match self.tick()? {
            Status::Synced(_) => Ok(()),
            s => Err(format!("after joining: {s:?}")),
        }
    }
}

fn rows(db: &Db) -> BTreeMap<String, String> {
    db.run(crate::bookmarks::list).unwrap_or_default().into_iter().map(|b| (b.url, b.title)).collect()
}

fn del(db: &Db, url: &str) -> Result<(), String> {
    let id = db.run(|c| c.query_row("SELECT id FROM bookmarks WHERE url = ?1", [url], |r| r.get::<_, i64>(0)))?;
    db.run(|c| crate::bookmarks::remove(c, id)).map(|_| ())
}

fn names(shared: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(shared).map(|d| d.flatten().filter_map(|e| e.file_name().into_string().ok()).collect()).unwrap_or_default();
    v.sort();
    v
}

/// Files in the folder that hold `url` (a publication lands exactly once).
fn holding(shared: &Path, url: &str) -> usize {
    names(shared).iter().filter(|n| std::fs::read(shared.join(n)).is_ok_and(|b| String::from_utf8_lossy(&b).contains(url))).count()
}

fn url(n: &str) -> String {
    format!("https://sync-{n}.test/")
}

/// The crash child: `--sync-crash <point> <data dir> <folder> <url>`. Aborts at `point`.
pub fn crash_child() -> Option<i32> {
    let a: Vec<String> = std::env::args().collect();
    let i = a.iter().position(|x| x == "--sync-crash")?;
    let (point, dir, shared, u) = (a.get(i + 1)?.clone(), a.get(i + 2)?, a.get(i + 3)?, a.get(i + 4)?.clone());
    let point: &'static str = Box::leak(point.into_boxed_str());
    let p = Peer::open(Path::new(dir), Path::new(shared));
    sync::FAULT.with(|f| *f.borrow_mut() = Some((point, true)));
    let r = match point {
        "edit" => p.add(&u, "crash").map(|_| ()),
        "join" => p.tick().map(|_| ()),
        "compact" => sync::compact(&p.env(), false).map(|_| ()),
        _ => p.add(&u, "crash").and_then(|_| p.tick()).map(|_| ()),
    };
    eprintln!("sync crash child: {point} did not abort: {r:?}");
    Some(3)
}

/// The hidden test: a folder, B and C. Returns the lines (name, result).
impl super::Run {
    pub fn sync_group(&mut self) {
        let root = std::env::temp_dir().join(format!("iron-sy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let shared = root.join("shared");
        std::fs::create_dir_all(&shared).expect("shared folder");
        let shown = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let answers = std::sync::Arc::new(std::sync::Mutex::new(std::collections::VecDeque::<Option<usize>>::new()));
        let (tx, _rx) = std::sync::mpsc::channel();
        *crate::brave::TEST.lock().unwrap() = Some(crate::brave::TestHooks { root: root.clone(), password: vec![], answers: answers.clone(), pick: Some(shared.clone()), shown: shown.clone(), done: tx });
        sync_app::CHANGE_DELAY_MS.store(300, Ordering::SeqCst);
        let app = self.app.clone();
        let a_db = app.state::<Db>();
        let a_dir = app.state::<DataDir>().0.clone();
        let runs = || sync_app::RUNS.load(Ordering::SeqCst);
        let menu_text = || crate::menu::sync_items(&app).into_iter().map(|(t, on)| format!("{t}{}", if on { "" } else { " (off)" })).collect::<Vec<_>>().join(" | ");
        let x = url("a1");
        let _ = a_db.run(|c| crate::bookmarks::add(c, &x, "A one", 1));
        let _ = a_db.run(|c| crate::bookmarks::add(c, &url("a2"), "A two", 2));

        // 1. Off by default.
        sync_app::start(&app);
        let r = (|| {
            let text = menu_text();
            if sync_app::is_on() || sync_app::WORKERS.load(Ordering::SeqCst) != 0 || !names(&shared).is_empty() {
                return Err(format!("on {} workers {}", sync_app::is_on(), sync_app::WORKERS.load(Ordering::SeqCst)));
            }
            if !text.contains("Sync is off") || !text.contains("Turn On Sync") {
                return Err(format!("menu: {text}"));
            }
            let t = Instant::now();
            for _ in 0..10_000 {
                sync_app::active(&app);
            }
            Ok(format!("no worker thread, no file, menu \"{text}\"; 10,000 focus events cost {:.2} ms in all", t.elapsed().as_secs_f64() * 1000.0))
        })();
        self.report("sync: off by default: no worker, no folder access, a focus event is one flag check", r);

        // 2. Turn on in an empty folder.
        let r0 = runs();
        sync_app::on_menu(&app, sync_app::MENU_ON);
        let r = (|| {
            if !sync_app::wait_runs(r0 + 1, 20) {
                return Err("no sync run after turning on".into());
            }
            let n = names(&shared);
            let mine = n.iter().filter(|f| f.ends_with(".json") && *f != "group.json").count();
            let text = menu_text();
            match sync_app::status() {
                Some(Status::Synced(_)) if n.contains(&"group.json".to_string()) && mine == 1 && text.contains("Last synced") && text.contains("State code: ") => {
                    Ok(format!("files {n:?}; menu \"{text}\"; told: {:?}", shown.lock().unwrap().last()))
                }
                s => Err(format!("status {s:?}, files {n:?}, menu {text}")),
            }
        })();
        self.report("sync: Turn On with an empty folder makes a group and publishes A's bookmarks", r);

        // 3. B joins.
        let b = Peer::open(&root.join("b"), &shared);
        let r = (|| {
            if sync::enable(&b.env(), &shared, "B")? != sync::Started::Joined {
                return Err("B did not join".into());
            }
            if b.tick()? != Status::NeedsCheck {
                return Err("B synced before its check".into());
            }
            let ch = sync::check_list(&b.env())?;
            let kinds: Vec<&str> = ch.items.iter().map(|i| i.kind).collect();
            if kinds != ["added", "added"] || !b.rows().is_empty() {
                return Err(format!("check items {:?}, B rows {:?}", ch.items, b.rows()));
            }
            sync::check_apply(&b.env(), &ch.items.iter().map(|i| (i.url.clone(), true)).collect(), &ch.digest)?;
            let s = b.tick()?;
            if !matches!(s, Status::Synced(_)) || b.rows() != rows(&a_db) {
                return Err(format!("{s:?}: B {:?} vs A {:?}", b.rows(), rows(&a_db)));
            }
            Ok(format!("check listed {kinds:?}, nothing joined before Keep all; B now {:?}", b.rows().keys().collect::<Vec<_>>()))
        })();
        self.report("sync: B joining sees the check first (Added on another Mac), Keep all brings A's bookmarks", r);

        // 4. Add on A (the real write path and the 60 s trigger, shortened to 300 ms) shows on B.
        let y = url("a3");
        let r = (|| {
            let r0 = runs();
            a_db.run(|c| crate::bookmarks::add(c, &y, "A three", 3))?;
            sync_app::changed(&app);
            if !sync_app::wait_runs(r0 + 1, 10) {
                return Err("no run after the change".into());
            }
            b.tick()?;
            b.rows().get(&y).filter(|t| *t == "A three").map(|_| "B has A's new bookmark".to_string()).ok_or(format!("B {:?}", b.rows()))
        })();
        self.report("sync: add on A shows on B (run after a bookmark change)", r);

        // 5. Delete on B removes on A (Sync Now).
        let r = (|| {
            b.del(&x)?;
            b.tick()?;
            let r0 = runs();
            sync_app::on_menu(&app, sync_app::MENU_NOW);
            if !sync_app::wait_runs(r0 + 1, 10) {
                return Err("no run after Sync Now".into());
            }
            if rows(&a_db).contains_key(&x) {
                return Err(format!("A still has it: {:?}, status {:?}", rows(&a_db), sync_app::status()));
            }
            Ok(format!("A now {:?}; codes A {} B {}", rows(&a_db).keys().collect::<Vec<_>>(), sync::state_code(&a_db)?, sync::state_code(&b.db)?))
        })();
        self.report("sync: delete on B removes on A (Sync Now)", r);

        // 6. A copied data dir.
        let r = (|| {
            let cdir = root.join("c");
            crate::db::make_private_dir(&cdir).map_err(|e| e.to_string())?;
            b.db.run(|c| c.execute("VACUUM INTO ?1", [cdir.join("browser.db").to_string_lossy()]))?;
            let c = Peer::open(&cdir, &shared);
            let before = (names(&shared), c.rows());
            let s = c.tick()?;
            c.add(&url("c1"), "made on the copy")?;
            let s2 = c.tick()?;
            if s != Status::NeedsCheck || s2 != Status::NeedsCheck || names(&shared) != before.0 {
                return Err(format!("{s:?} {s2:?}, files before {} after {}", before.0.len(), names(&shared).len()));
            }
            Ok(format!("copy: {s:?} twice, no file published, rows were {}", before.1.len()))
        })();
        self.report("sync: a copied data dir opens the check view and publishes nothing", r);

        // 7. A restored database: B's file is replaced by an earlier copy (a new file, new inode).
        let z = url("a2");
        let saved = root.join("b-saved.db");
        let at_backup = b.rows();
        let _ = b.db.run(|c| c.execute("VACUUM INTO ?1", [saved.to_string_lossy()]));
        let _ = b.del(&z);
        let _ = b.tick();
        let bdir = b.dir.clone();
        drop(b);
        for s in ["", "-wal", "-shm"] {
            let _ = std::fs::rename(bdir.join(format!("browser.db{s}")), root.join(format!("b-old.db{s}")));
        }
        let _ = std::fs::rename(&saved, bdir.join("browser.db"));
        let b = Peer::open(&bdir, &shared);
        let r = (|| {
            let s = b.tick()?;
            if s != Status::NeedsCheck {
                return Err(format!("restored B: {s:?}, rows {:?}", b.rows()));
            }
            if b.rows() != at_backup {
                return Err(format!("rows changed: {:?} vs {:?}", b.rows(), at_backup));
            }
            let ch = sync::check_list(&b.env())?;
            if ch.items.iter().find(|i| i.url == z).map(|i| i.kind) != Some("deleted") {
                return Err(format!("items {:?}", ch.items));
            }
            let old = b.db.run(sync::meta)?.map(|m| m.replica);
            // Ali drops the bookmark deleted after the backup and keeps the rest.
            sync::check_apply(&b.env(), &ch.items.iter().map(|i| (i.url.clone(), i.kind != "deleted")).collect(), &ch.digest)?;
            let s = b.tick()?;
            let new = b.db.run(sync::meta)?.map(|m| m.replica);
            if !matches!(s, Status::Synced(_)) || old == new || b.rows().contains_key(&z) {
                return Err(format!("after the picks: {s:?}, replica changed {}, rows {:?}", old != new, b.rows()));
            }
            Ok(format!("NeedsCheck, rows as at the backup ({}), the later delete listed as \"Deleted on another Mac\"; after the picks a new replica id", at_backup.len()))
        })();
        self.report("sync: a restored database opens the check view; nothing revived, nothing deleted", r);

        // 8. One bad item rejects the whole file.
        let good = url("evil-good");
        let r = (|| {
            let m = a_db.run(sync::meta)?.ok_or("A has no sync")?;
            let item = |u: &str, t: &str| sync::Version { url: u.into(), vid: sync::new_id(), title: t.into(), created_ms: 1, counter: 50 };
            let (bytes, _) = sync::encode(&m.group, &sync::new_id(), "Other", "delta", &[item(&good, "fine"), item(&url("evil-bad"), "bad\u{202E}gnp.exe")], &[]);
            let name = format!("{}.1.0badf11e.json", sync::new_id());
            let tmp = root.join("evil.tmp");
            std::fs::write(&tmp, &bytes).map_err(|e| e.to_string())?;
            std::fs::rename(&tmp, shared.join(&name)).map_err(|e| e.to_string())?;
            let r0 = runs();
            sync_app::on_menu(&app, sync_app::MENU_NOW);
            sync_app::wait_runs(r0 + 1, 10);
            let st = sync_app::status();
            let has = rows(&a_db).contains_key(&good);
            match &st {
                Some(Status::Waiting(w)) if w.contains(&name) && !has => Ok(format!("status \"{w}\"")),
                _ => Err(format!("status {st:?}, the good item joined: {has}")),
            }
        })();
        self.report("sync: one bad item rejects the whole file (status names it, nothing from it joins)", r);
        // Move the bad file out of the way (the folder is ours) so the next lines start clean.
        if let Some(n) = names(&shared).into_iter().find(|n| n.contains("0badf11e")) {
            let _ = std::fs::rename(shared.join(&n), root.join(&n));
        }

        // 9. Compact refuses with an unread file, then works.
        let r = (|| {
            b.add(&url("b1"), "B one")?;
            b.tick()?;
            let f = DirFolder { path: shared.clone() };
            let env_a = Env { db: &a_db, dir: &a_dir, folder: &f, identity: sync::identity(&crate::profiles::part_dir("db", &a_dir).join("browser.db")) };
            let refused = sync::compact_check(&env_a, false);
            if !refused.as_ref().is_err_and(|e| e.contains("not read yet")) {
                return Err(format!("not refused: {refused:?}"));
            }
            let r0 = runs();
            sync_app::on_menu(&app, sync_app::MENU_NOW);
            sync_app::wait_runs(r0 + 1, 10);
            answers.lock().unwrap().push_back(Some(0));
            let before = names(&shared).len();
            sync_app::on_menu(&app, sync_app::MENU_COMPACT);
            let told = shown.lock().unwrap().last().cloned().unwrap_or_default();
            let archived = std::fs::read_dir(a_dir.join("sync/archive")).map(|d| d.flatten().map(|e| std::fs::read_dir(e.path()).map(|x| x.count()).unwrap_or(0)).sum::<usize>()).unwrap_or(0);
            if !told.contains("files moved") || archived == 0 {
                return Err(format!("told {told}; archived {archived}"));
            }
            b.tick()?;
            let (ca, cb) = (sync::state_code(&a_db)?, sync::state_code(&b.db)?);
            if ca != cb || rows(&a_db) != b.rows() {
                return Err(format!("after Compact: codes {ca} vs {cb}"));
            }
            Ok(format!("refused: \"{}\"; then {before} files to {} ({archived} in A's archive); B still converges (code {ca})", refused.unwrap_err(), names(&shared).len()))
        })();
        self.report("sync: Compact refuses while a file is unread, then archives what it joined", r);

        // 10. Held join: Cancel keeps all; Apply removes with a backup.
        let r = (|| {
            for i in 0..30 {
                b.add(&url(&format!("h{i}")), "held")?;
            }
            b.tick()?;
            let r0 = runs();
            sync_app::on_menu(&app, sync_app::MENU_NOW);
            sync_app::wait_runs(r0 + 1, 10);
            let before = rows(&a_db).len();
            for i in 0..30 {
                b.del(&url(&format!("h{i}")))?;
            }
            b.tick()?;
            answers.lock().unwrap().push_back(None); // Cancel
            let r0 = runs();
            sync_app::on_menu(&app, sync_app::MENU_NOW);
            sync_app::wait_runs(r0 + 1, 10);
            let held = sync_app::status();
            if !matches!(held, Some(Status::Held(30, ..))) || rows(&a_db).len() != before {
                return Err(format!("{held:?}, rows {} vs {before}", rows(&a_db).len()));
            }
            answers.lock().unwrap().push_back(Some(0)); // Apply
            let r0 = runs();
            sync_app::on_menu(&app, sync_app::MENU_NOW);
            sync_app::wait_runs(r0 + 2, 10);
            let backups = std::fs::read_dir(a_dir.join("sync/backup")).map(|d| d.count()).unwrap_or(0);
            if rows(&a_db).len() != before - 30 || backups == 0 {
                return Err(format!("after Apply: rows {} (want {}), backups {backups}, status {:?}", rows(&a_db).len(), before - 30, sync_app::status()));
            }
            Ok(format!("Cancel: {held:?} and {before} rows kept; Apply: {} rows, {backups} backup", rows(&a_db).len()))
        })();
        self.report("sync: a join removing many bookmarks asks first; Cancel keeps them, Apply removes after a backup", r);

        // 11. A real crash at each boundary (child process), then a restart here.
        for point in ["edit", "outbox", "temp", "move", "finish", "join", "compact"] {
            let r = self.sync_crash(&root.join(format!("x-{point}")), point);
            self.report(&format!("sync: crash at \"{point}\", restart: nothing lost, nothing revived, outbox retried"), r);
        }

        // 12. Fix round 1, each in a folder of its own.
        let r = sync_fix(&root.join("f-digest"), "digest");
        self.report("sync: picks for a check list that changed before Done are refused, and the new list is shown", r);
        let r = sync_fix(&root.join("f-clash"), "clash");
        self.report("sync: two files with one version id and different contents pause sync, whichever arrives first", r);
        let r = sync_fix(&root.join("f-budget"), "budget");
        self.report("sync: a folder over the read budget (32 MB) pauses before reading, run and check view alike", r);

        // Fix round 2.
        let r = sync_fix(&root.join("f-defaults"), "defaults");
        self.report("sync: after a restore, Done with no change keeps later deletes and newer names (the view's default picks)", r);
        let r = sync_fix(&root.join("f-held"), "held");
        self.report("sync: Apply on a held join covers only the removals shown; a bigger set asks again", r);
        let r = sync_fix(&root.join("f-timeout"), "timeout");
        self.report("sync: a file whose read waits (held by iCloud) is skipped after the timeout and named; the others join", r);
        let r = self.sync_offwait(&root, &shared);
        self.report("sync: Turn Off and Turn On never wait on a stalled run; the run stops before its next file", r);

        // 13. Turning off: the worker ends, and no file is touched after.
        let r = (|| {
            sync_app::on_menu(&app, sync_app::MENU_OFF);
            let end = Instant::now() + Duration::from_secs(5);
            while sync_app::WORKERS.load(Ordering::SeqCst) != 0 && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(20));
            }
            let stamp = |n: &str| std::fs::metadata(shared.join(n)).and_then(|m| m.modified()).ok();
            let before: Vec<_> = names(&shared).into_iter().map(|n| (stamp(&n), n)).collect();
            let r0 = runs();
            a_db.run(|c| crate::bookmarks::add(c, &url("off"), "while off", 9))?;
            sync_app::changed(&app);
            sync_app::active(&app);
            sync_app::on_menu(&app, sync_app::MENU_NOW);
            std::thread::sleep(Duration::from_millis(800));
            let after: Vec<_> = names(&shared).into_iter().map(|n| (stamp(&n), n)).collect();
            let ops: i64 = a_db.run(|c| c.query_row("SELECT count(*) FROM sync_ops o JOIN sync_versions v ON v.url = o.url AND v.vid = o.vid WHERE o.url = ?1", [url("off")], |r| r.get(0)))?;
            if sync_app::WORKERS.load(Ordering::SeqCst) != 0 || runs() != r0 || before != after || ops != 0 || !menu_text().contains("Turn On Sync") {
                return Err(format!("workers {}, runs {} vs {r0}, files same {}, ops {ops}", sync_app::WORKERS.load(Ordering::SeqCst), runs(), before == after));
            }
            Ok(format!("worker gone, {} files unchanged, no run, no op recorded", after.len()))
        })();
        self.report("sync: Turn Off ends the worker; after it no file is read or written", r);

        *crate::brave::TEST.lock().unwrap() = None;
        sync_app::CHANGE_DELAY_MS.store(60_000, Ordering::SeqCst);
        drop(b);
        let _ = std::fs::remove_dir_all(&root);
    }

    fn sync_crash(&self, root: &Path, point: &str) -> Result<String, String> {
        let shared = root.join("shared");
        std::fs::create_dir_all(&shared).map_err(|e| e.to_string())?;
        let p = Peer::open(&root.join("p"), &shared);
        p.add(&url("base"), "base")?;
        sync::enable(&p.env(), &shared, "P")?;
        p.tick()?;
        let q = Peer::open(&root.join("q"), &shared);
        q.join()?;
        let u = url(&format!("crash-{point}"));
        if point == "join" {
            q.add(&u, "from q")?;
            q.tick()?;
        }
        if point == "compact" {
            q.add(&u, "from q")?;
            q.tick()?;
            p.tick()?;
        }
        // The child's start-up check lets in only folders a selftest marked (main.rs `selftest_root_ok`).
        for d in [root.join("p"), shared.clone()] {
            let _ = std::fs::write(d.join(crate::SELFTEST_MARK), b"");
        }
        let before_files = names(&shared);
        let before_rows = p.rows();
        drop(p);
        let out = std::process::Command::new(std::env::current_exe().map_err(|e| e.to_string())?)
            .arg("--sync-crash")
            .arg(point)
            .arg(root.join("p"))
            .arg(&shared)
            .arg(&u)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .output()
            .map_err(|e| e.to_string())?;
        if out.status.code() != Some(134) {
            return Err(format!("the child did not crash: {:?} {}", out.status, String::from_utf8_lossy(&out.stderr).trim()));
        }
        let p = Peer::open(&root.join("p"), &shared); // the restart
        let after_crash = p.rows();
        let s = p.tick()?;
        let outbox: i64 = p.db.run(|c| c.query_row("SELECT count(*) FROM sync_outbox", [], |r| r.get(0)))?;
        let detail = match point {
            "edit" => {
                if after_crash != before_rows || p.rows().contains_key(&u) || holding(&shared, &u) != 0 {
                    return Err(format!("edit: rows {after_crash:?}, files with it {}", holding(&shared, &u)));
                }
                "the add rolled back with its op; nothing published".to_string()
            }
            "join" => {
                if after_crash.contains_key(&u) || !p.rows().contains_key(&u) {
                    return Err(format!("join: after crash {after_crash:?}, after restart {:?}", p.rows()));
                }
                "old state after the crash, joined after the restart".to_string()
            }
            "compact" => {
                let mid = names(&shared);
                let moved = sync::compact(&p.env(), false)?;
                q.tick()?;
                if mid.len() != before_files.len() + 1 || moved == 0 || p.rows() != q.rows() {
                    return Err(format!("compact: files {} -> {} (want +1), second Compact moved {moved}", before_files.len(), mid.len()));
                }
                format!("snapshot there, nothing moved; a second Compact moved {moved}; Q converges")
            }
            _ => {
                q.tick()?;
                let n = holding(&shared, &u);
                if after_crash.get(&u).map(String::as_str) != Some("crash") || n != 1 || outbox != 0 || !q.rows().contains_key(&u) {
                    return Err(format!("{point}: row kept {}, files with it {n} (want 1), outbox {outbox}, Q has it {}", after_crash.contains_key(&u), q.rows().contains_key(&u)));
                }
                "row kept; published exactly once under its stored name; Q has it".to_string()
            }
        };
        if !matches!(s, Status::Synced(_)) {
            return Err(format!("restart status {s:?}"));
        }
        Ok(detail)
    }
}

/// Fix round 1 lines: P makes a group in `root/shared`, Q joins it.
fn sync_fix(root: &Path, which: &str) -> Result<String, String> {
    let shared = root.join("shared");
    std::fs::create_dir_all(&shared).map_err(|e| e.to_string())?;
    let p = Peer::open(&root.join("p"), &shared);
    p.add(&url("f1"), "from p")?;
    sync::enable(&p.env(), &shared, "P")?;
    p.tick()?;
    let q = Peer::open(&root.join("q"), &shared);
    let group = p.db.run(sync::meta)?.ok_or("P has no sync")?.group;
    // A file from another Mac, put in the folder whole (as a sync tool would).
    let drop_in = |name: &str, bytes: &[u8]| -> Result<(), String> {
        let tmp = root.join("drop.tmp");
        std::fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, shared.join(name)).map_err(|e| e.to_string())
    };
    match which {
        "defaults" => {
            let (x, y) = (url("d1"), url("d2"));
            p.add(&x, "x")?;
            p.add(&y, "old")?;
            p.tick()?;
            q.join()?;
            let saved = root.join("q-saved.db");
            q.db.run(|c| c.execute("VACUUM INTO ?1", [saved.to_string_lossy()]))?;
            q.del(&x)?;
            q.add(&y, "new")?;
            q.tick()?;
            p.tick()?;
            let qdir = q.dir.clone();
            drop(q);
            for s in ["", "-wal", "-shm"] {
                let _ = std::fs::rename(qdir.join(format!("browser.db{s}")), root.join(format!("q-old.db{s}")));
            }
            std::fs::rename(&saved, qdir.join("browser.db")).map_err(|e| e.to_string())?;
            let q = Peer::open(&qdir, &shared);
            if q.tick()? != Status::NeedsCheck {
                return Err("the restore did not open the check".into());
            }
            let ch = sync::check_list(&q.env())?;
            let starts: Vec<String> = ch.items.iter().map(|i| format!("{} {}", i.kind, if i.keep { "Keep" } else { "Drop" })).collect();
            // Done with no change: the view sends each item's starting pick.
            sync::check_apply(&q.env(), &ch.items.iter().map(|i| (i.url.clone(), i.keep)).collect(), &ch.digest)?;
            q.tick()?;
            p.tick()?;
            let (pr, qr) = (p.rows(), q.rows());
            if pr.contains_key(&x) || qr.contains_key(&x) || pr.get(&y).map(String::as_str) != Some("new") || qr.get(&y).map(String::as_str) != Some("new") {
                return Err(format!("starting picks {starts:?}; P {pr:?}; Q {qr:?}"));
            }
            Ok(format!("starting picks {starts:?}; after Done the delete stayed and \"new\" stayed on both"))
        }
        "held" => {
            q.join()?;
            for i in 0..40 {
                p.add(&url(&format!("hb{i}")), "t")?;
            }
            p.tick()?;
            q.tick()?;
            for i in 0..30 {
                p.del(&url(&format!("hb{i}")))?;
            }
            p.tick()?;
            let Status::Held(30, of, d) = q.tick()? else { return Err("not held at 30".into()) };
            for i in 30..35 {
                p.del(&url(&format!("hb{i}")))?;
            }
            p.tick()?;
            let before = q.rows().len();
            let again = sync::tick(&q.env(), Some(&d))?;
            let Status::Held(35, _, d2) = again else { return Err(format!("Apply for 30 gave {again:?}, Q rows {} of {before}", q.rows().len())) };
            if q.rows().len() != before {
                return Err("removed before asking again".into());
            }
            let done = sync::tick(&q.env(), Some(&d2))?;
            if !matches!(done, Status::Synced(_)) || q.rows().len() != before - 35 {
                return Err(format!("second Apply: {done:?}, rows {}", q.rows().len()));
            }
            Ok(format!("Held 30 of {of}; 5 more arrived; Apply for 30 asked again (35), nothing removed; Apply for 35 removed 35"))
        }
        "timeout" => {
            q.join()?;
            let quick = url("t-quick");
            p.add(&quick, "quick")?;
            p.tick()?;
            let late = sync::Version { url: url("t-late"), vid: sync::new_id(), title: "late".into(), created_ms: 1, counter: 9 };
            let name = format!("{}.1.71e71e71.json", sync::new_id());
            drop_in(&name, &sync::encode(&group, &sync::new_id(), "X", "delta", &[late], &[]).0)?;
            let (held_tx, held_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            let at = shared.join(&name);
            let holder = std::thread::spawn(move || crate::mac::syncfs::hold(&at, held_tx, release_rx));
            held_rx.recv_timeout(Duration::from_secs(5)).map_err(|_| "no hold")?;
            let release = release_tx.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(5)); // the hold ends on its own (the control run)
                let _ = release.send(());
            });
            crate::mac::syncfs::READ_TIMEOUT_MS.store(1500, Ordering::SeqCst);
            let t = Instant::now();
            let s = q.tick();
            let secs = t.elapsed().as_secs_f64();
            crate::mac::syncfs::READ_TIMEOUT_MS.store(30_000, Ordering::SeqCst);
            let _ = release_tx.send(());
            let _ = holder.join();
            let s = s?;
            let skipped = matches!(&s, Status::Waiting(w) if w.contains(&name) && w.contains("still downloading"));
            if !skipped || secs > 3.0 || !q.rows().contains_key(&quick) || q.rows().contains_key(&url("t-late")) {
                return Err(format!("{s:?} after {secs:.1} s; Q rows {:?}", q.rows().keys().collect::<Vec<_>>()));
            }
            let after = q.tick()?;
            if !matches!(after, Status::Synced(_)) || !q.rows().contains_key(&url("t-late")) {
                return Err(format!("after the hold: {after:?}"));
            }
            Ok(format!("skipped after {secs:.1} s ({s:?}); the other file joined; joined next run once readable"))
        }
        "digest" => {
            let mine = url("f2");
            q.add(&mine, "mine")?;
            sync::enable(&q.env(), &shared, "Q")?;
            let ch = sync::check_list(&q.env())?;
            // Ali picks Drop on "Only on this Mac"; before Done, P names the same address.
            p.add(&mine, "p's name")?;
            p.tick()?;
            let stale = ch.items.iter().map(|i| (i.url.clone(), i.url != mine)).collect();
            match sync::check_apply(&q.env(), &stale, &ch.digest) {
                Err(e) if e == sync::CHANGED_TEXT => {}
                r => return Err(format!("stale picks: {r:?}, Q rows {:?}", q.rows())),
            }
            if q.rows().get(&mine).map(String::as_str) != Some("mine") {
                return Err(format!("something applied: {:?}", q.rows()));
            }
            let ch2 = sync::check_list(&q.env())?;
            let kind = ch2.items.iter().find(|i| i.url == mine).map(|i| i.kind);
            if kind != Some("name") {
                return Err(format!("new list: {:?}", ch2.items));
            }
            sync::check_apply(&q.env(), &ch2.items.iter().map(|i| (i.url.clone(), true)).collect(), &ch2.digest)?;
            match q.tick()? {
                Status::Synced(_) => Ok(format!("refused \"{}\"; the new list showed \"Name differs\"; Keep all then synced", sync::CHANGED_TEXT)),
                s => Err(format!("after the new picks: {s:?}")),
            }
        }
        "clash" => {
            q.join()?;
            let one = sync::Version { url: url("f3"), vid: sync::new_id(), title: "one".into(), created_ms: 1, counter: 9 };
            let two = sync::Version { title: "two".into(), ..one.clone() };
            let (n1, n2) = (format!("{}.1.c1a5c1a5.json", sync::new_id()), format!("{}.1.c2a5c2a5.json", sync::new_id()));
            drop_in(&n1, &sync::encode(&group, &sync::new_id(), "X", "delta", &[one], &[]).0)?;
            let s1 = q.tick()?;
            drop_in(&n2, &sync::encode(&group, &sync::new_id(), "Y", "delta", &[two], &[]).0)?;
            // Q got the first file alone, then the second; P gets both in one run.
            let (sq, sp) = (q.tick()?, p.tick()?);
            let paused = |s: &Status, n: &str| matches!(s, Status::Paused(t) if t.contains(n) && t.contains("one version id"));
            let (tq, tp) = (q.rows().get(&url("f3")).cloned(), p.rows().get(&url("f3")).cloned());
            if !matches!(s1, Status::Synced(_)) || !paused(&sq, &n2) || !matches!(sp, Status::Paused(_)) || tq.as_deref() != Some("one") || tp.is_some() {
                return Err(format!("first {s1:?}; Q {sq:?} title {tq:?}; P {sp:?} title {tp:?}"));
            }
            Ok(format!("Q (first, then second): \"{}\", kept \"one\"; P (both at once): paused, joined neither", match sq { Status::Paused(t) => t, _ => String::new() }))
        }
        _ => {
            let id = sync::new_id();
            let big = |i: i32| format!("{id}.1.b16b16b{i}.json");
            for i in 0..5 {
                drop_in(&big(i), &vec![b' '; 7 * 1024 * 1024])?;
            }
            let t = Instant::now();
            let s = p.tick()?;
            let ms = t.elapsed().as_secs_f64() * 1000.0;
            let check = sync::check_list(&p.env());
            for i in 0..5 {
                let n = big(i);
                let _ = std::fs::rename(shared.join(&n), root.join(&n));
            }
            let after = p.tick()?;
            if s != Status::Paused(sync::BUDGET_TEXT.into()) || check.as_ref().err().map(String::as_str) != Some(sync::BUDGET_TEXT) || ms > 1000.0 || !matches!(after, Status::Synced(_)) {
                return Err(format!("{s:?} in {ms:.0} ms; check view {:?}; after removing them {after:?}", check.map(|c| c.items.len())));
            }
            Ok(format!("35 MB of new files: paused in {ms:.1} ms without reading them; the check view says the same; synced again once they were gone"))
        }
    }
}

impl super::Run {
    /// A's real menu while its worker waits on a held file: Turn Off and Turn On return at once, and
    /// the run joins nothing after the Turn Off (the file after the held one is never read).
    fn sync_offwait(&self, root: &Path, shared: &Path) -> Result<String, String> {
        let app = self.app.clone();
        let a_db = app.state::<Db>();
        let group = a_db.run(sync::meta)?.ok_or("A has no sync")?.group;
        let item = |n: &str| sync::Version { url: url(n), vid: sync::new_id(), title: n.into(), created_ms: 1, counter: 9 };
        // Names sort the held file first.
        let first = format!("{}1.1.0ff0ff01.json", "0".repeat(31));
        let second = format!("{}1.1.0ff0ff02.json", "f".repeat(31));
        for (n, it) in [(&first, item("ow-first")), (&second, item("ow-second"))] {
            let tmp = root.join("ow.tmp");
            std::fs::write(&tmp, sync::encode(&group, &sync::new_id(), "X", "delta", &[it], &[]).0).map_err(|e| e.to_string())?;
            std::fs::rename(&tmp, shared.join(n)).map_err(|e| e.to_string())?;
        }
        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let at = shared.join(&first);
        let holder = std::thread::spawn(move || crate::mac::syncfs::hold(&at, held_tx, release_rx));
        held_rx.recv_timeout(Duration::from_secs(5)).map_err(|_| "no hold")?;
        crate::mac::syncfs::READ_TIMEOUT_MS.store(2000, Ordering::SeqCst);
        let r0 = sync_app::RUNS.load(Ordering::SeqCst);
        sync_app::on_menu(&app, sync_app::MENU_NOW);
        let end = Instant::now() + Duration::from_secs(5);
        while !sync::READING.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|(n, _)| *n == first) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
        }
        let waiting = sync::READING.lock().unwrap_or_else(|e| e.into_inner()).is_some();
        let t = Instant::now();
        sync_app::on_menu(&app, sync_app::MENU_OFF);
        let off_ms = t.elapsed().as_secs_f64() * 1000.0;
        let t = Instant::now();
        sync_app::on_menu(&app, sync_app::MENU_ON);
        let on_ms = t.elapsed().as_secs_f64() * 1000.0;
        let told = crate::brave::TEST.lock().unwrap().as_ref().and_then(|h| h.shown.lock().unwrap().last().cloned()).unwrap_or_default();
        // The hold ends now, so this line does not lean on the read timeout (its own control).
        let _ = release_tx.send(());
        let _ = holder.join();
        let finished = sync_app::wait_runs(r0 + 1, 10);
        crate::mac::syncfs::READ_TIMEOUT_MS.store(30_000, Ordering::SeqCst);
        let rows = rows(&a_db);
        for n in [&first, &second] {
            let _ = std::fs::rename(shared.join(n), root.join(n));
        }
        let joined = rows.contains_key(&url("ow-first")) || rows.contains_key(&url("ow-second"));
        if !waiting || off_ms > 500.0 || on_ms > 500.0 || !told.contains("still finishing") || !finished || joined || sync_app::is_on() {
            return Err(format!("waiting {waiting}; Turn Off {off_ms:.0} ms; Turn On {on_ms:.0} ms told {told:?}; run ended {finished}; joined {joined}; on {}", sync_app::is_on()));
        }
        Ok(format!("with the run waiting: Turn Off {off_ms:.1} ms, Turn On {on_ms:.1} ms (\"{told}\"); the run ended and joined neither file"))
    }
}
