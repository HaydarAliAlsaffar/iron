// cargo tests for sync.rs: join laws, validation, and the protocol over a simulated folder with a
// seeded scheduler that delays, reorders, duplicates and drops deliveries (one named seed per case),
// plus a crash at every boundary (the fault hook returns an error; the "restart" reopens the file).
use super::*;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("iron-sync-{}-{}-{tag}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A small seeded generator (no crate).
struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0 >> 33
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn chance(&mut self, pct: u64) -> bool {
        self.next() % 100 < pct
    }
}

// ---------- pure join laws ----------

fn random_state(r: &mut Lcg) -> State {
    let mut s = State::default();
    for _ in 0..r.below(8) {
        let url = format!("https://u{}.test/", r.below(4));
        let vid = format!("{:032x}", r.below(10));
        s.versions.insert((url.clone(), vid.clone()), Version { url, vid, title: format!("t{}", r.below(3)), created_ms: 1, counter: r.below(5) as i64 });
    }
    for _ in 0..r.below(5) {
        s.removed.insert((format!("https://u{}.test/", r.below(4)), format!("{:032x}", r.below(10))));
    }
    s
}

fn joined(a: &State, b: &State) -> State {
    let mut x = a.clone();
    x.join_state(b);
    x
}

#[test]
fn join_laws_on_500_seeded_states() {
    let mut r = Lcg(0x5eed_0001);
    for _ in 0..500 {
        // Same (url, vid) always carries the same content, as random ids guarantee in real use.
        let (a, b, c) = (random_state(&mut r), random_state(&mut r), random_state(&mut r));
        let fix = |s: &State, all: &[&State]| {
            let mut s = s.clone();
            for (k, v) in s.versions.iter_mut() {
                for o in all {
                    if let Some(w) = o.versions.get(k) {
                        *v = w.clone();
                        break;
                    }
                }
            }
            s
        };
        let all = [&a, &b, &c];
        let (a, b, c) = (fix(&a, &all), fix(&b, &all), fix(&c, &all));
        assert_eq!(joined(&a, &b), joined(&b, &a), "commutative");
        assert_eq!(joined(&joined(&a, &b), &c), joined(&a, &joined(&b, &c)), "associative");
        assert_eq!(joined(&a, &a), a, "idempotent");
        assert_eq!(joined(&joined(&a, &b), &b), joined(&a, &b), "duplicates change nothing");
        // A removal only ever hides: nothing shown in the join is absent from every part.
        let j = joined(&a, &b);
        for (u, v) in j.shown() {
            assert!(a.versions.contains_key(&(u.clone(), v.vid.clone())) || b.versions.contains_key(&(u, v.vid.clone())));
        }
        assert_eq!(joined(&a, &b).code(), joined(&b, &a).code());
    }
}

fn v(url: &str, vid: u8, title: &str, counter: i64) -> Version {
    Version { url: url.into(), vid: format!("{vid:032x}"), title: title.into(), created_ms: 1, counter }
}
fn rm(url: &str, vid: u8) -> Removed {
    Removed { url: url.into(), vid: format!("{vid:032x}") }
}

#[test]
fn concurrent_rules_pure() {
    let u = "https://a.test/";
    // Concurrent add of one URL on two Macs: one bookmark.
    let mut s = State::default();
    s.join(&[v(u, 1, "A", 1), v(u, 2, "B", 1)], &[]);
    assert_eq!(s.shown().len(), 1);
    assert_eq!(s.shown()[u].title, "B", "higher (counter, id)");
    // Delete on one Mac (removes the version it saw) vs a concurrent rename on another: the rename stays.
    let mut s = State::default();
    s.join(&[v(u, 1, "old", 1)], &[]);
    s.join(&[], &[rm(u, 1)]); // the delete
    s.join(&[v(u, 3, "renamed", 2)], &[rm(u, 1)]); // the rename
    assert_eq!(s.shown()[u].title, "renamed");
    // Concurrent renames: the higher counter shows; the other stays live but hidden.
    let mut s = State::default();
    s.join(&[v(u, 5, "x", 3), v(u, 4, "y", 4)], &[rm(u, 1)]);
    assert_eq!(s.shown()[u].title, "y");
    assert_eq!(s.live_of(u).len(), 2);
}

#[test]
fn validate_rejects_whole_file() {
    let g = new_id();
    let r = new_id();
    let good = Version { url: "https://a.test/".into(), vid: new_id(), title: "A".into(), created_ms: 1, counter: 1 };
    let (bytes, _) = encode(&g, &r, "Mac", "delta", std::slice::from_ref(&good), &[]);
    assert!(validate(&bytes, &g).is_ok());
    assert!(validate(&bytes, &new_id()).is_err(), "another group");
    let mut bad = good.clone();
    bad.title = "x\u{202E}y".into();
    let (bytes, _) = encode(&g, &r, "Mac", "delta", &[good.clone(), bad], &[]);
    assert!(validate(&bytes, &g).unwrap_err().contains("bad bookmark item"), "one bad item rejects the file");
    let mut js = good.clone();
    js.url = "javascript:alert(1)".into();
    assert!(validate(&encode(&g, &r, "Mac", "delta", &[js], &[]).0, &g).is_err());
    let (bytes, _) = encode(&g, &r, "Mac", "delta", std::slice::from_ref(&good), &[]);
    let tampered = String::from_utf8(bytes).unwrap().replace("\"A\"", "\"B\"");
    assert_eq!(validate(tampered.as_bytes(), &g).unwrap_err(), "checksum does not match");
    let newer = String::from_utf8(encode(&g, &r, "Mac", "delta", &[], &[]).0).unwrap().replace("\"format\":1", "\"format\":2");
    assert_eq!(validate(newer.as_bytes(), &g).unwrap_err(), "made by a newer Iron");
    assert!(validate(b"{\"format\":1}", &g).is_err());
    assert!(validate(&vec![b' '; MAX_FILE as usize + 1], &g).is_err());
    let many: Vec<Version> = (0..=MAX_LIVE_PER_URL).map(|_| Version { vid: new_id(), ..good.clone() }).collect();
    assert!(validate(&encode(&g, &r, "Mac", "delta", &many, &[]).0, &g).is_err(), "33 live versions of one address");
    assert!(validate(&encode(&g, "nothex", "Mac", "delta", &[], &[]).0, &g).is_err());
    assert!(validate(&encode(&g, &r, "M\u{0}", "delta", &[], &[]).0, &g).is_err());
    let id = new_id();
    assert!(sync_name(&format!("{id}.1.0011aabb.json")) && sync_name(&format!("{id}.12.0011aabb 2.json")));
    assert!(!sync_name("a.1.0011aabb.json") && !sync_name("group 2.json") && !sync_name(&format!("{id}.1.0011AABB.json")) && !sync_name(&format!("{id}.1.0011aabb\u{202E}.json")));
    assert!(!sync_name("group.json") && !sync_name(".a.json.icloud") && !sync_name("a.txt") && !sync_name(".hidden.json"));
}

// ---------- the simulated folder ----------

#[derive(Default)]
struct Cloud {
    files: Mutex<BTreeMap<String, Vec<u8>>>,
}

struct Sim {
    cloud: Arc<Cloud>,
    view: Mutex<BTreeMap<String, Vec<u8>>>,
    /// Names never delivered to this Mac.
    never: Mutex<BTreeSet<String>>,
    /// Every move into the folder fails (a full or read-only folder).
    no_put: std::sync::atomic::AtomicBool,
    /// File reads so far (the budget tests check that none happened).
    reads: std::sync::atomic::AtomicUsize,
}

impl Sim {
    fn new(cloud: &Arc<Cloud>) -> Arc<Self> {
        Arc::new(Self { cloud: cloud.clone(), view: Mutex::default(), never: Mutex::default(), no_put: Default::default(), reads: Default::default() })
    }
    /// One delivery round: each missing file arrives with `pct` chance (in random order, sometimes
    /// with a " 2" copy); files gone from the cloud leave this view with the same chance.
    fn deliver(&self, r: &mut Lcg, pct: u64, dup: bool) {
        let cloud: Vec<(String, Vec<u8>)> = self.cloud.files.lock().unwrap().iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        let never = self.never.lock().unwrap().clone();
        let mut view = self.view.lock().unwrap();
        let mut order: Vec<usize> = (0..cloud.len()).collect();
        for i in (1..order.len()).rev() {
            order.swap(i, r.below(i + 1));
        }
        for i in order {
            let (name, bytes) = &cloud[i];
            if !view.contains_key(name) && !never.contains(name) && r.chance(pct) {
                view.insert(name.clone(), bytes.clone());
                if dup && name != GROUP_FILE && r.chance(10) {
                    let copy = name.replace(".json", " 2.json");
                    self.cloud.files.lock().unwrap().entry(copy.clone()).or_insert_with(|| bytes.clone());
                    view.insert(copy, bytes.clone());
                }
            }
        }
        let gone: Vec<String> = view.keys().filter(|k| !cloud.iter().any(|(n, _)| n == *k)).cloned().collect();
        for k in gone {
            if r.chance(pct) {
                view.remove(&k);
            }
        }
    }
    fn deliver_all(&self) {
        self.deliver(&mut Lcg(1), 100, false);
    }
}

impl Folder for Sim {
    fn list(&self) -> std::io::Result<(Vec<Entry>, usize)> {
        let v = self.view.lock().unwrap();
        Ok((v.iter().map(|(n, b)| Entry { name: n.clone(), size: b.len() as u64 }).collect(), v.keys().filter(|n| !n.starts_with('.')).count()))
    }
    fn read(&self, name: &str) -> std::io::Result<Vec<u8>> {
        if name != GROUP_FILE {
            self.reads.fetch_add(1, Ordering::SeqCst);
        }
        self.view.lock().unwrap().get(name).cloned().ok_or_else(|| std::io::ErrorKind::NotFound.into())
    }
    fn put(&self, staged: &Path, name: &str) -> std::io::Result<()> {
        if self.no_put.load(Ordering::SeqCst) {
            return Err(std::io::Error::other("folder is full"));
        }
        let mut cloud = self.cloud.files.lock().unwrap();
        let mut view = self.view.lock().unwrap();
        if cloud.contains_key(name) || view.contains_key(name) {
            return Err(std::io::ErrorKind::AlreadyExists.into());
        }
        let b = std::fs::read(staged)?;
        std::fs::remove_file(staged)?; // the move
        cloud.insert(name.into(), b.clone());
        view.insert(name.into(), b);
        Ok(())
    }
    fn take(&self, name: &str, to: &Path) -> std::io::Result<()> {
        let b = self.view.lock().unwrap().remove(name).ok_or(std::io::ErrorKind::NotFound)?;
        self.cloud.files.lock().unwrap().remove(name);
        std::fs::write(to, b)
    }
}

struct Mac {
    dir: Tmp,
    db: Db,
    folder: Arc<Sim>,
    identity: String,
}

fn u(i: usize) -> String {
    format!("https://s{i}.test/")
}

impl Mac {
    fn new(cloud: &Arc<Cloud>, name: &str) -> Self {
        let dir = Tmp::new(name);
        let db = Db::new(crate::db::open_private(&dir.0.join("browser.db")).unwrap());
        Self { dir, db, folder: Sim::new(cloud), identity: format!("id-{name}") }
    }
    fn env(&self) -> Env<'_> {
        Env { db: &self.db, dir: &self.dir.0, folder: self.folder.as_ref(), identity: self.identity.clone() }
    }
    fn tick(&self) -> Status {
        tick(&self.env(), None).unwrap()
    }
    fn add(&self, url: &str, title: &str) {
        self.db.run(|c| bookmarks::add(c, url, title, 7)).unwrap();
    }
    fn del(&self, url: &str) {
        let id: i64 = self.db.run(|c| c.query_row("SELECT id FROM bookmarks WHERE url = ?1", [url], |r| r.get(0))).unwrap();
        self.db.run(|c| bookmarks::remove(c, id)).unwrap();
    }
    fn rows(&self) -> BTreeMap<String, String> {
        self.db.run(|c| Ok(rows(c)?.into_iter().map(|(u, (t, _))| (u, t)).collect())).unwrap()
    }
    fn code(&self) -> String {
        state_code(&self.db).unwrap()
    }
    fn start(&self) -> Started {
        enable(&self.env(), Path::new("/sim"), "Mac").unwrap()
    }
    fn keep_all(&self) {
        let ch = check_list(&self.env()).unwrap();
        let picks = ch.items.iter().map(|i| (i.url.clone(), true)).collect();
        check_apply(&self.env(), &picks, &ch.digest).unwrap();
    }
    /// Join an existing group: start, the check (Keep all), then a tick.
    fn join(&self) {
        self.folder.deliver_all();
        assert_eq!(self.start(), Started::Joined);
        assert_eq!(self.tick(), Status::NeedsCheck);
        self.keep_all();
        assert!(matches!(self.tick(), Status::Synced(_)));
    }
    /// A restart: the database is closed and opened again from its file.
    fn reopen(&mut self) {
        self.db = Db::new(crate::db::open_private(&self.dir.0.join("browser.db")).unwrap());
    }
}

/// Deliver everything everywhere and tick until nothing changes.
fn settle(macs: &[&Mac]) {
    for _ in 0..4 {
        for m in macs {
            m.folder.deliver_all();
            let s = m.tick();
            assert!(matches!(s, Status::Synced(_)), "{s:?}");
        }
    }
}

fn converged(macs: &[&Mac]) {
    settle(macs);
    let first = macs[0].rows();
    for m in macs {
        assert_eq!(m.rows(), first, "rows differ");
        assert_eq!(m.code(), macs[0].code(), "state codes differ");
    }
}

fn three() -> (Arc<Cloud>, Mac, Mac, Mac) {
    let cloud = Arc::new(Cloud::default());
    let (a, b, c) = (Mac::new(&cloud, "a"), Mac::new(&cloud, "b"), Mac::new(&cloud, "c"));
    a.add(&u(0), "zero");
    assert_eq!(a.start(), Started::Created { flagged: 0 });
    assert!(matches!(a.tick(), Status::Synced(_)));
    b.join();
    c.join();
    converged(&[&a, &b, &c]);
    (cloud, a, b, c)
}

#[test]
fn add_and_delete_reach_every_mac() {
    let (_cloud, a, b, c) = three();
    a.add(&u(1), "one");
    converged(&[&a, &b, &c]);
    assert_eq!(c.rows()[&u(1)], "one");
    b.del(&u(1));
    converged(&[&a, &b, &c]);
    assert!(!a.rows().contains_key(&u(1)));
    // Own files are seen at publish, so a tick never re-reads them.
    assert!(seen_names(&a.db).iter().any(|n| n.starts_with(&meta_of(&a).replica)));
}

fn meta_of(m: &Mac) -> Meta {
    m.db.run(meta).unwrap().unwrap()
}

#[test]
fn concurrent_add_delete_rename_over_the_folder() {
    let (_cloud, a, b, c) = three();
    a.add(&u(1), "from a");
    b.add(&u(1), "from b");
    converged(&[&a, &b, &c]);
    assert_eq!(a.rows().keys().filter(|k| **k == u(1)).count(), 1, "one bookmark");
    // Delete on A, concurrent rename on B: the rename stays.
    a.del(&u(1));
    b.add(&u(1), "renamed on b");
    converged(&[&a, &b, &c]);
    assert_eq!(c.rows().get(&u(1)).map(String::as_str), Some("renamed on b"));
}

#[test]
fn seed_delayed_reordered_duplicated() {
    let (cloud, a, b, c) = three();
    let macs = [&a, &b, &c];
    let mut r = Lcg(0xde1a_7ed0);
    for _round in 0..25 {
        for (i, m) in macs.iter().enumerate() {
            for _ in 0..r.below(3) {
                let url = u(1 + r.below(12));
                if m.rows().contains_key(&url) && r.chance(40) {
                    m.del(&url);
                } else {
                    m.add(&url, &format!("t{i}-{}", r.below(5)));
                }
            }
            m.folder.deliver(&mut r, 35, true);
            let s = m.tick();
            assert!(matches!(s, Status::Synced(_) | Status::Held(..)), "{s:?}");
        }
    }
    converged(&macs);
    // Each Mac shows exactly the union of every file ever published.
    let mut all = State::default();
    for b in cloud.files.lock().unwrap().values() {
        if let Ok(p) = validate(b, &meta_of(&a).group) {
            all.join(&p.versions, &p.removed);
        }
    }
    let want: BTreeMap<String, String> = all.shown().into_iter().map(|(u, v)| (u, v.title)).collect();
    assert_eq!(a.rows(), want);
}

#[test]
fn seed_never_delivered_converges_after_compact() {
    let (cloud, a, b, c) = three();
    a.add(&u(1), "one");
    assert!(matches!(a.tick(), Status::Synced(_)));
    // A's newest file never reaches C.
    let lost: Vec<String> = cloud.files.lock().unwrap().keys().filter(|n| n.starts_with(&meta_of(&a).replica)).cloned().collect();
    c.folder.never.lock().unwrap().extend(lost);
    settle(&[&a, &b, &c]);
    assert!(!c.rows().contains_key(&u(1)), "C never got it");
    assert!(compact(&a.env(), false).unwrap() > 0);
    converged(&[&a, &b, &c]);
    assert_eq!(c.rows()[&u(1)], "one");
}

/// A copy of the database file, the way a backup holds it.
fn backup_db(m: &Mac, to: &Path) {
    m.db.run(|c| c.execute("VACUUM INTO ?1", [to.to_string_lossy()])).unwrap();
}

#[test]
fn seed_restored_mac_checks_and_revives_nothing() {
    let (_cloud, a, mut b, c) = three();
    a.add(&u(1), "x");
    converged(&[&a, &b, &c]);
    let saved = b.dir.0.join("saved.db");
    backup_db(&b, &saved);
    b.del(&u(1));
    b.add(&u(2), "y");
    assert!(matches!(b.tick(), Status::Synced(_)));
    let newer: Vec<String> = b.folder.view.lock().unwrap().keys().filter(|n| !seen_before(n, &saved)).cloned().collect();
    // Restore: the old file comes back (new identity), and B's newer files are not visible yet.
    drop(std::mem::replace(&mut b.db, Db::failed("swap")));
    for s in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(b.dir.0.join(format!("browser.db{s}")));
    }
    std::fs::rename(&saved, b.dir.0.join("browser.db")).unwrap();
    b.reopen();
    b.identity = "id-b-restored".into();
    for n in &newer {
        b.folder.view.lock().unwrap().remove(n);
    }
    b.folder.never.lock().unwrap().extend(newer.iter().cloned());
    let before = b.rows();
    let files_before = b.folder.cloud.files.lock().unwrap().len();
    assert_eq!(b.tick(), Status::NeedsCheck);
    assert_eq!(b.tick(), Status::NeedsCheck);
    assert_eq!(b.rows(), before, "nothing revived, nothing deleted");
    assert_eq!(b.folder.cloud.files.lock().unwrap().len(), files_before, "nothing published");
    // The newer files arrive while the check is open: the list shows the differences.
    b.folder.never.lock().unwrap().clear();
    b.folder.deliver_all();
    let ch = check_list(&b.env()).unwrap();
    let kinds: BTreeMap<&str, &str> = ch.items.iter().map(|i| (i.url.as_str(), i.kind)).collect();
    assert_eq!(kinds.get(u(1).as_str()), Some(&"deleted"), "{:?}", ch.items);
    assert_eq!(kinds.get(u(2).as_str()), Some(&"added"));
    assert_eq!(b.rows(), before);
    let old_replica = meta_of(&b).replica;
    let picks = ch.items.iter().map(|i| (i.url.clone(), i.kind == "added")).collect();
    check_apply(&b.env(), &picks, &ch.digest).unwrap();
    assert_ne!(meta_of(&b).replica, old_replica, "a new replica id after the view");
    converged(&[&a, &b, &c]);
    assert!(!a.rows().contains_key(&u(1)) && a.rows().contains_key(&u(2)));
}

fn seen_before(name: &str, db_file: &Path) -> bool {
    let c = Connection::open(db_file).unwrap();
    c.query_row("SELECT EXISTS(SELECT 1 FROM sync_seen WHERE name = ?1)", [name], |r| r.get(0)).unwrap()
}

#[test]
fn seed_copied_data_dir_writes_different_urls() {
    let (cloud, a, b, _c) = three();
    let mut a2 = Mac::new(&cloud, "a2");
    drop(std::mem::replace(&mut a2.db, Db::failed("swap")));
    let _ = std::fs::remove_file(a2.dir.0.join("browser.db"));
    backup_db(&a, &a2.dir.0.join("browser.db"));
    a2.reopen();
    a2.identity = "id-a-copy".into();
    a2.folder.deliver_all();
    let n = cloud.files.lock().unwrap().len();
    a2.add(&u(8), "from the copy");
    a.add(&u(7), "from a");
    assert_eq!(a2.tick(), Status::NeedsCheck);
    assert_eq!(cloud.files.lock().unwrap().len(), n, "the copy publishes nothing before the check");
    a2.keep_all();
    assert_ne!(meta_of(&a2).replica, meta_of(&a).replica);
    converged(&[&a, &b, &a2]);
    assert!(b.rows().contains_key(&u(7)) && b.rows().contains_key(&u(8)));
}

#[test]
fn seed_invalid_item_rejects_the_file() {
    let (cloud, a, _b, _c) = three();
    let g = meta_of(&a).group;
    let good = Version { url: u(5), vid: new_id(), title: "fine".into(), created_ms: 1, counter: 9 };
    let bad = Version { url: u(6), vid: new_id(), title: "bad\u{202E}".into(), created_ms: 1, counter: 9 };
    let (bytes, _) = encode(&g, &new_id(), "Evil", "delta", &[good, bad], &[]);
    cloud.files.lock().unwrap().insert(format!("{}.1.aaaaaaaa.json", new_id()), bytes);
    a.folder.deliver_all();
    let s = a.tick();
    assert!(matches!(&s, Status::Waiting(w) if w.contains("bad bookmark item")), "{s:?}");
    assert!(!a.rows().contains_key(&u(5)), "no item of a bad file is used");
    assert_eq!(a.tick(), s, "not marked seen: rejected again");
}

#[test]
fn seed_delete_then_readd_between_ticks() {
    let (_cloud, a, b, c) = three();
    a.add(&u(1), "x");
    converged(&[&a, &b, &c]);
    a.del(&u(1));
    a.add(&u(1), "x");
    converged(&[&a, &b, &c]);
    assert_eq!(b.rows().get(&u(1)).map(String::as_str), Some("x"), "re-added, not deleted");
    // The same order on B, with deliveries in between that drop A's files for a round.
    b.del(&u(1));
    assert!(matches!(b.tick(), Status::Synced(_)));
    b.add(&u(1), "x2");
    converged(&[&a, &b, &c]);
    assert_eq!(a.rows()[&u(1)], "x2");
}

/// Rows and versions straight into the database (setup for the cap).
fn bulk(m: &Mac, from: usize, n: usize) {
    m.db.run(|c| {
        let tx = immediate(c)?;
        for i in from..from + n {
            tx.execute("INSERT INTO bookmarks (url, title, created_ms) VALUES (?1, 't', 1)", [u(i)])?;
            version_op(&tx, &u(i), "t", 1, 1)?;
        }
        tx.commit()
    })
    .unwrap();
}

#[test]
fn seed_merged_cap_holds() {
    let (_cloud, a, b, _c) = three();
    bulk(&a, 100, 6000);
    bulk(&b, 20_000, 6000);
    assert!(matches!(a.tick(), Status::Synced(_)));
    assert!(matches!(b.tick(), Status::Synced(_)));
    a.folder.deliver_all();
    assert_eq!(a.tick(), Status::Paused(CAP_TEXT.into()));
    assert_eq!(a.rows().len(), 6001, "nothing applied");
}

#[test]
fn a_failing_publish_still_reads_others() {
    let (_cloud, a, b, _c) = three();
    a.folder.no_put.store(true, Ordering::SeqCst);
    a.add(&u(1), "stuck in the outbox");
    b.add(&u(2), "from b");
    assert!(matches!(b.tick(), Status::Synced(_)));
    a.folder.deliver_all();
    let s = a.tick();
    assert!(matches!(&s, Status::Waiting(w) if w.contains("folder is full")), "{s:?}");
    assert!(a.rows().contains_key(&u(2)), "B's file joined anyway");
    a.folder.no_put.store(false, Ordering::SeqCst);
    converged(&[&a, &b]);
    assert!(b.rows().contains_key(&u(1)), "the outbox row went out later");
}

#[test]
fn held_join_waits_then_backs_up() {
    let (_cloud, a, b, _c) = three();
    for i in 1..=40 {
        a.add(&u(i), "t");
    }
    settle(&[&a, &b]);
    for i in 1..=30 {
        a.del(&u(i));
    }
    assert!(matches!(a.tick(), Status::Synced(_)));
    b.folder.deliver_all();
    let Status::Held(30, 41, d) = b.tick() else { panic!("not held") };
    assert_eq!(b.rows().len(), 41, "nothing removed while held");
    assert!(matches!(tick(&b.env(), Some(&d)).unwrap(), Status::Synced(_)));
    assert_eq!(b.rows().len(), 11);
    let backups = std::fs::read_dir(b.dir.0.join("sync/backup")).unwrap().count();
    assert_eq!(backups, 1);
}

#[test]
fn seed_two_compacting_at_once_and_a_mac_returning() {
    let (_cloud, a, b, c) = three();
    a.add(&u(1), "x");
    converged(&[&a, &b, &c]);
    // C goes offline with a change of its own and a stale bookmark that others delete.
    c.add(&u(3), "from c, offline");
    a.del(&u(1));
    a.add(&u(2), "y");
    settle(&[&a, &b]);
    assert!(compact_check(&a.env(), false).is_ok() && compact_check(&b.env(), false).is_ok());
    assert_eq!(a.code(), b.code());
    let ma = compact(&a.env(), false).unwrap();
    let mb = compact(&b.env(), false).unwrap();
    assert!(ma + mb > 0);
    settle(&[&a, &b]);
    assert_eq!(a.rows(), b.rows());
    // C returns: everything delivered again.
    c.folder.never.lock().unwrap().clear();
    converged(&[&a, &b, &c]);
    let rows = c.rows();
    assert!(!rows.contains_key(&u(1)), "a deleted bookmark does not come back after a Compact");
    assert!(rows.contains_key(&u(2)) && rows.contains_key(&u(3)));
    // Archived files are in A's and B's own sync/archive, never deleted.
    let archived = |m: &Mac| std::fs::read_dir(m.dir.0.join("sync/archive")).map(|d| d.count()).unwrap_or(0);
    assert!(archived(&a) + archived(&b) > 0);
}

#[test]
fn compact_refuses_while_unread() {
    let (_cloud, a, b, _c) = three();
    b.add(&u(1), "x");
    assert!(matches!(b.tick(), Status::Synced(_)));
    a.folder.deliver_all();
    let e = compact_check(&a.env(), false).unwrap_err();
    assert!(e.contains("not read yet"), "{e}");
    assert!(compact_check(&a.env(), true).unwrap_err().contains("waiting"));
    a.add(&u(2), "y");
    assert!(compact_check(&a.env(), false).is_err(), "unpublished changes");
    assert!(matches!(a.tick(), Status::Synced(_)));
    assert!(compact_check(&a.env(), false).is_ok());
}

#[test]
fn turn_off_touches_nothing_and_flagged_rows_ask() {
    let cloud = Arc::new(Cloud::default());
    let a = Mac::new(&cloud, "a");
    a.add(&u(1), "x");
    // A row from before the new title rule.
    a.db.run(|c| c.execute("INSERT INTO bookmarks (url, title, created_ms) VALUES (?1, 'bad\u{202E}', 1)", [u(2)])).unwrap();
    assert_eq!(a.start(), Started::Created { flagged: 1 });
    assert_eq!(a.tick(), Status::NeedsCheck);
    let ch = check_list(&a.env()).unwrap();
    assert_eq!(ch.items.len(), 1);
    assert_eq!(ch.items[0].kind, "flagged");
    check_apply(&a.env(), &[(u(2), true)].into_iter().collect(), &ch.digest).unwrap();
    assert!(matches!(a.tick(), Status::Synced(_)));
    assert!(a.rows().contains_key(&u(2)), "kept, not synced");
    disable(&a.db).unwrap();
    let n = cloud.files.lock().unwrap().len();
    a.add(&u(3), "z");
    assert_eq!(a.tick(), Status::Off);
    assert_eq!(cloud.files.lock().unwrap().len(), n, "off: nothing written");
    let ops: i64 = a.db.run(|c| c.query_row("SELECT count(*) FROM sync_ops", [], |r| r.get(0))).unwrap();
    assert_eq!(ops, 1, "off: no op recorded");
}

#[test]
fn paused_when_group_file_is_missing_or_other() {
    let (cloud, a, _b, _c) = three();
    cloud.files.lock().unwrap().remove(GROUP_FILE);
    a.folder.view.lock().unwrap().remove(GROUP_FILE);
    assert!(matches!(a.tick(), Status::Paused(p) if p.contains("group.json")));
    let other = format!("{{\"format\":1,\"group\":\"{}\"}}", new_id());
    a.folder.view.lock().unwrap().insert(GROUP_FILE.into(), other.into_bytes());
    assert!(matches!(a.tick(), Status::Paused(p) if p.contains("another sync group")));
    a.folder.view.lock().unwrap().insert(GROUP_FILE.into(), b"{\"format\":2,\"group\":\"x\"}".to_vec());
    assert!(matches!(a.tick(), Status::Paused(p) if p.contains("newer Iron")));
}

// ---------- crashes at every boundary ----------

fn arm(p: &'static str) {
    FAULT.with(|f| *f.borrow_mut() = Some((p, false)));
}
fn disarm() {
    FAULT.with(|f| *f.borrow_mut() = None);
}

/// Files in the cloud that hold `url` (one publication must land exactly once).
fn holding(cloud: &Cloud, url: &str) -> usize {
    cloud.files.lock().unwrap().iter().filter(|(n, b)| !n.contains(" 2") && String::from_utf8_lossy(b).contains(url)).count()
}

#[test]
fn crash_in_the_edit_transaction() {
    let (_cloud, mut a, b, _c) = three();
    arm("edit");
    assert!(a.db.run(|c| bookmarks::add(c, &u(1), "x", 1)).is_err());
    disarm();
    a.reopen();
    assert!(!a.rows().contains_key(&u(1)), "the row and its op roll back together");
    assert!(matches!(a.tick(), Status::Synced(_)));
    b.folder.deliver_all();
    b.tick();
    assert!(!b.rows().contains_key(&u(1)));
}

#[test]
fn crash_at_each_publish_boundary() {
    for point in ["outbox", "temp", "move", "finish"] {
        let (cloud, mut a, b, c) = three();
        a.add(&u(1), "x");
        arm(point);
        let s = a.tick();
        disarm();
        // "finish" fails inside the database call, whose error text is fixed (db.rs).
        assert!(matches!(&s, Status::Waiting(w) if w.contains(point) || point == "finish"), "{point}: {s:?}");
        a.reopen();
        let s = a.tick();
        assert!(matches!(s, Status::Synced(_)), "{point}: restart {s:?}");
        assert_eq!(holding(&cloud, &u(1)), 1, "{point}: published exactly once, under the stored name");
        let outbox: i64 = a.db.run(|c| c.query_row("SELECT count(*) FROM sync_outbox", [], |r| r.get(0))).unwrap();
        assert_eq!(outbox, 0, "{point}");
        converged(&[&a, &b, &c]);
        assert_eq!(c.rows()[&u(1)], "x", "{point}: nothing lost");
    }
}

#[test]
fn crash_in_the_join() {
    let (_cloud, a, mut b, c) = three();
    a.add(&u(1), "x");
    a.add(&u(2), "y");
    converged(&[&a, &b, &c]);
    for i in 1..=2 {
        a.del(&u(i));
    }
    a.tick();
    b.folder.deliver_all();
    let before = b.rows();
    arm("join");
    assert!(tick(&b.env(), None).is_err());
    disarm();
    b.reopen();
    assert_eq!(b.rows(), before, "old state after a crash in the join");
    converged(&[&a, &b, &c]);
    assert!(!b.rows().contains_key(&u(1)));
}

#[test]
fn crash_between_compact_snapshot_and_moves() {
    let (cloud, mut a, b, c) = three();
    a.add(&u(1), "x");
    converged(&[&a, &b, &c]);
    let n = cloud.files.lock().unwrap().len();
    arm("compact");
    assert!(compact(&a.env(), false).is_err());
    disarm();
    a.reopen();
    assert_eq!(cloud.files.lock().unwrap().len(), n + 1, "the snapshot is there, nothing moved");
    converged(&[&a, &b, &c]);
    assert!(compact(&a.env(), false).unwrap() > 0, "a second Compact works");
    converged(&[&a, &b, &c]);
    assert_eq!(c.rows()[&u(1)], "x");
}

#[test]
fn real_folder_round_trip() {
    // DirFolder over a temp folder: coordinated reads and no-replace moves on the Mac.
    let t = Tmp::new("dirfolder");
    let f = DirFolder { path: t.0.join("shared") };
    std::fs::create_dir_all(&f.path).unwrap();
    std::fs::write(t.0.join("a"), b"one").unwrap();
    f.put(&t.0.join("a"), "x.json").unwrap();
    assert!(!t.0.join("a").exists(), "moved");
    std::fs::write(t.0.join("b"), b"two").unwrap();
    assert_eq!(f.put(&t.0.join("b"), "x.json").unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(f.read("x.json").unwrap(), b"one");
    std::os::unix::fs::symlink(t.0.join("b"), f.path.join("link.json")).unwrap();
    let (entries, total) = f.list().unwrap();
    assert_eq!((entries.len(), total), (1, 2), "links are not listed as files");
    assert!(f.read("link.json").is_err(), "a link is not followed");
    f.take("x.json", &t.0.join("out.json")).unwrap();
    assert_eq!(f.take("x.json", &t.0.join("out2.json")).unwrap_err().kind(), std::io::ErrorKind::NotFound);
    let id = identity(&t.0.join("out.json"));
    std::fs::copy(t.0.join("out.json"), t.0.join("copy.json")).unwrap();
    assert_eq!(id, identity(&t.0.join("out.json")), "stable");
    assert_ne!(id, identity(&t.0.join("copy.json")), "a copy differs");
}

// ---------- fix round 1: a changed check list, version id clashes, the read budget ----------

fn kind_of<'a>(c: &'a Check, url: &str) -> Option<&'a str> {
    c.items.iter().find(|i| i.url == url).map(|i| i.kind)
}

#[test]
fn check_apply_refuses_a_list_that_changed() {
    let cloud = Arc::new(Cloud::default());
    let (a, b) = (Mac::new(&cloud, "a"), Mac::new(&cloud, "b"));
    a.add(&u(1), "from a");
    a.start();
    assert!(matches!(a.tick(), Status::Synced(_)));
    b.add(&u(2), "mine");
    b.folder.deliver_all();
    assert_eq!(b.start(), Started::Joined);
    let ch = check_list(&b.env()).unwrap();
    assert_eq!((kind_of(&ch, &u(1)), kind_of(&ch, &u(2))), (Some("added"), Some("here")));
    // Ali picks Drop for "Only on this Mac". Before he presses Done, A names the same address.
    a.add(&u(2), "a's name");
    a.tick();
    b.folder.deliver_all();
    let drop: BTreeMap<String, bool> = ch.items.iter().map(|i| (i.url.clone(), i.url != u(2))).collect();
    assert_eq!(check_apply(&b.env(), &drop, &ch.digest).unwrap_err(), CHANGED_TEXT, "Drop now means another thing");
    assert_eq!(b.rows().get(&u(2)).map(String::as_str), Some("mine"), "nothing applied");
    assert!(meta_of(&b).checking.is_some(), "the check stays open");
    let ch2 = check_list(&b.env()).unwrap();
    assert_eq!(kind_of(&ch2, &u(2)), Some("name"));
    // Same items, kinds and names, but one more version behind "added": the digest changes too.
    let g = meta_of(&a).group;
    let behind = Version { url: u(1), vid: new_id(), title: "from a".into(), created_ms: 1, counter: 0 };
    cloud.files.lock().unwrap().insert(format!("{}.1.bbbbbbbb.json", new_id()), encode(&g, &new_id(), "C", "delta", &[behind], &[]).0);
    b.folder.deliver_all();
    let ch3 = check_list(&b.env()).unwrap();
    assert_eq!(ch3.items, ch2.items, "the list reads the same");
    let keep: BTreeMap<String, bool> = ch2.items.iter().map(|i| (i.url.clone(), true)).collect();
    assert_eq!(check_apply(&b.env(), &keep, &ch2.digest).unwrap_err(), CHANGED_TEXT, "a version Ali never saw");
    check_apply(&b.env(), &keep, &ch3.digest).unwrap();
    assert!(meta_of(&b).checking.is_none());
    assert_eq!(b.rows().get(&u(2)).map(String::as_str), Some("mine"), "Keep on \"Name differs\" keeps this name");
}

/// Two valid files from other Macs with one version id and different titles.
fn clash_pair(g: &str) -> [(String, Vec<u8>); 2] {
    let one = Version { url: u(7), vid: new_id(), title: "one".into(), created_ms: 1, counter: 9 };
    let two = Version { title: "two".into(), ..one.clone() };
    [
        (format!("{}.1.aaaaaaaa.json", new_id()), encode(g, &new_id(), "X", "delta", &[one], &[]).0),
        (format!("{}.1.cccccccc.json", new_id()), encode(g, &new_id(), "Y", "delta", &[two], &[]).0),
    ]
}

#[test]
fn version_id_clash_pauses_in_either_order() {
    for flip in [false, true] {
        let (cloud, a, _b, _c) = three();
        let mut pair = clash_pair(&meta_of(&a).group);
        if flip {
            pair.reverse();
        }
        let [(n1, f1), (n2, f2)] = pair;
        let title = if flip { "two" } else { "one" };
        cloud.files.lock().unwrap().insert(n1.clone(), f1);
        a.folder.deliver_all();
        assert!(matches!(a.tick(), Status::Synced(_)));
        assert_eq!(a.rows().get(&u(7)).map(String::as_str), Some(title));
        cloud.files.lock().unwrap().insert(n2.clone(), f2);
        a.folder.deliver_all();
        let s = a.tick();
        assert!(matches!(&s, Status::Paused(p) if p.contains(&n2) && p.contains("one version id")), "{s:?}");
        assert_eq!(a.rows().get(&u(7)).map(String::as_str), Some(title), "the second never joins");
        assert!(!seen_names(&a.db).contains(&n2), "not marked seen");
        assert_eq!(a.tick(), s, "still paused");
        assert!(check_list(&a.env()).is_err_and(|e| e.contains("one version id")), "the check view refuses too");
    }
    // Both in one run: nothing from the run joins.
    let (cloud, a, _b, _c) = three();
    let codes = a.code();
    for (n, f) in clash_pair(&meta_of(&a).group) {
        cloud.files.lock().unwrap().insert(n, f);
    }
    a.folder.deliver_all();
    assert!(matches!(a.tick(), Status::Paused(_)));
    assert!(!a.rows().contains_key(&u(7)) && a.code() == codes, "rolled back");
    // Both in one file: the file is rejected whole and not marked seen.
    let (cloud, a, _b, _c) = three();
    let g = meta_of(&a).group;
    let one = Version { url: u(8), vid: new_id(), title: "one".into(), created_ms: 1, counter: 9 };
    let two = Version { title: "two".into(), ..one.clone() };
    let name = format!("{}.1.dddddddd.json", new_id());
    cloud.files.lock().unwrap().insert(name.clone(), encode(&g, &new_id(), "X", "delta", &[one.clone(), two], &[]).0);
    a.folder.deliver_all();
    assert!(matches!(a.tick(), Status::Waiting(w) if w.contains("two different versions with one id")));
    assert!(!a.rows().contains_key(&u(8)) && !seen_names(&a.db).contains(&name));
    // The same version twice in one file is fine.
    assert!(validate(&encode(&g, &new_id(), "X", "delta", &[one.clone(), one], &[]).0, &g).is_ok());
}

#[test]
fn a_folder_over_the_limits_pauses_before_reading() {
    let (cloud, a, _b, _c) = three();
    let reads = || a.folder.reads.load(Ordering::SeqCst);
    let quick = |what: &str| {
        let (r0, t) = (reads(), std::time::Instant::now());
        let s = a.tick();
        assert!(t.elapsed() < std::time::Duration::from_secs(2), "{what}: the run returns at once");
        assert_eq!(reads(), r0, "{what}: no file read");
        let r0 = reads();
        let e = check_list(&a.env()).unwrap_err();
        assert_eq!(reads(), r0, "{what}: the check view reads nothing either");
        (s, e)
    };
    // Over 50,000 names.
    let junk: Vec<String> = (0..=MAX_NAMES).map(|i| format!("x{i}.json")).collect();
    a.folder.view.lock().unwrap().extend(junk.iter().map(|n| (n.clone(), vec![])));
    assert_eq!(quick("names"), (Status::Paused(NAMES_TEXT.into()), NAMES_TEXT.to_string()));
    a.folder.view.lock().unwrap().retain(|n, _| !n.starts_with('x'));
    // Over 32 MB of new files (listed sizes).
    let big = vec![b' '; 7 * 1024 * 1024];
    let id = new_id();
    a.folder.view.lock().unwrap().extend((0..5).map(|i| (format!("{id}.1.b16b16b{i}.json"), big.clone())));
    assert_eq!(quick("bytes"), (Status::Paused(BUDGET_TEXT.into()), BUDGET_TEXT.to_string()));
    a.folder.view.lock().unwrap().retain(|n, _| !n.contains(".b16b16b"));
    assert!(matches!(a.tick(), Status::Synced(_)), "a clean folder syncs again");
    // Over 200,000 items: two valid files of 100,001 removals each. Read, then paused; nothing joins.
    let g = meta_of(&a).group;
    let removed_before: i64 = a.db.run(|c| c.query_row("SELECT count(*) FROM sync_removed", [], |r| r.get(0))).unwrap();
    for f in 0..2 {
        let rs: Vec<Removed> = (0..=RUN_ITEMS / 2).map(|i| Removed { url: format!("https://a.t/{i}"), vid: new_id() }).collect();
        let bytes = encode(&g, &new_id(), "X", "delta", &[], &rs).0;
        assert!(bytes.len() as u64 <= MAX_FILE);
        cloud.files.lock().unwrap().insert(format!("{}.1.eeeeeee{f}.json", new_id()), bytes);
    }
    a.folder.deliver_all();
    assert_eq!(a.tick(), Status::Paused(BUDGET_TEXT.into()));
    let removed_after: i64 = a.db.run(|c| c.query_row("SELECT count(*) FROM sync_removed", [], |r| r.get(0))).unwrap();
    assert_eq!(removed_after, removed_before, "nothing joined");
}

// ---------- fix round 2: default picks, a bound Apply, reads that wait, Turn Off, folder rules ----------

/// The picks the check view starts with (Done with no change).
fn by_default(c: &Check) -> BTreeMap<String, bool> {
    c.items.iter().map(|i| (i.url.clone(), i.keep)).collect()
}

fn restore(b: &mut Mac, saved: &Path) {
    drop(std::mem::replace(&mut b.db, Db::failed("swap")));
    for s in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(b.dir.0.join(format!("browser.db{s}")));
    }
    std::fs::rename(saved, b.dir.0.join("browser.db")).unwrap();
    b.reopen();
    b.identity = "id-b-restored".into();
}

#[test]
fn check_defaults_follow_the_union() {
    // A restore: after its backup B deleted u1 and renamed u2, and those changes reached the folder.
    let (_cloud, a, mut b, c) = three();
    a.add(&u(1), "x");
    a.add(&u(2), "old");
    converged(&[&a, &b, &c]);
    let saved = b.dir.0.join("saved.db");
    backup_db(&b, &saved);
    b.del(&u(1));
    b.add(&u(2), "new");
    converged(&[&a, &b, &c]);
    restore(&mut b, &saved);
    assert_eq!(b.tick(), Status::NeedsCheck);
    let ch = check_list(&b.env()).unwrap();
    let pick = |url: &str| ch.items.iter().find(|i| i.url == url).map(|i| (i.kind, i.keep));
    assert_eq!(pick(&u(1)), Some(("deleted", false)), "{:?}", ch.items);
    assert_eq!(pick(&u(2)), Some(("name", false)));
    check_apply(&b.env(), &by_default(&ch), &ch.digest).unwrap(); // Done, nothing changed
    converged(&[&a, &b, &c]);
    for m in [&a, &b, &c] {
        assert!(!m.rows().contains_key(&u(1)), "the delete stays");
        assert_eq!(m.rows()[&u(2)], "new", "the newer name stays");
    }
    // Sync off, a delete here, sync on again: "Deleted on this Mac while sync was off", Drop first.
    disable(&a.db).unwrap();
    a.del(&u(2));
    assert_eq!(a.start(), Started::Joined);
    assert_eq!(a.tick(), Status::NeedsCheck);
    let ch = check_list(&a.env()).unwrap();
    assert_eq!(ch.items.iter().find(|i| i.url == u(2)).map(|i| (i.kind, i.keep)), Some(("gone", false)), "{:?}", ch.items);
    check_apply(&a.env(), &by_default(&ch), &ch.digest).unwrap();
    converged(&[&a, &b, &c]);
    assert!(!b.rows().contains_key(&u(2)), "the delete made while off reaches the others");
    // A new Mac's defaults keep what it has and what the others have.
    let cloud = Arc::new(Cloud::default());
    let (p, q) = (Mac::new(&cloud, "p"), Mac::new(&cloud, "q"));
    p.add(&u(1), "p");
    p.start();
    p.tick();
    q.add(&u(2), "q");
    q.folder.deliver_all();
    q.start();
    let ch = check_list(&q.env()).unwrap();
    assert!(ch.items.iter().all(|i| i.keep && matches!(i.kind, "added" | "here")), "{:?}", ch.items);
}

#[test]
fn held_apply_is_bound_to_the_removals_shown() {
    let (_cloud, a, b, _c) = three();
    for i in 1..=40 {
        a.add(&u(i), "t");
    }
    settle(&[&a, &b]);
    for i in 1..=30 {
        a.del(&u(i));
    }
    a.tick();
    b.folder.deliver_all();
    let Status::Held(30, 41, d) = b.tick() else { panic!("not held") };
    // Before the Apply run, more deletes arrive: Apply for 30 must not remove 35.
    for i in 31..=35 {
        a.del(&u(i));
    }
    a.tick();
    b.folder.deliver_all();
    let Status::Held(35, 41, d2) = tick(&b.env(), Some(&d)).unwrap() else { panic!("did not ask again") };
    assert_eq!(b.rows().len(), 41, "nothing removed");
    assert_ne!(d, d2);
    assert!(matches!(tick(&b.env(), Some(&d2)).unwrap(), Status::Synced(_)));
    assert_eq!(b.rows().len(), 6);
}

/// The simulated folder, but Turn Off happens while the first file is read.
struct OffOnRead {
    sim: Arc<Sim>,
    db: PathBuf,
}
impl Folder for OffOnRead {
    fn list(&self) -> std::io::Result<(Vec<Entry>, usize)> {
        self.sim.list()
    }
    fn read(&self, name: &str) -> std::io::Result<Vec<u8>> {
        if name != GROUP_FILE {
            disable(&Db::new(crate::db::open_private(&self.db).unwrap())).unwrap();
        }
        self.sim.read(name)
    }
    fn put(&self, staged: &Path, name: &str) -> std::io::Result<()> {
        self.sim.put(staged, name)
    }
    fn take(&self, name: &str, to: &Path) -> std::io::Result<()> {
        self.sim.take(name, to)
    }
}

#[test]
fn turn_off_stops_a_run_between_files() {
    let (_cloud, a, b, _c) = three();
    a.add(&u(1), "one");
    a.tick();
    a.add(&u(2), "two");
    a.tick();
    b.folder.deliver_all();
    let seen = seen_names(&b.db);
    let f = OffOnRead { sim: b.folder.clone(), db: b.dir.0.join("browser.db") };
    let env = Env { db: &b.db, dir: &b.dir.0, folder: &f, identity: b.identity.clone() };
    assert_eq!(tick(&env, None).unwrap(), Status::Off);
    assert!(!b.rows().contains_key(&u(1)) && !b.rows().contains_key(&u(2)), "nothing joined after Turn Off");
    assert_eq!(seen_names(&b.db), seen);
    assert!(check_list(&env).is_err(), "the check view stops too");
}

#[cfg(target_os = "macos")]
#[test]
fn a_read_that_waits_is_skipped() {
    use crate::mac::syncfs;
    let t = Tmp::new("stall");
    let f = DirFolder { path: t.0.join("x") };
    std::fs::create_dir_all(&f.path).unwrap();
    std::fs::write(f.path.join("s.json"), b"bytes").unwrap();
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let p = f.path.join("s.json");
    let holder = std::thread::spawn(move || syncfs::hold(&p, held_tx, release_rx));
    held_rx.recv_timeout(std::time::Duration::from_secs(5)).expect("the hold is in place");
    syncfs::READ_TIMEOUT_MS.store(300, Ordering::SeqCst);
    let t0 = std::time::Instant::now();
    let e = f.read("s.json").unwrap_err();
    let waited = t0.elapsed();
    syncfs::READ_TIMEOUT_MS.store(30_000, Ordering::SeqCst);
    assert_eq!(e.kind(), std::io::ErrorKind::TimedOut);
    assert!(waited < std::time::Duration::from_secs(2), "{waited:?}");
    // The cancel frees the waiting thread while the hold is still in place.
    let end = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while syncfs::waiting() > 0 && std::time::Instant::now() < end {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(syncfs::waiting(), 0, "cancel ended the wait");
    release_tx.send(()).unwrap();
    holder.join().unwrap();
    assert_eq!(f.read("s.json").unwrap(), b"bytes", "read once the hold ends");
}

#[test]
fn folder_rules_names_empty_folder_staging_backups() {
    // Other .json files (a sync tool's "group 2.json", another app's) are ignored and never block Compact.
    let (_cloud, a, _b, _c) = three();
    for n in ["group 2.json", "notes.json", "a.1.0011aabb.json"] {
        a.folder.view.lock().unwrap().insert(n.into(), b"{}".to_vec());
    }
    assert!(matches!(a.tick(), Status::Synced(_)));
    assert!(compact_check(&a.env(), false).is_ok());
    // A new group only in an empty folder (dot files do not count).
    let cloud = Arc::new(Cloud::default());
    let m = Mac::new(&cloud, "m");
    m.folder.view.lock().unwrap().insert("Report.pdf".into(), vec![1]);
    assert!(enable(&m.env(), Path::new("/sim"), "M").is_err_and(|e| e.contains("not empty")));
    m.folder.view.lock().unwrap().clear();
    m.folder.view.lock().unwrap().insert(".DS_Store".into(), vec![1]);
    assert_eq!(m.start(), Started::Created { flagged: 0 });
    // A real folder: temp files go to its own .iron-tmp (same disk), a planted link there is refused.
    let t = Tmp::new("staging");
    let f = DirFolder { path: t.0.join("shared") };
    std::fs::create_dir_all(&f.path).unwrap();
    let db = Db::new(crate::db::open_private(&t.0.join("browser.db")).unwrap());
    db.run(|c| bookmarks::add(c, &u(1), "x", 1)).unwrap();
    let env = Env { db: &db, dir: &t.0, folder: &f, identity: "id".into() };
    enable(&env, &f.path, "R").unwrap();
    assert!(matches!(tick(&env, None).unwrap(), Status::Synced(_)));
    assert!(f.path.join(".iron-tmp").is_dir() && !t.0.join("sync/out").exists());
    assert_eq!(std::fs::read_dir(f.path.join(".iron-tmp")).unwrap().count(), 0, "the temp file was moved");
    std::fs::remove_dir(f.path.join(".iron-tmp")).unwrap();
    std::fs::create_dir(t.0.join("elsewhere")).unwrap();
    std::os::unix::fs::symlink(t.0.join("elsewhere"), f.path.join(".iron-tmp")).unwrap();
    db.run(|c| bookmarks::add(c, &u(2), "y", 2)).unwrap();
    assert!(matches!(tick(&env, None).unwrap(), Status::Waiting(w) if w.contains("not a folder")));
    assert_eq!(std::fs::read_dir(t.0.join("elsewhere")).unwrap().count(), 0, "nothing written through the link");
    // Backups: only the last 10 stay.
    for i in 0..12 {
        put_backup(&t.0, &[(u(i), ("t".to_string(), 1))].into_iter().collect()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert_eq!(std::fs::read_dir(t.0.join("sync/backup")).unwrap().count(), BACKUPS);
}

#[test]
fn folders_are_local_only() {
    let (_cloud, a, b, c) = three();
    let path_of = |m: &Mac, url: &str| m.db.run(|c| bookmarks::path_of(c, url)).unwrap();
    a.add(&u(1), "one");
    converged(&[&a, &b, &c]);
    // B files it in a folder and renames the folder: no sync op, nothing published.
    let ops = |m: &Mac| m.db.run(|c| c.query_row("SELECT count(*) FROM sync_ops", [], |r| r.get::<_, i64>(0))).unwrap();
    let before = ops(&b);
    let (id, f) = b.db.run(|c| Ok((c.query_row("SELECT id FROM bookmarks WHERE url = ?1", [u(1)], |r| r.get::<_, i64>(0))?, bookmarks::add_folder(c, None, "Mine", 1)?.unwrap()))).unwrap();
    b.db.run(|c| bookmarks::move_to(c, id, &u(1), Some(f))).unwrap().unwrap();
    b.db.run(|c| bookmarks::rename_folder(c, f, "Mine", "Mine 2")).unwrap().unwrap();
    assert_eq!(ops(&b), before);
    converged(&[&a, &b, &c]);
    assert!(path_of(&a, &u(1)).is_empty() && path_of(&c, &u(1)).is_empty(), "other Macs see no folder");
    // An incoming rename keeps B's folder; a new bookmark from A lands at the top level.
    a.add(&u(1), "one renamed");
    a.add(&u(2), "two");
    converged(&[&a, &b, &c]);
    assert_eq!(b.rows()[&u(1)], "one renamed");
    assert_eq!(path_of(&b, &u(1)), ["Mine 2"]);
    assert!(path_of(&b, &u(2)).is_empty());
}
