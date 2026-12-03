// IRON_ONLY_DLIDS: a download row stores the file's disk identity (inode and birth time) in the db, and
// Open, Show in Finder and Delete to Trash check it. Hidden: a local fixture download, the OPENED,
// REVEALED and TRASHED counters only (no Finder, no Trash, no window).
use super::*;

impl Run {
    pub(super) fn dlids_group(&mut self) {
        tabs::GESTURE_FOR_TESTS.store(true, Ordering::SeqCst);
        let r = self.dlids_db_only();
        self.report("download ids: a finished local download has its inode and birth time in the db row (no memory copy), and Open takes it", r);
        let r = self.dlids_swapped();
        self.report("download ids: a swapped file (same size, old write time, quarantined) makes Open, Show in Finder and Delete refuse, and the row stays", r);
        let r = self.dlids_unswapped();
        self.report("download ids: an unswapped file passes Open, Show in Finder and Delete (each counted once)", r);
        let r = self.dlids_legacy();
        self.report("download ids: a legacy row with no stored id still opens, shows in Finder and goes to the Trash", r);
        let r = self.dlids_marker();
        self.report("download ids: a row with the no-id marker, or only half an id, makes Open, Show in Finder and Delete refuse (Show in Finder says there is no recorded file id)", r);
    }

    fn dlids_cols(&self, id: i64) -> Result<(Option<i64>, Option<i64>), String> {
        self.app.state::<crate::db::Db>().run(|c| c.query_row("SELECT file_ino, file_birth FROM downloads WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?))))
    }

    fn dlids_db_only(&self) -> Result<String, String> {
        let (row, path) = self.one_download("idread")?;
        let want = downloads::identity(&path).ok_or("no identity for the file")?;
        let cols = self.dlids_cols(row.id)?;
        let before = downloads::OPENED.load(Ordering::SeqCst);
        let opened = downloads::open(&self.app, row.id);
        let _ = std::fs::remove_file(&path);
        let _ = self.app.state::<crate::db::Db>().run(|c| c.execute("DELETE FROM downloads WHERE id = ?1", [row.id]));
        if row.state != "done" || cols != (Some(want.0 as i64), Some(want.1 as i64)) {
            return Err(format!("state {}, db columns {cols:?}, file {want:?}", row.state));
        }
        if opened.is_err() || downloads::OPENED.load(Ordering::SeqCst) != before + 1 {
            return Err(format!("open: {opened:?}"));
        }
        Ok("file_ino and file_birth equal the file's lstat identity; Open counted once".into())
    }

    fn dlids_swapped(&self) -> Result<String, String> {
        use downloads::{OPENED, REVEALED, TRASHED};
        let (row, path) = self.one_download("idswap")?;
        let swap = path.with_extension("swap");
        std::fs::write(&swap, "#".repeat(DL_BODY.len())).map_err(|e| e.to_string())?;
        crate::mac::ensure_quarantine(&swap)?;
        let old = std::time::UNIX_EPOCH + Duration::from_millis(row.finished_ms.unwrap_or(0).saturating_sub(60_000) as u64);
        std::fs::File::options().write(true).open(&swap).and_then(|f| f.set_modified(old)).map_err(|e| e.to_string())?;
        std::fs::rename(&swap, &path).map_err(|e| e.to_string())?;
        let (o, r, t) = (OPENED.load(Ordering::SeqCst), REVEALED.load(Ordering::SeqCst), TRASHED.load(Ordering::SeqCst));
        let (a, b, c) = (downloads::open(&self.app, row.id), downloads::reveal(&self.app, row.id), downloads::trash(&self.app, row.id));
        let kept = self.dlids_cols(row.id).is_ok();
        let counted = (OPENED.load(Ordering::SeqCst) - o, REVEALED.load(Ordering::SeqCst) - r, TRASHED.load(Ordering::SeqCst) - t);
        let _ = std::fs::remove_file(&path);
        let _ = self.app.state::<crate::db::Db>().run(|c| c.execute("DELETE FROM downloads WHERE id = ?1", [row.id]));
        let replaced = |x: &Result<(), String>| x.as_ref().is_err_and(|e| e.contains("replaced"));
        if replaced(&a) && replaced(&b) && replaced(&c) && kept && counted == (0, 0, 0) {
            Ok("all three refused with the replaced-file reason; nothing counted; the row stayed".into())
        } else {
            Err(format!("open {a:?}, reveal {b:?}, trash {c:?}, row kept {kept}, counted {counted:?}"))
        }
    }

    fn dlids_unswapped(&self) -> Result<String, String> {
        use downloads::{OPENED, REVEALED, TRASHED};
        let (row, path) = self.one_download("idgood")?;
        let (o, r, t) = (OPENED.load(Ordering::SeqCst), REVEALED.load(Ordering::SeqCst), TRASHED.load(Ordering::SeqCst));
        let (a, b, c) = (downloads::open(&self.app, row.id), downloads::reveal(&self.app, row.id), downloads::trash(&self.app, row.id));
        let counted = (OPENED.load(Ordering::SeqCst) - o, REVEALED.load(Ordering::SeqCst) - r, TRASHED.load(Ordering::SeqCst) - t);
        let gone = self.app.state::<crate::db::Db>().run(downloads::list).is_ok_and(|rows| !rows.iter().any(|x| x.id == row.id));
        // The selftest build counts the Trash call and never moves the file: tidy it here.
        let _ = std::fs::remove_file(&path);
        if a.is_ok() && b.is_ok() && c.is_ok() && counted == (1, 1, 1) && gone {
            Ok("open, reveal and trash each passed once; the row was dropped".into())
        } else {
            Err(format!("open {a:?}, reveal {b:?}, trash {c:?}, counted {counted:?}, row gone {gone}"))
        }
    }

    fn dlids_legacy(&self) -> Result<String, String> {
        let (row, path) = self.one_download("idold")?;
        self.app.state::<crate::db::Db>().run(|c| c.execute("UPDATE downloads SET file_ino = NULL, file_birth = NULL WHERE id = ?1", [row.id]))?;
        let before = downloads::OPENED.load(Ordering::SeqCst);
        let opened = downloads::open(&self.app, row.id);
        let revealed = downloads::reveal(&self.app, row.id);
        let t = downloads::TRASHED.load(Ordering::SeqCst);
        let trashed = downloads::trash(&self.app, row.id);
        let counted = downloads::TRASHED.load(Ordering::SeqCst) == t + 1;
        let _ = std::fs::remove_file(&path);
        let _ = self.app.state::<crate::db::Db>().run(|c| c.execute("DELETE FROM downloads WHERE id = ?1", [row.id]));
        if opened.is_ok() && revealed.is_ok() && trashed.is_ok() && counted && downloads::OPENED.load(Ordering::SeqCst) == before + 1 {
            Ok("a NULL-id row opens, reveals and trashes under the old checks".into())
        } else {
            Err(format!("open {opened:?}, reveal {revealed:?}, trash {trashed:?}, counted {counted}"))
        }
    }

    fn dlids_marker(&self) -> Result<String, String> {
        use downloads::{OPENED, REVEALED, TRASHED};
        let (row, path) = self.one_download("idmark")?;
        let mut bad = vec![];
        for (what, sql) in [("marker", "UPDATE downloads SET file_ino = 0, file_birth = 0 WHERE id = ?1"), ("half NULL", "UPDATE downloads SET file_ino = 5, file_birth = NULL WHERE id = ?1")] {
            self.app.state::<crate::db::Db>().run(|c| c.execute(sql, [row.id]))?;
            let (o, r, t) = (OPENED.load(Ordering::SeqCst), REVEALED.load(Ordering::SeqCst), TRASHED.load(Ordering::SeqCst));
            let (a, b, c) = (downloads::open(&self.app, row.id), downloads::reveal(&self.app, row.id), downloads::trash(&self.app, row.id));
            let none = |x: &Result<(), String>| x.as_ref().is_err_and(|e| e.contains("no recorded file id"));
            if !(none(&a) && none(&b) && none(&c)) || (OPENED.load(Ordering::SeqCst), REVEALED.load(Ordering::SeqCst), TRASHED.load(Ordering::SeqCst)) != (o, r, t) {
                bad.push(format!("{what}: open {a:?}, reveal {b:?}, trash {c:?}"));
            }
        }
        let kept = self.dlids_cols(row.id).is_ok();
        let _ = std::fs::remove_file(&path);
        let _ = self.app.state::<crate::db::Db>().run(|c| c.execute("DELETE FROM downloads WHERE id = ?1", [row.id]));
        if bad.is_empty() && kept { Ok("marker and half-NULL rows: all three refused with the no-recorded-id reason; nothing counted; the row stayed".into()) } else { Err(format!("{}; row kept {kept}", bad.join("; "))) }
    }
}
