# Sync spec (PHASE7-COMFORT-PLAN item 6), 29/11/26

Status: built 29/11/26 (v1, bookmarks only; spike 17 in SPIKES.md; DECISIONS last row). Was: spec only.
Fixed: no paid Apple program, no CloudKit, no new crate, off until Ali turns it on, Iron stays light.
One sync store per profile: sync state lives in that profile's browser.db and `<data dir>/sync/`.
Round 3 (29/11/26): rewritten on the conservative design after two Codex FAIL rounds. No automatic
cleanup, no acks, no membership, and no deletion is ever inferred. Section 11 maps the findings.

## 1. Scope
- v1: bookmarks only (browser.db `bookmarks`: url, title, created_ms; flat, no folders today).
- Later, own spec: site modes (second commit point: sites.json plus a rule rebuild and compile).
- No: history, open tabs. Never: passwords (Apple's Passwords app), cookies and site data,
  permissions, downloads, borrowed sign-ins, pairing, user scripts, session, home.

## 2. Transport: a plain folder, iCloud Drive by default
- Ali picks a folder in an open panel, offered at `iCloud Drive/Iron Sync/`. Plain file I/O, no
  entitlement. Any synced folder (Syncthing, Dropbox) works the same and is the fallback.
- Assumed from the folder: only "a file written here may appear on other Macs later, in any order,
  more than once, or never". No delivery proof, no push, no conflict API. Files may be dataless.
- Not encrypted by Iron. iCloud encrypts; Apple holds the keys unless Advanced Data Protection is on.
- One sync worker thread, never main, reads and writes through NSFileCoordinator (objc2-foundation
  feature flag only). Ticks: at start, when Iron becomes active, 60 s after a bookmark change, and
  File > Sync > Sync Now. No idle timer, no file watcher, no idle wakeups.
- Trust (added 29/11/26 after review): the sha256 in each file only catches damage, it proves
  nothing about who wrote it. Anyone who can write the folder is a full peer: a shared iCloud
  folder, a family member with access, or another Mac that is compromised. Such a writer can add
  or rename bookmarks, remove up to 25 per run with no prompt (the held-join limit is per run), or
  pause every Mac with a version id clash. Within that, nothing escapes the folder and the profile.
  The later fix: a random group key kept in the Keychain on each Mac (copied once by hand when a
  Mac joins) and an HMAC over every file, so files from outside the group are rejected.

## 3. Data model: versions and removed versions (union only)
- Each bookmark state is a version: url, a version id (16 random bytes from `arc4random_buf`, hex),
  title, created_ms, and a counter (max seen + 1) used only to order titles.
- Two sets, both only grow: versions, and removed versions (url plus version id). A bookmark shows
  if it has a version that is not removed. Join = union of both sets. Order, gaps, duplicates and
  missing files cannot change the result, and a missing file can never delete anything.
- Add: a new version. Rename: a new version plus removal of the versions this Mac saw for that URL.
  Delete: removal of the versions this Mac saw. Nothing else ever removes a version.
- Edits beat concurrent deletes: a rename on another Mac makes a version the delete never named.
- Concurrent renames: both versions stay; the higher (counter, version id) gives the title shown.
  The other title is hidden and goes at the next edit. Accepted loss, stated plainly.
- Version ids are random, so two Macs sharing one replica id (copied folder) or a restored database
  cannot collide. A restore cannot bring back a deleted bookmark: its old version is in the removed
  set, and the restored Mac never mints new versions for old rows (section 7).

## 4. Local state and one validation function
- New tables in browser.db (WAL mode, so they must share the file to share a transaction):
  `sync_meta` (group, folder, replica id, Mac name, counter, last published op, identity facts, on),
  `sync_versions`, `sync_removed`, `sync_ops` (each local change, in order), `sync_outbox`,
  `sync_seen` (file name and sha256 of every file already joined).
- `bookmarks::add` and `bookmarks::remove` (the only two writers, called from main.rs) write the
  bookmark row, its versions or removals, and a `sync_ops` row in one transaction when sync is on.
- One function, `bookmarks::valid(url, title)`, used by add_bookmark, the migration of existing rows,
  and every incoming item. URL: parses, http or https, at most nav::MAX_INPUT. Title: at most
  MAX_TITLE, no control or bidi characters (a new rule on the write path, added in this build).
- Existing rows that fail are flagged, never dropped or silently changed: kept locally, not
  published, listed in the check view (section 7) as "Not synced: rename it".

## 5. Publishing: a durable outbox
- Publication N (one transaction): reserve N, build the delta (own ops after the last published op),
  store `sync_outbox` (N, file name with a random suffix, bytes, sha256, last op). Nothing else.
- Then: write the bytes to `<data dir>/sync/out/`, fsync, coordinated move into the folder. Only
  after the move succeeds, one transaction deletes the outbox row and advances the last published
  op. The dirty state is just "ops after the last published op", so it clears only then.
- Restart: every outbox row is retried with its stored name and bytes. If that name already exists
  in the folder with the same sha256, the row is done. With other bytes: status error, row kept.
- File name `<replica id>.<N>.<random 8 hex>.json`; names never collide and files are never rewritten.
- File: `{"format":1, "group", "replica", "mac" (display), "kind": "delta" or "snapshot", "versions":
  [...], "removed": [...], "sha256"}`. sha256 covers the canonical bytes without that field.

## 6. Reading and joining
- Each tick: list the group folder, take every name not in `sync_seen` (own files too, so a restored
  Mac gets back what it published), read, validate whole, join.
- Validate whole before any join: format, group, ids, sha256, every item through `bookmarks::valid`,
  at most 32 live versions per URL, file at most 8 MB (stat first). One bad item rejects the file;
  it is not marked seen, and the status names it. Rejecting can only delay adds, never delete.
- Join in one IMMEDIATE transaction, after reading with no lock held: versions, removals, bookmark
  rows, counter, `sync_seen`. A crash leaves the old state or the new one. Joins make no ops and
  publish nothing.
- Before a join that removes bookmarks: a JSON snapshot in `sync/backup/` (last 10). A join removing
  more than 25 bookmarks and more than 10 percent is held: "40 bookmarks would be removed. Apply?".
- Merged cap: a join that would pass 10,000 live bookmarks (MAX_BOOKMARKS) is not applied. Status
  "Your Macs together have over 10,000 bookmarks. Delete some, then Sync Now."

## 7. "Sync needs a check": the only recovery path
- Triggers: joining an existing group (local rows have no versions yet); the identity facts change
  (hash of `gethostuuid`, browser.db device, inode, birth time: a restore, a copy, a moved disk);
  flagged rows; any state the code cannot prove. Creating a new group gives every row a version
  directly (there is nothing to differ from).
- While open, sync stops: no publish, no join. The view lists, from an in-memory join only: "Only on
  this Mac", "Deleted on another Mac", "Added on another Mac", "Name differs", "Not synced: rename
  it". Ali picks Keep or Drop per item, or Keep all. Each pick becomes a normal local op.
- An uncertain Mac never re-adds its rows as fresh versions on its own and never applies removals
  from its own uncertain history. Only Ali's picks do that. There is no automatic repair; this view
  is the only way back. Identity change also gives a new replica id after the view closes.

## 8. Compact sync folder (manual, the only cleanup)
- Published files stay. File > Sync > Compact sync folder, run by Ali on one Mac.
- It checks first, and refuses with the reason: every file in the folder is in `sync_seen` (none
  unread, rejected, dataless or stalled); the outbox is empty; no check view or held join is open.
  Then it shows this Mac's state code (first 8 hex of sha256 over the sorted live and removed sets),
  also shown in File > Sync on every Mac, and asks Ali to confirm every Mac shows the same code.
- Then: publish a snapshot (all versions and all removed versions), read it back, then move every
  file it joined into `<data dir>/sync/archive/<DD-MM-YY>/` on this Mac. Files it never saw stay.
- Removed versions are kept forever in v1 (about 120 bytes each), so a returning or forgotten Mac
  cannot bring a deleted bookmark back even after a Compact.
- Growth, 1,000 bookmarks, 10 edits a day, a year: a full snapshot per publication would be about
  0.2 to 0.6 MB each, about 1.5 GB a year (too big). Deltas: about 500 bytes per file, 3,650 files,
  about 2 MB a year, plus about 0.4 MB of removed versions. So deltas only, a snapshot only at
  Compact. Folder cap: 50,000 names; over it sync pauses and asks for a Compact.

## 9. Stalls and failure, said plainly
- A coordinated read can hang and cannot be cancelled. That stalls all sync (joins and publishing)
  until Iron relaunches. Status "Sync stalled: waiting for iCloud on <file>", with "Retry after
  relaunch". After a relaunch that file is tried last. Local bookmarks keep working.
- Folder gone, access denied, `group.json` missing, newer or another group: sync pauses and says why.
- "Last synced 14:02" (wall clock, display only) shows only when every listed file joined.
- Off: no folder access, no thread. Turn off keeps local data, the tables and the shared files.

## 10. Tests (runnable)
- cargo test, pure: join laws (union) on 500 seeded random states (in-file LCG, no crate);
  concurrent add of one URL is one bookmark; delete vs concurrent rename keeps the rename; concurrent
  renames show the higher (counter, version id); `valid` rejects bad URLs, control and bidi
  characters; one bad item rejects a file; sha256 mismatch refused; merged cap holds.
- cargo test, protocol over a simulated folder, three Macs, a seeded scheduler that delays,
  reorders, duplicates and drops deliveries (one named seed per case): delayed and reordered files;
  a file never delivered (others converge after the publisher compacts); a restored Mac with its
  newer files invisible (check view, nothing revived, nothing deleted); a copied folder on two Macs
  writing different URLs; an invalid item in a file; delete then re-add between ticks; merged cap;
  two Macs compacting at once; a Mac returning after a Compact.
- Crash at every boundary (fault hook, selftest builds only): in the edit transaction, after the
  outbox row, after the temp write, after the move, before the outbox delete, in the join, between
  the Compact snapshot and the moves. Each restart: nothing lost, nothing revived, outbox retried.
- `IRON_ONLY_SYNC=1` selftest, hidden, two data dirs and a temp folder: add on A shows on B; delete
  on B removes on A; a copied data dir opens the check view; Compact refuses with an unread file;
  sync off touches no file. Lightness: page load +0 ms, footprint +1 MB, no idle wakeups.
- Codex `adversarial-review` on publishing, joining and Compact before Ali's hand check.

## 11. Spike 17 first (installed ad hoc build, macOS 26, a throwaway iCloud Drive folder)
1. Privacy prompt for `~/Library/Mobile Documents/com~apple~CloudDocs`? Again after a rebuild?
   What does a denial return?
2. NSFileCoordinator from a non-entitled app: works or errors? A coordinated move from Application
   Support into the folder keeps the file whole?
3. An evicted file (`brctl evict`, if present): read time and offline error; real names or
   `.x.icloud` stubs for files not yet downloaded.
4. 5,000 small files in one folder: listing time, and time for a second Mac to receive them all.
5. `gethostuuid` and browser.db birth time: stable across launches and rebuilds, new after a copy
   and a Time Machine style restore.
6. Two devices (a second Mac, or a file added on iCloud.com): delay, and any " 2" copy names.
If 1 or 2 fails, the same design runs over a folder Ali syncs with another tool. Show Ali the
fallbacks; do not pick one alone.
Findings map: deletion is only an explicit removed version (closes forks, restore revival, partial
files); no cleanup but Compact (closes acks, membership, delivery); outbox (publish crash); one
`valid` (write path mismatch); stall stated (worker).
