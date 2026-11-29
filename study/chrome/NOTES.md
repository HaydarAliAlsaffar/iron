# Chrome

Sources: outside observation of the installed app, and Chromium source pinned
at `c510abc5a1b8`. Ids point to study/EVIDENCE.md.

## Processes
- One browser process, then helpers: renderer, GPU, and utility processes for
  network, storage, audio, video capture (O1, O2).
- Desktop uses full Site Isolation: one site per renderer (C1).
- Soft process limit by memory, then same-site reuse (C2). A spare renderer is
  kept warm so new tabs open fast (C3).
- Crashes go to chrome_crashpad_handler, a separate process (O1, C21).

## Tabs
- Lifecycle: ACTIVE, FROZEN, DISCARDED (C4). A discarded tab keeps its tab
  strip entry and history but frees its renderer; clicking it calls Load() (C5).
- Discard reasons include Memory Saver (PROACTIVE) and memory pressure (URGENT)
  (C4).

## Navigation
- beforeunload, request, redirects, MIME check, commit, loading (C6).
- Hooks: start, redirect, ready to commit, finish. Throttles can block or
  cancel at each step (C7). Brave's domain block uses one (B11).
- The address bar must tell pending URL from committed URL (C8).
- Failed loads get an error page in a special process and may retry when the
  network comes back (C9). Error codes in net_error_list.h (C10).

## Storage (per profile folder)
- `~/Library/Application Support/Google/Chrome/<Profile>` (C11).
- Files: History, Favicons, Top Sites (SQLite), Bookmarks (JSON), Cookies,
  Preferences (JSON), Local State (one per install), Sessions/Session_* and
  Tabs_* (C12 to C15).
- Session files are append-only command logs; each tab keeps serialized
  PageState per entry (C15, C16).

## Profiles
- Each profile is its own folder with its own files and processes do not mix
  data across profiles (C11, C1).

## Permissions
- Stored as content settings keyed by (site pattern, embedder pattern, type)
  (C17). One prompt at a time, queued; camera + mic grouped; embargo after
  repeated "Block" (C18).

## Downloads
- Target determiner picks the final and the intermediate path, checks danger
  type, prompts if needed (C19). File is written as `.crdownload` then renamed
  (C20).

## Crash recovery
- Clean-exit beacon: written at shutdown, read at start (C22). If missing, the
  "Restore pages?" bubble uses the session files (C15).

## Auto-update
- GoogleUpdater.app inside the bundle (O4). LaunchAgent wakes it hourly; it
  checks the server only if 5+ hours passed (C23, C24).

## UI details
- Mac shortcuts table (C26). Tab closing mode keeps widths fixed until the
  mouse leaves the strip (C27). Omnibox merges async providers by relevance
  (C25).
