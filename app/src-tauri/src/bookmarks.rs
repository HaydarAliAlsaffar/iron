// Bookmarks: add, remove, list. Same address twice is one bookmark.
// `add` and `remove` are the only writers. With sync on (sync.rs), each also records its versions or
// removals and a sync op in the same transaction as the bookmark row.
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::Serialize;
use std::collections::BTreeMap;

/// Most bookmarks kept. Stops a runaway caller from filling the disk.
pub const MAX_BOOKMARKS: i64 = 10_000;
/// Longest title kept, in characters.
pub const MAX_TITLE: usize = 300;
/// Folder limits: a name is 1 to MAX_FOLDER_NAME characters, a path is at most MAX_FOLDER_DEPTH names
/// deep (the import's depth), and there are at most MAX_FOLDERS folders.
pub const MAX_FOLDER_NAME: usize = 100;
pub const MAX_FOLDER_DEPTH: usize = 32;
pub const MAX_FOLDERS: i64 = 5_000;
/// What a refused folder change says when the folder is not the one the screen showed.
pub const CHANGED: &str = "This folder changed. Look again.";

#[derive(Serialize, Debug, PartialEq)]
pub struct Bookmark {
    pub id: i64,
    pub url: String,
    pub title: String,
    pub created_ms: i64,
    /// The folder it is in; None is the top level (the bar).
    pub folder_id: Option<i64>,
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
    add_in(c, url, title, at_ms, None)
}

/// `add` with a folder. None keeps the row's folder (a rename must not move it); a new row goes to the
/// top level. Moving an existing bookmark is `move_to`.
pub fn add_in(c: &Connection, url: &str, title: &str, at_ms: i64, folder: Option<i64>) -> rusqlite::Result<i64> {
    if valid(url, title).is_err() {
        return Err(rusqlite::Error::InvalidParameterName("bad bookmark".into()));
    }
    let tx = write_tx(c)?;
    let id = insert_in(&tx, url, title, at_ms, folder)?;
    tx.commit()?;
    Ok(id)
}

/// The body of `add`, inside the caller's transaction (also the sync record). Over the cap, a new
/// address fails with StatementChangedRows(0) before anything is written.
fn insert_in(tx: &Transaction, url: &str, title: &str, at_ms: i64, folder: Option<i64>) -> rusqlite::Result<i64> {
    let count: i64 = tx.query_row("SELECT count(*) FROM bookmarks", [], |r| r.get(0))?;
    let known: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM bookmarks WHERE url = ?1)", [url], |r| r.get(0))?;
    if count >= MAX_BOOKMARKS && !known {
        return Err(rusqlite::Error::StatementChangedRows(0));
    }
    tx.execute(
        "INSERT INTO bookmarks (url, title, created_ms, folder_id) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(url) DO UPDATE SET title = excluded.title, folder_id = coalesce(excluded.folder_id, folder_id)",
        params![url, title, at_ms, folder],
    )?;
    crate::sync::record_add(tx, url, title, at_ms)?;
    tx.query_row("SELECT id FROM bookmarks WHERE url = ?1", [url], |r| r.get(0))
}

/// A folder of an import. `parent` is another entry of the same list, or None for a folder directly in
/// the import's own folder. `keep`: the source folder had nothing in it, so it is made anyway (a folder
/// that only holds skipped bookmarks is not made).
#[derive(Debug, Clone, PartialEq)]
pub struct ImportFolder {
    pub parent: Option<usize>,
    pub name: String,
    pub keep: bool,
}

/// One bookmark to import: address, title, time, and its folder (an index into the import's folders; None
/// is directly in the import's own folder).
pub type Import = (String, String, i64, Option<usize>);

/// A name free among the children of `parent`: `base`, else `base (2)`, `base (3)`...
fn fresh_name(c: &Connection, parent: Option<i64>, base: &str) -> rusqlite::Result<String> {
    if lookup(c, parent, base)?.is_none() {
        return Ok(base.to_string());
    }
    let cut: String = base.chars().take(MAX_FOLDER_NAME - 10).collect();
    for n in 2.. {
        let name = format!("{} ({n})", cut.trim_end());
        if lookup(c, parent, &name)?.is_none() {
            return Ok(name);
        }
    }
    unreachable!()
}

struct ImportState {
    root: Option<i64>,
    made: Vec<Option<i64>>,
}

/// The new folder for entry `idx` (None: the import's own folder), with its parents. Every one is a NEW
/// folder (a taken name gets " (2)"): an import never merges into a folder that is already there.
fn import_folder(tx: &Connection, st: &mut ImportState, folders: &[ImportFolder], root_name: &str, idx: Option<usize>, now: i64) -> rusqlite::Result<i64> {
    let (parent, name, slot) = match idx {
        None => {
            if let Some(r) = st.root {
                return Ok(r);
            }
            (None, root_name.to_string(), None)
        }
        Some(i) => {
            if let Some(f) = st.made[i] {
                return Ok(f);
            }
            (Some(import_folder(tx, st, folders, root_name, folders[i].parent, now)?), folders[i].name.clone(), Some(i))
        }
    };
    if folder_count(tx)? >= MAX_FOLDERS {
        return Err(rusqlite::Error::StatementChangedRows(0));
    }
    let name = fresh_name(tx, parent, &name)?;
    tx.execute("INSERT INTO bookmark_folders (parent_id, name, created_ms) VALUES (?1, ?2, ?3)", params![parent, name, now])?;
    let id = tx.last_insert_rowid();
    match slot {
        Some(i) => st.made[i] = Some(id),
        None => st.root = Some(id),
    }
    Ok(id)
}

/// Import, as Chrome does: everything goes into ONE new top-level folder `root_name`, with the source's
/// folders under it exactly as they were (same-named source folders stay separate). Nothing is merged into
/// a folder already in Iron. An address already bookmarked is skipped and keeps its place. One transaction
/// with the same sync records `add` writes. Returns (added, skipped); skipped are known addresses and
/// ones over a cap. Any other error, or passing `deadline`, rolls everything back and is returned.
pub fn add_batch(c: &Connection, items: &[Import], folders: &[ImportFolder], root_name: &str, deadline: std::time::Instant) -> rusqlite::Result<(usize, usize)> {
    let tx = write_tx(c)?;
    let (mut added, mut skipped) = (0, 0);
    let now = crate::db::now_ms();
    let mut st = ImportState { root: None, made: vec![None; folders.len()] };
    for (url, title, at, folder) in items {
        if std::time::Instant::now() > deadline {
            return Err(rusqlite::Error::InvalidParameterName("import took too long".into()));
        }
        if valid(url, title).is_err() || tx.query_row("SELECT EXISTS(SELECT 1 FROM bookmarks WHERE url = ?1)", [url], |r| r.get::<_, bool>(0))? {
            skipped += 1;
            continue;
        }
        let f = match import_folder(&tx, &mut st, folders, root_name, *folder, now) {
            Ok(f) => f,
            Err(rusqlite::Error::StatementChangedRows(0)) => {
                skipped += 1;
                continue;
            }
            Err(e) => return Err(e),
        };
        match insert_in(&tx, url, title, *at, Some(f)) {
            Ok(_) => added += 1,
            Err(rusqlite::Error::StatementChangedRows(0)) => skipped += 1,
            Err(e) => return Err(e),
        }
    }
    // Source folders that were empty are made too, unless the file had bookmarks and every one was already here
    // (a second import of the same file must not leave an empty skeleton).
    let skip_empty = added == 0 && !items.is_empty();
    for i in (0..folders.len()).filter(|&i| folders[i].keep && !skip_empty) {
        if std::time::Instant::now() > deadline {
            return Err(rusqlite::Error::InvalidParameterName("import took too long".into()));
        }
        match import_folder(&tx, &mut st, folders, root_name, Some(i), now) {
            Ok(_) => {}
            Err(rusqlite::Error::StatementChangedRows(0)) => skipped += 1,
            Err(e) => return Err(e),
        }
    }
    tx.commit()?;
    Ok((added, skipped))
}

/// Remove bookmark `id`, which must still have address `url` (ids can be reused after a delete).
pub fn remove_exact(c: &Connection, id: i64, url: &str) -> rusqlite::Result<usize> {
    let tx = write_tx(c)?;
    let n = tx.execute("DELETE FROM bookmarks WHERE id = ?1 AND url = ?2", params![id, url])?;
    if n > 0 {
        crate::sync::record_remove(&tx, url)?;
    }
    tx.commit()?;
    Ok(n)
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
    let mut stmt = c.prepare("SELECT id, url, title, created_ms, folder_id FROM bookmarks ORDER BY created_ms DESC, id DESC")?;
    let rows = stmt.query_map([], |r| Ok(Bookmark { id: r.get(0)?, url: r.get(1)?, title: r.get(2)?, created_ms: r.get(3)?, folder_id: r.get(4)? }))?;
    rows.collect()
}


// ---------- folders ----------

/// Selftest negative controls: IRON_BMFOLD_CONTROL=<rename|digest|popup> turns one guard off.
#[cfg(feature = "selftest")]
pub fn control(name: &str) -> bool {
    std::env::var("IRON_BMFOLD_CONTROL").is_ok_and(|v| v == name)
}

/// A folder name a person typed: control and bidi characters dropped, trimmed, 1 to 100 characters.
pub fn clean_name(raw: &str) -> Result<String, &'static str> {
    let s: String = raw.chars().filter(|&c| !bad_char(c)).collect();
    let s = s.trim();
    if s.is_empty() {
        Err("The folder needs a name.")
    } else if s.chars().count() > MAX_FOLDER_NAME {
        Err("The folder name is too long.")
    } else {
        Ok(s.to_string())
    }
}

/// A name from the import: bad parts dropped, cut to 100 characters, "Untitled folder" if nothing is left.
pub fn import_name(raw: &str) -> String {
    let s: String = raw.chars().filter(|&c| !bad_char(c)).take(MAX_FOLDER_NAME).collect();
    let s = s.trim();
    if s.is_empty() {
        "Untitled folder".into()
    } else {
        s.to_string()
    }
}

#[cfg(any(test, feature = "selftest"))]
/// The one check for a name that arrives from outside (a sync file): it must already be exactly what
/// `clean_name` makes. It is never cleaned here, because that would change a version under its id.
pub fn valid_name(s: &str) -> bool {
    !s.is_empty() && s.chars().count() <= MAX_FOLDER_NAME && !s.chars().any(bad_char) && s.trim() == s
}

#[cfg(any(test, feature = "selftest"))]
pub fn valid_path(p: &[String]) -> Result<(), &'static str> {
    if p.len() > MAX_FOLDER_DEPTH || !p.iter().all(|n| valid_name(n)) {
        return Err("bad folder path");
    }
    Ok(())
}

/// The refusals the folder writers give back to a caller (shown as they are).
type Refused = &'static str;

fn lookup(c: &Connection, parent: Option<i64>, name: &str) -> rusqlite::Result<Option<i64>> {
    c.query_row("SELECT id FROM bookmark_folders WHERE ifnull(parent_id, 0) = ifnull(?1, 0) AND name = ?2", params![parent, name], |r| r.get(0)).optional()
}

fn folder_count(c: &Connection) -> rusqlite::Result<i64> {
    c.query_row("SELECT count(*) FROM bookmark_folders", [], |r| r.get(0))
}

#[cfg(any(test, feature = "selftest"))]
/// The folder at `path`, made if missing. `[]` is the top level (None). Over the depth or the folder
/// cap it fails with StatementChangedRows(0) before anything is made.
pub fn ensure_path(tx: &Connection, path: &[String], now: i64) -> rusqlite::Result<Option<i64>> {
    if valid_path(path).is_err() {
        return Err(rusqlite::Error::StatementChangedRows(0));
    }
    let (mut parent, mut i) = (None, 0);
    while i < path.len() {
        match lookup(tx, parent, &path[i])? {
            Some(id) => {
                parent = Some(id);
                i += 1;
            }
            None => break,
        }
    }
    if i < path.len() && folder_count(tx)? + (path.len() - i) as i64 > MAX_FOLDERS {
        return Err(rusqlite::Error::StatementChangedRows(0));
    }
    for name in &path[i..] {
        tx.execute("INSERT INTO bookmark_folders (parent_id, name, created_ms) VALUES (?1, ?2, ?3)", params![parent, name, now])?;
        parent = Some(tx.last_insert_rowid());
    }
    Ok(parent)
}

/// Folder names from the top level down for folder `id`.
pub fn folder_path(c: &Connection, id: i64) -> rusqlite::Result<Vec<String>> {
    let (mut out, mut at) = (vec![], Some(id));
    while let Some(i) = at {
        if out.len() > MAX_FOLDER_DEPTH {
            return Err(rusqlite::Error::InvalidQuery); // a loop or a too deep tree: the data is damaged
        }
        let (parent, name): (Option<i64>, String) = c.query_row("SELECT parent_id, name FROM bookmark_folders WHERE id = ?1", [i], |r| Ok((r.get(0)?, r.get(1)?)))?;
        out.push(name);
        at = parent;
    }
    out.reverse();
    Ok(out)
}

#[cfg(any(test, feature = "selftest"))]
/// The folder path of the bookmark at `url` (empty at the top level or if there is no such row).
pub fn path_of(c: &Connection, url: &str) -> rusqlite::Result<Vec<String>> {
    match c.query_row("SELECT folder_id FROM bookmarks WHERE url = ?1", [url], |r| r.get::<_, Option<i64>>(0)).optional()?.flatten() {
        Some(f) => folder_path(c, f),
        None => Ok(vec![]),
    }
}

/// Every folder and bookmark, in memory (at most 5,000 and 10,000 rows).
struct Tree {
    /// id to (parent, name, created_ms)
    folders: BTreeMap<i64, (Option<i64>, String, i64)>,
    /// (id, url, title, folder)
    marks: Vec<(i64, String, String, Option<i64>)>,
    /// folder to the folders directly in it, and to the indexes of `marks` directly in it
    kids: BTreeMap<i64, Vec<i64>>,
    held: BTreeMap<i64, Vec<usize>>,
}

fn load_tree(c: &Connection) -> rusqlite::Result<Tree> {
    let mut folders = BTreeMap::new();
    for r in c.prepare("SELECT id, parent_id, name, created_ms FROM bookmark_folders")?.query_map([], |r| Ok((r.get::<_, i64>(0)?, (r.get(1)?, r.get(2)?, r.get(3)?))))? {
        let (id, f) = r?;
        folders.insert(id, f);
    }
    let marks = c.prepare("SELECT id, url, title, folder_id FROM bookmarks")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
    let mut kids: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    for (id, f) in &folders {
        if let Some(p) = f.0 {
            kids.entry(p).or_default().push(*id);
        }
    }
    let mut held: BTreeMap<i64, Vec<usize>> = BTreeMap::new();
    for (i, m) in marks.iter().enumerate() {
        if let Some(f) = m.3 {
            held.entry(f).or_default().push(i);
        }
    }
    Ok(Tree { folders, marks, kids, held })
}

impl Tree {
    /// The folder `id` and every folder under it (parents before children), and the bookmarks in them.
    fn sub(&self, id: i64) -> (Vec<i64>, Vec<&(i64, String, String, Option<i64>)>) {
        let mut ids = vec![id];
        let mut i = 0;
        while i < ids.len() {
            let at = ids[i];
            ids.extend(self.kids.get(&at).into_iter().flatten());
            i += 1;
            if ids.len() > MAX_FOLDERS as usize + 1 {
                break; // a loop: cannot happen with the writers here, but never spin
            }
        }
        let marks = ids.iter().flat_map(|f| self.held.get(f).into_iter().flatten()).map(|&i| &self.marks[i]).collect();
        (ids, marks)
    }
}

/// What a delete shows and checks: sorted bookmark ids and addresses, and folder ids.
fn subtree_digest(folders: &[i64], marks: &[&(i64, String, String, Option<i64>)]) -> String {
    let mut f = folders.to_vec();
    f.sort_unstable();
    let mut m: Vec<(i64, &str)> = marks.iter().map(|m| (m.0, m.1.as_str())).collect();
    m.sort_unstable();
    let mut text = String::new();
    for i in f {
        text.push_str(&format!("f{i}\n"));
    }
    for (i, u) in m {
        text.push_str(&format!("b{i}\t{}\t{u}\n", u.len()));
    }
    crate::sync::sha_hex(text.as_bytes())
}

/// A folder as the screens list it: with what is under it and the digest a delete must carry back.
#[derive(Serialize, Debug, PartialEq)]
pub struct Folder {
    pub id: i64,
    pub parent_id: Option<i64>,
    pub name: String,
    pub created_ms: i64,
    /// Bookmarks and folders under it, all levels.
    pub bookmarks: usize,
    pub folders: usize,
    pub digest: String,
}

/// Every folder, parents before children (by id).
pub fn list_folders(c: &Connection) -> rusqlite::Result<Vec<Folder>> {
    let tree = load_tree(c)?;
    Ok(tree
        .folders
        .iter()
        .map(|(&id, (parent_id, name, created_ms))| {
            let (ids, marks) = tree.sub(id);
            Folder { id, parent_id: *parent_id, name: name.clone(), created_ms: *created_ms, bookmarks: marks.len(), folders: ids.len() - 1, digest: subtree_digest(&ids, &marks) }
        })
        .collect())
}

/// A new empty folder (no sync record: folders travel with their bookmarks). Returns its id.
pub fn add_folder(c: &Connection, parent: Option<i64>, name: &str, now: i64) -> rusqlite::Result<Result<i64, Refused>> {
    let Ok(name) = clean_name(name) else { return Ok(Err("The folder needs a name (up to 100 characters).")) };
    let tx = write_tx(c)?;
    let mut path = match parent {
        Some(p) => match folder_path(&tx, p).optional_missing()? {
            Some(path) => path,
            None => return Ok(Err(CHANGED)),
        },
        None => vec![],
    };
    path.push(name.clone());
    if path.len() > MAX_FOLDER_DEPTH {
        return Ok(Err("Folders are nested too deep."));
    }
    if folder_count(&tx)? >= MAX_FOLDERS {
        return Ok(Err("There are too many folders."));
    }
    if lookup(&tx, parent, &name)?.is_some() {
        return Ok(Err("A folder with that name is already here."));
    }
    tx.execute("INSERT INTO bookmark_folders (parent_id, name, created_ms) VALUES (?1, ?2, ?3)", params![parent, name, now])?;
    let id = tx.last_insert_rowid();
    tx.commit()?;
    Ok(Ok(id))
}

/// "No such row" as None, any other error as an error.
trait MissingOk<T> {
    fn optional_missing(self) -> rusqlite::Result<Option<T>>;
}
impl<T> MissingOk<T> for rusqlite::Result<T> {
    fn optional_missing(self) -> rusqlite::Result<Option<T>> {
        match self {
            Ok(v) => Ok(Some(v)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e),
        }
    }
}

/// Rename folder `id`, which must still be called `old_name`. Folders are local only: no sync op.
pub fn rename_folder(c: &Connection, id: i64, old_name: &str, name: &str) -> rusqlite::Result<Result<(), Refused>> {
    let Ok(name) = clean_name(name) else { return Ok(Err("The folder needs a name (up to 100 characters).")) };
    let tx = write_tx(c)?;
    let Some((parent, now_name)) = tx.query_row("SELECT parent_id, name FROM bookmark_folders WHERE id = ?1", [id], |r| Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, String>(1)?))).optional_missing()? else {
        return Ok(Err(CHANGED));
    };
    #[cfg(feature = "selftest")]
    let skip = control("rename");
    #[cfg(not(feature = "selftest"))]
    let skip = false;
    if now_name != old_name && !skip {
        return Ok(Err(CHANGED));
    }
    if now_name == name {
        return Ok(Ok(()));
    }
    if lookup(&tx, parent, &name)?.is_some() {
        return Ok(Err("A folder with that name is already here."));
    }
    tx.execute("UPDATE bookmark_folders SET name = ?2 WHERE id = ?1", params![id, name])?;
    tx.commit()?; // local only: folders make no sync op
    Ok(Ok(()))
}

/// Delete folder `id` and everything in it, if it is still called `name` and holds exactly what `digest`
/// says (from `list_folders`). Each bookmark gets its sync removal; folders go bottom-up.
pub fn delete_folder(c: &Connection, id: i64, name: &str, digest: &str) -> rusqlite::Result<Result<(), Refused>> {
    let tx = write_tx(c)?;
    let tree = load_tree(&tx)?;
    if tree.folders.get(&id).is_none_or(|f| f.1 != name) {
        return Ok(Err(CHANGED));
    }
    let (ids, marks) = tree.sub(id);
    #[cfg(feature = "selftest")]
    let skip = control("digest");
    #[cfg(not(feature = "selftest"))]
    let skip = false;
    if subtree_digest(&ids, &marks) != digest && !skip {
        return Ok(Err(CHANGED));
    }
    for m in &marks {
        crate::sync::record_remove(&tx, &m.1)?;
        tx.execute("DELETE FROM bookmarks WHERE id = ?1", [m.0])?;
    }
    for f in ids.iter().rev() {
        tx.execute("DELETE FROM bookmark_folders WHERE id = ?1", [f])?;
    }
    tx.commit()?;
    Ok(Ok(()))
}

/// Put bookmark `id` (which must still have address `url`) in `folder`, None for the top level. No
/// sync op (folders are local only).
pub fn move_to(c: &Connection, id: i64, url: &str, folder: Option<i64>) -> rusqlite::Result<Result<(), Refused>> {
    let tx = write_tx(c)?;
    let Some(_title) = tx.query_row("SELECT title FROM bookmarks WHERE id = ?1 AND url = ?2", params![id, url], |r| r.get::<_, String>(0)).optional_missing()? else {
        return Ok(Err("no such bookmark"));
    };
    if let Some(f) = folder {
        if tx.query_row("SELECT count(*) FROM bookmark_folders WHERE id = ?1", [f], |r| r.get::<_, i64>(0))? == 0 {
            return Ok(Err(CHANGED));
        }
    }
    tx.execute("UPDATE bookmarks SET folder_id = ?2 WHERE id = ?1", params![id, folder])?;
    tx.commit()?;
    Ok(Ok(()))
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

    // ---- folders ----

    /// A database with sync on (what `enable` leaves), so the writers' sync records can be counted.
    fn synced() -> Connection {
        let c = crate::db::open(":memory:").unwrap();
        c.execute("INSERT INTO sync_meta (one, grp, folder, replica, mac, counter, next_n, last_op, identity, enabled) VALUES (1, 'g', '/x', 'r', 'm', 0, 1, 0, 'i', 1)", []).unwrap();
        c
    }

    fn live_versions(c: &Connection) -> i64 {
        c.query_row("SELECT count(*) FROM sync_versions v WHERE NOT EXISTS (SELECT 1 FROM sync_removed r WHERE r.url = v.url AND r.vid = v.vid)", [], |r| r.get(0)).unwrap()
    }

    fn ops(c: &Connection) -> i64 {
        c.query_row("SELECT count(*) FROM sync_ops", [], |r| r.get(0)).unwrap()
    }

    fn folder(c: &Connection, parent: Option<i64>, name: &str) -> i64 {
        add_folder(c, parent, name, 1).unwrap().unwrap()
    }

    #[test]
    fn folders_add_rename_delete() {
        let c = synced();
        let work = folder(&c, None, "Work");
        let docs = folder(&c, Some(work), "Docs");
        let a = add_in(&c, "https://a.test/", "A", 1, Some(work)).unwrap();
        add_in(&c, "https://b.test/", "B", 2, Some(docs)).unwrap();
        add(&c, "https://top.test/", "Top", 3).unwrap();
        let rows = list(&c).unwrap();
        assert_eq!(rows.iter().find(|b| b.id == a).unwrap().folder_id, Some(work));
        assert_eq!(rows.iter().find(|b| b.url == "https://top.test/").unwrap().folder_id, None);
        assert_eq!(path_of(&c, "https://b.test/").unwrap(), ["Work", "Docs"]);
        // A rename of the bookmark (the card and the bar do this) keeps its folder.
        add(&c, "https://a.test/", "A renamed", 9).unwrap();
        assert_eq!(path_of(&c, "https://a.test/").unwrap(), ["Work"]);
        // Rename the folder: both bookmarks under it move to new versions; the wrong old name is refused.
        assert_eq!(rename_folder(&c, work, "Wrong", "Jobs").unwrap(), Err(CHANGED));
        rename_folder(&c, work, "Work", "  Jobs\u{202E} ").unwrap().unwrap();
        assert_eq!(path_of(&c, "https://b.test/").unwrap(), ["Jobs", "Docs"]);
        assert_eq!(list_folders(&c).unwrap().iter().find(|f| f.id == work).unwrap().name, "Jobs");
        // The list says what is under each folder.
        let l = list_folders(&c).unwrap();
        let w = l.iter().find(|f| f.id == work).unwrap();
        assert_eq!((w.bookmarks, w.folders, w.parent_id), (2, 1, None));
        // Delete: refused for another name, then done.
        let before = live_versions(&c);
        assert_eq!(delete_folder(&c, work, "Work", &w.digest).unwrap(), Err(CHANGED));
        delete_folder(&c, work, "Jobs", &w.digest).unwrap().unwrap();
        let left: Vec<String> = list(&c).unwrap().into_iter().map(|b| b.url).collect();
        assert_eq!(left, ["https://top.test/"], "the folder's bookmarks went with it");
        assert!(list_folders(&c).unwrap().is_empty());
        assert_eq!(live_versions(&c), before - 2, "each deleted bookmark got its sync removal");
    }

    #[test]
    fn unique_sibling_names() {
        let c = crate::db::open(":memory:").unwrap();
        let a = folder(&c, None, "A");
        folder(&c, Some(a), "X");
        assert!(add_folder(&c, Some(a), "X", 1).unwrap().is_err(), "same name, same parent");
        assert!(add_folder(&c, Some(a), " X ", 1).unwrap().is_err(), "cleaned before the check");
        folder(&c, None, "X"); // the same name elsewhere is fine
        let b = folder(&c, None, "B");
        assert!(rename_folder(&c, b, "B", "A").unwrap().is_err(), "rename onto a sibling");
        assert!(rename_folder(&c, b, "B", "B").unwrap().is_ok(), "same name again is nothing");
        // The index itself says no, with a top-level parent (NULL) too.
        assert!(c.execute("INSERT INTO bookmark_folders (parent_id, name, created_ms) VALUES (NULL, 'A', 1)", []).is_err());
        assert_eq!(ensure_path(&c, &["A".into(), "X".into()], 1).unwrap(), lookup(&c, Some(a), "X").unwrap(), "a path finds, not makes");
        assert_eq!(list_folders(&c).unwrap().len(), 4);
    }

    #[test]
    fn depth_and_count_caps() {
        let c = crate::db::open(":memory:").unwrap();
        let mut at = None;
        for i in 0..MAX_FOLDER_DEPTH {
            at = Some(folder(&c, at, &format!("d{i}")));
        }
        assert!(add_folder(&c, at, "one too deep", 1).unwrap().is_err());
        let deep: Vec<String> = (0..=MAX_FOLDER_DEPTH).map(|i| format!("x{i}")).collect();
        assert!(ensure_path(&c, &deep, 1).is_err(), "a path past 32");
        assert_eq!(list_folders(&c).unwrap().len(), MAX_FOLDER_DEPTH, "nothing half made");
        // The count: fill to the cap in one statement, then one more is refused, and so is a path that needs two.
        c.execute("DELETE FROM bookmark_folders", []).unwrap();
        c.execute(&format!("WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {}) INSERT INTO bookmark_folders (parent_id, name, created_ms) SELECT NULL, 'f' || i, 1 FROM n", MAX_FOLDERS - 1), []).unwrap();
        assert!(add_folder(&c, None, "last", 1).unwrap().is_ok());
        assert!(add_folder(&c, None, "over", 1).unwrap().is_err());
        assert!(matches!(ensure_path(&c, &["f1".into(), "new".into()], 1), Err(rusqlite::Error::StatementChangedRows(0))));
        assert_eq!(folder_count(&c).unwrap(), MAX_FOLDERS);
        // An import over the cap skips the bookmark and counts it, and makes no folder.
        let far = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let item = ("https://a.test/".to_string(), "A".to_string(), 1i64, None);
        assert_eq!(add_batch(&c, &[item], &[], "Imported", far).unwrap(), (0, 1));
        assert_eq!(folder_count(&c).unwrap(), MAX_FOLDERS);
    }

    #[test]
    fn delete_needs_same_digest() {
        let c = crate::db::open(":memory:").unwrap();
        let f = folder(&c, None, "F");
        add_in(&c, "https://a.test/", "A", 1, Some(f)).unwrap();
        let digest = list_folders(&c).unwrap()[0].digest.clone();
        // A bookmark arrives after the screen was drawn: the delete refuses and removes nothing.
        add_in(&c, "https://b.test/", "B", 2, Some(f)).unwrap();
        assert_eq!(delete_folder(&c, f, "F", &digest).unwrap(), Err(CHANGED));
        assert_eq!(list(&c).unwrap().len(), 2);
        // A subfolder arriving, and a bookmark swapped for another with the same count, change it too.
        let fresh = list_folders(&c).unwrap()[0].digest.clone();
        folder(&c, Some(f), "Sub");
        assert_eq!(delete_folder(&c, f, "F", &fresh).unwrap(), Err(CHANGED));
        let fresh = list_folders(&c).unwrap()[0].digest.clone();
        let b = list(&c).unwrap().into_iter().find(|b| b.url == "https://b.test/").unwrap();
        remove(&c, b.id).unwrap();
        add_in(&c, "https://c.test/", "C", 3, Some(f)).unwrap();
        assert_eq!(delete_folder(&c, f, "F", &fresh).unwrap(), Err(CHANGED), "same count, other bookmark");
        assert_eq!(delete_folder(&c, f, "F", "0000").unwrap(), Err(CHANGED));
        let fresh = list_folders(&c).unwrap()[0].digest.clone();
        assert_eq!(delete_folder(&c, f, "F", &fresh).unwrap(), Ok(()));
        assert!(list(&c).unwrap().is_empty() && list_folders(&c).unwrap().is_empty());
        // A folder id that is gone is refused, not a crash.
        assert_eq!(delete_folder(&c, f, "F", &fresh).unwrap(), Err(CHANGED));
    }

    #[test]
    fn fk_blocks_raw_delete_of_nonempty_folder() {
        let c = crate::db::open(":memory:").unwrap();
        let f = folder(&c, None, "F");
        let g = folder(&c, Some(f), "G");
        add_in(&c, "https://a.test/", "A", 1, Some(g)).unwrap();
        assert!(c.execute("DELETE FROM bookmark_folders WHERE id = ?1", [g]).is_err(), "a bookmark is in it");
        assert!(c.execute("DELETE FROM bookmark_folders WHERE id = ?1", [f]).is_err(), "a folder is in it");
        assert_eq!(list_folders(&c).unwrap().len(), 2);
        assert!(add_in(&c, "https://b.test/", "B", 1, Some(999)).is_err(), "no such folder");
        assert_eq!(list(&c).unwrap().len(), 1);
    }

    #[test]
    fn move_and_rename_make_no_sync_op() {
        let c = synced();
        let f = folder(&c, None, "F");
        let id = add(&c, "https://a.test/", "A", 1).unwrap();
        let (n, live) = (ops(&c), live_versions(&c));
        move_to(&c, id, "https://a.test/", Some(f)).unwrap().unwrap();
        rename_folder(&c, f, "F", "G").unwrap().unwrap();
        move_to(&c, id, "https://a.test/", None).unwrap().unwrap();
        assert_eq!((ops(&c), live_versions(&c)), (n, live), "folders are local only");
        assert!(move_to(&c, id, "https://other.test/", None).unwrap().is_err(), "the address must match");
        assert!(move_to(&c, id, "https://a.test/", Some(999)).unwrap().is_err(), "no such folder");
        // A rename of the bookmark keeps its folder and is an ordinary sync edit.
        move_to(&c, id, "https://a.test/", Some(f)).unwrap().unwrap();
        add(&c, "https://a.test/", "A2", 2).unwrap();
        assert_eq!(path_of(&c, "https://a.test/").unwrap(), ["G"]);
        assert!(ops(&c) > n);
    }

    #[test]
    fn remove_exact_refuses_a_stale_id() {
        let c = synced();
        let a = add(&c, "https://a.test/", "A", 1).unwrap();
        assert_eq!(remove_exact(&c, a, "https://other.test/").unwrap(), 0, "right id, wrong address");
        assert_eq!(remove_exact(&c, a + 1, "https://a.test/").unwrap(), 0, "right address, wrong id");
        assert_eq!(list(&c).unwrap().len(), 1);
        let (n, live) = (ops(&c), live_versions(&c));
        assert_eq!(remove_exact(&c, a, "https://a.test/").unwrap(), 1);
        assert!(list(&c).unwrap().is_empty() && ops(&c) > n && live_versions(&c) < live, "removed, with its sync removal");
        // The id is reused by another address: the old screen's delete does not remove it.
        let b = add(&c, "https://b.test/", "B", 2).unwrap();
        assert_eq!(b, a);
        assert_eq!(remove_exact(&c, a, "https://a.test/").unwrap(), 0);
        assert_eq!(list(&c).unwrap().len(), 1);
    }

    #[test]
    fn folder_names_are_sanitised() {
        assert_eq!(clean_name("  Work\u{202E}\n  ").unwrap(), "Work");
        assert!(clean_name("").is_err() && clean_name(" \t\u{200F} ").is_err());
        assert_eq!(clean_name(&"x".repeat(100)).unwrap().len(), 100);
        assert!(clean_name(&"x".repeat(101)).is_err());
        assert_eq!(import_name("\u{202E}\n"), "Untitled folder");
        assert_eq!(import_name(&format!("{} y", "x".repeat(99))).chars().count(), 99, "cut to 100, then trimmed");
        assert!(valid_name("Work") && valid_name("a b"));
        for bad in ["", " x", "x ", "a\u{202E}", "a\nb", &"x".repeat(101)] {
            assert!(!valid_name(bad), "{bad:?}");
        }
        let c = crate::db::open(":memory:").unwrap();
        assert!(add_folder(&c, None, "\u{202E}", 1).unwrap().is_err());
        let f = folder(&c, None, "a\u{202E}b\u{0}c");
        assert_eq!(list_folders(&c).unwrap()[0].name, "abc");
        assert_eq!(f, 1);
        assert!(ensure_path(&c, &[" bad".to_string()], 1).is_err(), "a path is never cleaned, only checked");
    }


}

/// Schema step 6: folders. No ON DELETE CASCADE: the key is NO ACTION, so code that forgets a step
/// fails and rolls back; folders are deleted bottom-up through `delete_folder`.
pub const MIGRATION: &str = r#"
    CREATE TABLE bookmark_folders (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        parent_id INTEGER REFERENCES bookmark_folders(id),
        name TEXT NOT NULL,
        created_ms INTEGER NOT NULL
    );
    CREATE UNIQUE INDEX bookmark_folders_name ON bookmark_folders(ifnull(parent_id, 0), name);
    CREATE INDEX bookmark_folders_parent ON bookmark_folders(parent_id);
    ALTER TABLE bookmarks ADD COLUMN folder_id INTEGER REFERENCES bookmark_folders(id);
    CREATE INDEX bookmarks_folder ON bookmarks(folder_id);
"#;
