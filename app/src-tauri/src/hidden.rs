// Hidden pages (Phase 4 step 2): their stores, generations, owners and lifetimes. Portable.
//
// A hidden page lives in a store. A store has one owner (a sidebar job's id, or 0 for outside
// clients, who share one) and a generation number that is never used again. Teardown retires the
// store first: from that moment its number is not live. Stop, the agent switch off, the owner's end,
// 10 minutes with no tool call and "no outside client" retire stores. Step 3: an owner also has one
// store per borrowed host (a borrowed sign-in), and for outside clients one per connection too, so a
// borrow made over one connection is never seen or reused over another. Revoke, its 24 hours and its
// connection closing retire it too; a borrowed store is wiped before its end counts (`end_borrows`).
// Time limits are checked on a clock that counts sleep (`Clock`: Instant does not), with the wall
// clock as an extra "end early" signal. A borrow's 24
// hours are also checked at every look at the table, so an expired one is not live from that look on.
// Every async step on a hidden page carries the number it started with and drops its work once
// that number is not live. A later page for the same owner gets a new store with a new number and
// a new, empty WebKit store (mac/stores.rs keeps those by the same number), so nothing crosses a
// teardown.
//
// Locks:
// - STORES is a leaf. Nothing else is ever taken while it is held, and it guards a short list, so any
//   thread may read it (`is_live`) under any other lock (book, session, tab state, INPUT, job lock).
// - GATE is the boundary between a retire and the work on a hidden page. Every retire takes it, and
//   so does every hand-off that must not cross one (`admit`): on the main thread an eval, each later
//   step of a screenshot, Claude's native input, and the last look in `on_navigation` (so every load
//   of a hidden page, its first, a navigate, a redirect or a frame, is let through before a retire or
//   not at all); on a tool thread the stop check and the make of a new store, and the promote of an
//   Always grant. Work WebKit took before the retire runs out; its answer is thrown away (every wait
//   and the socket's last look check `is_live`) and the view closes at once. A visible tab (0) never
//   takes it.
//   Order: claude's job lock, then session, then GATE, then tab state, OURS (mac/input.rs), the
//   shield's state and the rule log (leaves), the database, then STORES (ENDING is a leaf as well, never taken with STORES). GATE is never held while waiting for the main thread, a socket, or session
//   or INPUT. A callback that ran inside a gated step on the same thread reuses that hold (`gated`).
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};
use tauri::AppHandle;

/// An owner's hidden pages close after this long with no tool call from it (10 minutes). The
/// selftest makes it short (`set_idle_ms`).
static IDLE_MS: AtomicU64 = AtomicU64::new(10 * 60 * 1000);
/// The outside clients' hidden pages close once no outside client has been connected for this long.
/// A short grace, so a client that reconnects at once keeps its pages.
static NO_CLIENT_MS: AtomicU64 = AtomicU64::new(10_000);
/// A retire happened since the last sweep (`tabs::reap_dead`), so the sweep has work to look at.
static SWEEP: AtomicBool = AtomicBool::new(false);
/// How long a borrowed sign-in lasts (24 hours). The selftest makes it short (`set_borrow_ms`).
static BORROW_MS: AtomicU64 = AtomicU64::new(crate::borrow::LIFE.as_millis() as u64);
/// The longest a borrow's end waits for WebKit to say the store's data is gone.
const WIPE_WAIT: Duration = Duration::from_secs(5);
/// For the ends that come from no call of their own (an outside client leaving). Set by `start`.
static APP: std::sync::OnceLock<AppHandle> = std::sync::OnceLock::new();

/// Selftest only: how long a borrow lasts, in ms.
#[cfg(feature = "selftest")]
pub fn set_borrow_ms(ms: u64) {
    BORROW_MS.store(ms, Ordering::SeqCst);
}

/// Selftest only: the idle limit, in ms.
#[cfg(feature = "selftest")]
pub fn set_idle_ms(ms: u64) {
    IDLE_MS.store(ms, Ordering::SeqCst);
}

/// Selftest only: the no-client grace, in ms.
#[cfg(feature = "selftest")]
pub fn set_no_client_ms(ms: u64) {
    NO_CLIENT_MS.store(ms, Ordering::SeqCst);
}
/// How often the lifetimes are checked.
const TICK: Duration = Duration::from_secs(1);

/// A moment on two clocks. `mono` counts the time the Mac sleeps too (`awake_or_asleep`); Rust's
/// Instant does not (it is CLOCK_UPTIME_RAW on macOS). The wall clock is an extra "end early" signal
/// only: it runs on in sleep as well, but can be set back or forward.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Clock {
    /// None: the read failed.
    mono: Option<Duration>,
    wall: SystemTime,
}

impl Clock {
    pub(crate) fn now() -> Clock {
        Clock { mono: awake_or_asleep(), wall: SystemTime::now() }
    }

    /// How long since `self`, at `now`: the sleep-counting clock, or the wall clock if it says more.
    /// A failed read at either end, a wall clock set back to before `self`, or a sleep-counting clock
    /// that reads earlier than `self` (it should never go back), counts as forever, so a limit is
    /// never stretched (it ends early instead).
    pub(crate) fn since(self, now: Clock) -> Duration {
        self.since_with_slack(now, Duration::ZERO)
    }

    /// `since`, but a wall clock set back by less than `slack` is ignored (the clock is put right a
    /// little after a wake; the pairing's day limit must not end on that). A larger step back, a
    /// failed read, or a sleep-counting clock that went back still count as forever.
    pub(crate) fn since_with_slack(self, now: Clock, slack: Duration) -> Duration {
        let (Some(start), Some(end)) = (self.mono, now.mono) else { return Duration::MAX };
        if end < start {
            return Duration::MAX;
        }
        let wall = match now.wall.duration_since(self.wall) {
            Ok(d) => d,
            Err(e) if e.duration() < slack => Duration::ZERO,
            Err(_) => return Duration::MAX,
        };
        (end - start).max(wall)
    }
}

#[cfg(target_os = "macos")]
extern "C" {
    fn clock_gettime(id: u32, tp: *mut Timespec) -> i32;
}

/// macOS <time.h>: struct timespec, and CLOCK_MONOTONIC (6, as in libc 0.2.191). Its man page: it
/// "will continue to increment while the system is asleep".
#[cfg(target_os = "macos")]
#[repr(C)]
struct Timespec {
    sec: i64,
    nsec: i64,
}
#[cfg(target_os = "macos")]
const CLOCK_MONOTONIC: u32 = 6;

/// Time since an arbitrary start, counting sleep. None: the read failed (`Clock::since` then says
/// "over", and `lend` lends nothing).
#[cfg(target_os = "macos")]
fn awake_or_asleep() -> Option<Duration> {
    #[cfg(feature = "selftest")]
    if FAIL_CLOCK.load(Ordering::SeqCst) {
        return None;
    }
    let mut t = Timespec { sec: 0, nsec: 0 };
    // SAFETY: one valid timespec to write into; the clock id is a constant macOS defines.
    let ok = unsafe { clock_gettime(CLOCK_MONOTONIC, &mut t) } == 0;
    (ok && t.sec >= 0 && (0..1_000_000_000).contains(&t.nsec)).then(|| Duration::new(t.sec as u64, t.nsec as u32))
}

/// shortcut: off the Mac, Instant since start-up (it may stop in sleep); upgrade with Windows 2c.
#[cfg(not(target_os = "macos"))]
fn awake_or_asleep() -> Option<Duration> {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    Some(START.get_or_init(Instant::now).elapsed())
}

struct Store {
    gen: u64,
    owner: u64,
    /// The outside connection a borrow was made over (agent.rs `this_conn`). 0: a sidebar job's
    /// borrow, a direct call's (selftest), and every anonymous store (outside clients share theirs).
    conn: u64,
    /// The owner's last tool call.
    last: Clock,
    /// A borrowed sign-in's exact host (step 3). None: the owner's anonymous store.
    host: Option<String>,
    /// When the borrow's copy was done and it was lent (`lend`). None while it is being copied, and
    /// for anonymous stores.
    lent: Option<Clock>,
    /// A borrow whose 24 hours are up, as seen at the first look after them (any `table()`): from that
    /// look it is not live, and the next tick retires and wipes it.
    expired: bool,
}

/// Has the owner of a store made no tool call for `limit`, at `now` (on both clocks)? The idle close
/// is checked on the lifetime tick, under GATE like every retire.
fn idle_at(now: Clock, limit: Duration) -> impl Fn(&Store) -> bool {
    move |s| s.last.since(now) >= limit
}

/// The live stores. Pure, so it is tested without a page.
#[derive(Default)]
struct Table {
    next: u64,
    live: Vec<Store>,
    /// Outside connections whose client hung up (or was pushed out) while their thread may still run
    /// a call: no new borrow is made over them. Each leaves once its thread is done (`conn_closed`).
    dead: Vec<u64>,
}

impl Table {
    /// Mark every borrow whose 24 hours (`life`) are up at `now`. Once marked it stays so. True if any
    /// was newly marked.
    fn mark(&mut self, now: Clock, life: Duration) -> bool {
        let mut any = false;
        for s in self.live.iter_mut().filter(|s| !s.expired) {
            s.expired = s.lent.is_some_and(|l| l.since(now) >= life);
            any |= s.expired;
        }
        any
    }

    /// The owner's live anonymous store, made (with a new number) if it has none.
    fn store_for(&mut self, owner: u64, now: Clock) -> u64 {
        if let Some(s) = self.live.iter().find(|s| s.owner == owner && s.host.is_none() && !s.expired) {
            return s.gen;
        }
        self.push(owner, 0, None, now)
    }

    fn push(&mut self, owner: u64, conn: u64, host: Option<String>, now: Clock) -> u64 {
        self.next += 1;
        self.live.push(Store { gen: self.next, owner, conn, last: now, host, lent: None, expired: false });
        self.next
    }

    /// A new borrowed store for (owner, connection, host), not lent yet. Err: that connection is dead
    /// (NO_CONN), or that one has a live borrow already, lent or still being asked about or copied (BUSY).
    fn new_borrow(&mut self, owner: u64, conn: u64, host: &str, now: Clock) -> Result<u64, &'static str> {
        if conn != 0 && self.dead.contains(&conn) {
            return Err(crate::borrow::NO_CONN);
        }
        if self.live.iter().any(|s| s.owner == owner && s.conn == conn && s.host.as_deref() == Some(host) && !s.expired) {
            return Err(crate::borrow::BUSY);
        }
        Ok(self.push(owner, conn, Some(host.to_string()), now))
    }

    /// The live lent store (copy done) of (owner, connection) for `host`, if any.
    fn lent(&self, owner: u64, conn: u64, host: &str) -> Option<u64> {
        self.live.iter().find(|s| s.owner == owner && s.conn == conn && s.host.as_deref() == Some(host) && s.lent.is_some() && !s.expired).map(|s| s.gen)
    }

    /// Borrowed store `gen`'s copy is done: it is lent from `now`. False if it is not live, or the
    /// clock could not be read (its 24 hours could not be counted).
    fn lend(&mut self, gen: u64, now: Clock) -> bool {
        now.mono.is_some() && self.live.iter_mut().find(|s| s.gen == gen && s.host.is_some() && !s.expired).map(|s| s.lent = Some(now)).is_some()
    }

    fn host_of(&self, gen: u64) -> Option<String> {
        self.live.iter().find(|s| s.gen == gen).and_then(|s| s.host.clone())
    }

    /// 0 is not a hidden page (a visible tab), so it is always live. A store whose time is up is not.
    fn is_live(&self, gen: u64) -> bool {
        gen == 0 || self.live.iter().any(|s| s.gen == gen && !s.expired)
    }

    /// May a call over outside connection `conn` see a page in store `gen`? Not a borrow made over
    /// another connection. (Owners are checked apart: agent_tools `visible`.)
    fn visible_to(&self, gen: u64, conn: u64) -> bool {
        self.live.iter().find(|s| s.gen == gen).is_none_or(|s| s.host.is_none() || s.conn == conn)
    }

    /// A call from `owner` over outside connection `conn` (0: a sidebar job's or a direct call): the
    /// owner's anonymous store and the borrows made over that same connection are not idle. Another
    /// connection's calls never keep a borrow alive.
    fn touch(&mut self, owner: u64, conn: u64, now: Clock) {
        self.live.iter_mut().filter(|s| s.owner == owner && !s.expired && (s.host.is_none() || s.conn == conn)).for_each(|s| s.last = now);
    }

    /// Retire every store `pick` takes. Their numbers are not live from here. Returns them.
    fn retire(&mut self, pick: impl Fn(&Store) -> bool) -> Vec<u64> {
        let gone: Vec<u64> = self.live.iter().filter(|s| pick(s)).map(|s| s.gen).collect();
        self.live.retain(|s| !gone.contains(&s.gen));
        gone
    }

    fn has_owner(&self, owner: u64) -> bool {
        self.live.iter().any(|s| s.owner == owner)
    }
}

/// A borrowed store as Iron's UI lists it, at `now`.
fn listed(s: &Store, now: Clock, life: Duration) -> Option<Lent> {
    let (host, at) = (s.host.clone()?, s.lent?);
    let left = u64::try_from(life.saturating_sub(at.since(now)).as_millis()).unwrap_or(u64::MAX);
    Some(Lent { id: s.gen, host, left_ms: left, sidebar: s.owner != 0, ending: s.expired })
}

static STORES: Mutex<Table> = Mutex::new(Table { next: 0, live: Vec::new(), dead: Vec::new() });
static GATE: Mutex<()> = Mutex::new(());

/// The table, after marking every borrow whose 24 hours are up (so every look, `is_live` included,
/// sees it gone at once, not at the next tick).
fn table() -> MutexGuard<'static, Table> {
    let mut t = STORES.lock().unwrap_or_else(|e| e.into_inner());
    if t.mark(Clock::now(), ms(&BORROW_MS)) {
        SWEEP.store(true, Ordering::SeqCst);
    }
    t
}

/// Borrows being ended (`end_borrows`): retired, still listed as ending until their wipe is done.
/// A leaf, like STORES, and never taken while STORES is held.
static ENDING: Mutex<Vec<Lent>> = Mutex::new(Vec::new());

fn ending() -> MutexGuard<'static, Vec<Lent>> {
    ENDING.lock().unwrap_or_else(|e| e.into_inner())
}

thread_local! {
    /// This thread holds GATE now (inside `gated`).
    static IN_GATE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Run `f` with GATE held. On a thread that already holds it (a WebKit callback that ran inside an
/// admitted hand-off), `f` runs under that same hold: a std Mutex is not re-entrant and would
/// deadlock. The selftest counts such nested runs (`NESTED`, expected 0).
fn gated<T>(f: impl FnOnce() -> T) -> T {
    if IN_GATE.with(std::cell::Cell::get) {
        #[cfg(feature = "selftest")]
        NESTED.fetch_add(1, Ordering::SeqCst);
        return f();
    }
    struct Out;
    impl Drop for Out {
        fn drop(&mut self) {
            IN_GATE.with(|h| h.set(false));
        }
    }
    let _g = GATE.lock().unwrap_or_else(|e| e.into_inner());
    IN_GATE.with(|h| h.set(true));
    let _out = Out; // dropped before `_g`, so the flag is clear before the gate opens
    f()
}

/// Selftest only: how many times `gated` ran inside itself on one thread.
#[cfg(feature = "selftest")]
pub static NESTED: AtomicU64 = AtomicU64::new(0);

/// Every retire: under GATE, so it waits for a WebKit operation being admitted right now, and none
/// is admitted after it.
fn retire(pick: impl Fn(&Store) -> bool) -> Vec<u64> {
    gated(|| {
        let gone = table().retire(pick);
        if !gone.is_empty() {
            SWEEP.store(true, Ordering::SeqCst);
        }
        gone
    })
}

/// Run `f` (one hand-off to WebKit, or one commit) only if store `gen` is live, with no retire able
/// to land in between. `f` must be quick, must not wait for the main thread and must take no lock
/// but tab state, OURS (mac/input.rs), the shield's leaf locks and the database. None: torn down, nothing done. 0 (a visible
/// tab) is never torn down, so its `f` runs with no gate.
pub fn admit<T>(gen: u64, f: impl FnOnce() -> T) -> Option<T> {
    if gen == 0 {
        return Some(f());
    }
    gated(|| is_live(gen).then(f))
}

/// Selftest only: hold `admit`ted work this long on the main thread, inside the gate (a retire then
/// waits), and how many times it was held.
#[cfg(feature = "selftest")]
pub static HOLD_ADMIT_MS: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "selftest")]
pub static ADMIT_HELD: AtomicU64 = AtomicU64::new(0);

/// Selftest hold inside `admit` (see HOLD_ADMIT_MS). Does nothing in a normal build.
pub fn admit_hold() {
    #[cfg(feature = "selftest")]
    {
        let ms = HOLD_ADMIT_MS.load(Ordering::SeqCst);
        if ms > 0 {
            ADMIT_HELD.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(ms));
        }
    }
}

/// The owner's live store number, made if it has none (an `open_url` with `hidden` takes it first),
/// unless the call is `stopped`. The check and the make are one step under GATE, which Stop's and a
/// job end's retire take after they change the marks: a stopped call never makes a live store.
pub fn store_unless(owner: u64, stopped: impl FnOnce() -> bool) -> Option<u64> {
    gated(|| {
        if stopped() {
            return None;
        }
        #[cfg(feature = "selftest")]
        {
            let ms = HOLD_STORE_MS.load(Ordering::SeqCst);
            if ms > 0 {
                STORE_HELD.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(ms));
            }
        }
        Some(table().store_for(owner, Clock::now()))
    })
}

/// A new borrowed store for `owner` over outside connection `conn` (0 for a sidebar job) and `host`,
/// unless the call is `stopped`: the check and the make are one step under GATE, as in
/// `store_unless`. It is made before the bar asks, so a Stop, a revoke or the connection closing
/// retires it and the bar says no. Err: stopped, or that host is already being lent to this one.
pub fn borrow_unless(owner: u64, conn: u64, host: &str, stopped: impl FnOnce() -> bool) -> Result<u64, &'static str> {
    gated(|| {
        if stopped() {
            return Err(crate::confirm::STOPPED);
        }
        table().new_borrow(owner, conn, host, Clock::now())
    })
}

/// The live lent store of (owner, connection) for `host` (copy done, time not up), if any.
pub fn lent(owner: u64, conn: u64, host: &str) -> Option<u64> {
    table().lent(owner, conn, host)
}

/// Borrowed store `gen`'s copy is done: lend it for 24 hours from now. False if it was retired.
pub fn lend(gen: u64) -> bool {
    table().lend(gen, Clock::now())
}

/// May a call over outside connection `conn` (0: a sidebar job or a direct call) see a page in store
/// `gen`? Not one in a sign-in lent over another connection.
pub fn visible_to(gen: u64, conn: u64) -> bool {
    table().visible_to(gen, conn)
}

/// The exact host store `gen` is a borrowed sign-in for. None: anonymous, a visible tab (0) or gone.
pub fn host_of(gen: u64) -> Option<String> {
    table().host_of(gen)
}

/// One lent sign-in, as Iron's own UI lists it (`agent_borrows`). No cookie, no value, ever.
#[derive(serde::Serialize, Clone, Debug, PartialEq)]
pub struct Lent {
    /// The store number (`agent_revoke` takes it).
    pub id: u64,
    pub host: String,
    pub left_ms: u64,
    /// Lent to the Claude pane's job (else to an outside client).
    pub sidebar: bool,
    /// Its end has begun (revoke, 24 hours, its client left): the pages are closing and the store is
    /// being wiped. It leaves the list once WebKit says the data is gone.
    pub ending: bool,
}

/// Every lent sign-in, oldest first, then the ones ending. One being asked about or copied is not
/// listed (Stop ends it).
pub fn borrows() -> Vec<Lent> {
    let (now, life) = (Clock::now(), ms(&BORROW_MS));
    let mut all: Vec<Lent> = table().live.iter().filter_map(|s| listed(s, now, life)).collect();
    all.extend(ending().iter().cloned());
    all
}

/// Retire the borrowed stores `pick` takes (from here no step on their pages is admitted and a bar
/// for them says no) and list them as ending until `finish` is done. One step, under the session
/// lock and GATE, as every retire.
fn take_borrows(pick: impl Fn(&Store) -> bool) -> Vec<u64> {
    let pick = |s: &Store| s.host.is_some() && pick(s);
    crate::grants::under_session(|| {
        gated(|| {
            let (now, life) = (Clock::now(), ms(&BORROW_MS));
            let mut t = table();
            let list: Vec<Lent> = t.live.iter().filter(|s| pick(s)).filter_map(|s| listed(s, now, life)).map(|l| Lent { ending: true, ..l }).collect();
            let gone = t.retire(pick);
            drop(t);
            if !gone.is_empty() {
                SWEEP.store(true, Ordering::SeqCst);
                ending().extend(list);
            }
            gone
        })
    })
}

/// The rest of a borrow's end, after `take_borrows`: no native input of those stores goes out once
/// it begins, a bar for them says no, their pages leave the tab list, and on the main thread every
/// load of theirs stops, their views close and then the stores are wiped (every cookie and all
/// website data) and let go. It waits until WebKit says the data is gone (at most 5 s); only then do
/// they leave the list. A script that was already running in a page can still send a request until
/// that main-thread step runs: Iron cannot stop JavaScript inside WebKit sooner (DECISIONS).
fn finish(app: &AppHandle, gone: &[u64], why: &str) {
    if gone.is_empty() {
        return;
    }
    crate::agent::input_barrier();
    crate::confirm::wake();
    let (any, wiped) = crate::tabs::end_stores(app, gone, WIPE_WAIT);
    if !wiped {
        crate::agent_tools::note("a sign-in wipe did not answer", "", "WebKit did not confirm in 5 seconds; the pages are closed anyway.");
    }
    ending().retain(|l| !gone.contains(&l.id));
    if any {
        crate::agent_tools::note("closed hidden pages", "", why);
    }
}

/// End the borrowed stores `pick` takes, the way revoke and expiry must (`take_borrows`, then
/// `finish`). Returns the stores that ended.
fn end_borrows(app: &AppHandle, pick: impl Fn(&Store) -> bool, why: &str) -> Vec<u64> {
    let gone = take_borrows(pick);
    finish(app, &gone, why);
    gone
}

/// Ali's Revoke (`agent_revoke`): borrowed store `gen` ends now, wiped before this returns.
pub fn revoke(app: &AppHandle, gen: u64) -> Result<(), String> {
    if end_borrows(app, |s| s.gen == gen, "Ali revoked it").is_empty() {
        return Err("That sign-in is no longer lent.".into());
    }
    crate::agent_tools::note("revoked a sign-in", "", "Ali revoked it.");
    Ok(())
}

/// A borrow that did not finish (a no at the bar, a failed or stopped copy, or no page could be
/// made for it): its store goes, wiped. Nothing stays lent.
pub fn drop_borrow(app: &AppHandle, gen: u64) {
    // Retired already (Stop, a revoke, its client left): its store still goes, wiped.
    if end_borrows(app, |s| s.gen == gen, "the borrow did not finish").is_empty() {
        let _ = crate::tabs::end_stores(app, &[gen], WIPE_WAIT);
    }
}

/// Every borrow whose time is up (its 24 hours, or 10 minutes with no call from its owner) is retired
/// on the lifetime tick (once a second; `table()` marked the expired ones at the first look) and
/// wiped on a thread of its own (`end_later`), so a slow wipe never delays the next tick.
pub fn close_expired(app: &AppHandle) {
    let (now, limit) = (Clock::now(), ms(&IDLE_MS));
    let idle = idle_at(now, limit);
    // A quick look first, so the tick takes neither the session lock nor GATE when nothing is due.
    if !table().live.iter().any(|s| s.host.is_some() && (s.expired || idle(s))) {
        return;
    }
    let hours = format!("{} hours", crate::borrow::HOURS);
    end_later(app, |s| s.expired, format!("its {hours} ended"), format!("Its {hours} ended."));
    let quiet = span(limit);
    end_later(app, &idle, format!("no tool call for {quiet}"), format!("No tool call for {quiet}."));
}

/// Retire the borrowed stores `pick` takes now (a bar for one says no from here), then wipe and close
/// them on a thread of its own, so the caller (the lifetime tick, a socket or the listener) never
/// waits for WebKit and the next end is not held up.
fn end_later(app: &AppHandle, pick: impl Fn(&Store) -> bool, why: String, text: String) {
    let gone = take_borrows(pick);
    if gone.is_empty() {
        return;
    }
    crate::confirm::wake();
    let app = app.clone();
    std::thread::spawn(move || {
        finish(&app, &gone, &why);
        crate::agent_tools::note("a borrowed sign-in ended", "", &text);
    });
}

/// Outside connection `conn` was pushed out, or (agent.rs `watch_conn`) its client hung up, while its
/// thread may still run a call. From here it is dead for good: no borrow is made over it (checked
/// under GATE, where every borrow is made). Then the sign-ins lent over it end at once, with no
/// grace: no other connection ever had them. The retire is done before this returns (a bar for one
/// says no from here); the wipe and the close run on a thread of their own, so the listener and the
/// socket threads never wait for them.
pub fn client_left(conn: u64) {
    if conn == 0 {
        return;
    }
    gated(|| {
        let mut t = table();
        if !t.dead.contains(&conn) {
            t.dead.push(conn);
        }
    });
    let Some(app) = APP.get() else { return };
    if !table().live.iter().any(|s| s.owner == 0 && s.conn == conn && s.host.is_some()) {
        return;
    }
    end_later(app, |s| s.owner == 0 && s.conn == conn, "its outside client left".into(), "The outside client that had it left.".into());
}

/// Outside connection `conn`'s thread is done (agent.rs `Slot`): as `client_left`, and then it leaves
/// the dead list, as no call can come over it any more.
pub fn conn_closed(conn: u64) {
    client_left(conn);
    table().dead.retain(|c| *c != conn);
}

/// Selftest only: every read of the sleep-counting clock fails while this is set.
#[cfg(feature = "selftest")]
pub static FAIL_CLOCK: AtomicBool = AtomicBool::new(false);

/// Selftest only: the borrowed stores still being asked about or copied (not lent yet).
#[cfg(feature = "selftest")]
pub fn copying() -> Vec<u64> {
    table().live.iter().filter(|s| s.host.is_some() && s.lent.is_none()).map(|s| s.gen).collect()
}

/// Selftest only: hold `store_unless` between its Stop check and the make, and how many times.
#[cfg(feature = "selftest")]
pub static HOLD_STORE_MS: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "selftest")]
pub static STORE_HELD: AtomicU64 = AtomicU64::new(0);

/// Is store `gen` still live? Always true for 0 (a visible tab).
pub fn is_live(gen: u64) -> bool {
    table().is_live(gen)
}

/// A tool call from `owner` over outside connection `conn` (start and end of every call): its pages
/// are not idle (`Table::touch`).
pub fn touch(owner: u64, conn: u64) {
    table().touch(owner, conn, Clock::now());
}

/// Stop and the agent switch off: every store goes. Called first, under the session lock (agent.rs).
pub fn retire_all() -> Vec<u64> {
    retire(|_| true)
}

/// The owner's end (a sidebar job): its stores go. Called first, under the session lock (agent.rs).
pub fn retire_owner(owner: u64) -> Vec<u64> {
    retire(|s| s.owner == owner)
}

/// Is there anything for the lifetime checks to look at? (No lock but STORES.)
fn idle_table() -> bool {
    table().live.is_empty() && !SWEEP.load(Ordering::SeqCst)
}

/// Does `owner` have a live store?
pub fn has_owner(owner: u64) -> bool {
    table().has_owner(owner)
}

fn ms(a: &AtomicU64) -> Duration {
    Duration::from_millis(a.load(Ordering::SeqCst))
}

/// Start the lifetime checks (once, at start-up). One thread, one quick look a second.
pub fn start(app: &AppHandle) {
    let _ = APP.set(app.clone());
    let app = app.clone();
    let _ = std::thread::Builder::new().name("hidden-life".into()).spawn(move || {
        let mut alone = None;
        loop {
            std::thread::sleep(TICK);
            // No store and no retire to sweep after: nothing to do, and no tab lock is taken.
            if idle_table() {
                alone = None;
                continue;
            }
            close_idle(&app);
            close_expired(&app);
            alone = close_alone(&app, Instant::now(), alone);
            if SWEEP.swap(false, Ordering::SeqCst) {
                crate::tabs::reap_dead(&app);
            }
        }
    });
}

/// Close the pages of every owner with no tool call for `IDLE_MS` (on both clocks, `Clock`). The
/// retire and the idle test are one step, under the session lock (so a grant's live check made under
/// it is final, as for Stop).
/// (Borrowed stores go through `close_expired`, wiped before they count as ended.)
pub fn close_idle(app: &AppHandle) {
    let (now, limit) = (Clock::now(), ms(&IDLE_MS));
    let idle = idle_at(now, limit);
    let gone = crate::grants::under_session(|| retire(|s| s.host.is_none() && idle(s)));
    close(app, &gone, &format!("no tool call for {}", span(limit)));
}

/// "10 minutes", "90 seconds": a limit in words for the log.
fn span(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 60 && s.is_multiple_of(60) {
        format!("{} minute{}", s / 60, if s == 60 { "" } else { "s" })
    } else {
        format!("{s} second{}", if s == 1 { "" } else { "s" })
    }
}

/// The outside clients' pages, once none has been connected for `NO_CLIENT_MS`. `alone` is since when
/// none has been (while they had a store); the new value comes back.
fn close_alone(app: &AppHandle, now: Instant, alone: Option<Instant>) -> Option<Instant> {
    if !has_owner(0) || crate::agent::status().clients > 0 {
        return None;
    }
    let since = alone.unwrap_or(now);
    if now.saturating_duration_since(since) < ms(&NO_CLIENT_MS) {
        return Some(since);
    }
    let gone = crate::grants::under_session(|| retire_owner(0));
    close(app, &gone, "no outside client is connected");
    None
}

/// After a retire: no native input of those stores can go out once this returns, a question about
/// them says no now, and their pages leave the tab list and close (tabs.rs `reap`).
fn close(app: &AppHandle, gens: &[u64], why: &str) {
    if gens.is_empty() {
        return;
    }
    crate::agent::input_barrier();
    crate::confirm::wake();
    if crate::tabs::reap(app, gens) {
        crate::agent_tools::note("closed hidden pages", "", why);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IDLE: Duration = Duration::from_secs(600);
    const LIFE: Duration = crate::borrow::LIFE;

    /// `t0` moved on by `d` on both clocks.
    fn after(t0: Clock, d: Duration) -> Clock {
        Clock { mono: m(t0, d), wall: t0.wall + d }
    }

    /// `t0`'s sleep-counting reading moved on by `d`.
    fn m(t0: Clock, d: Duration) -> Option<Duration> {
        t0.mono.map(|x| x + d)
    }

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn one_store_per_owner_and_a_new_number_after_a_retire() {
        let (mut t, now) = (Table::default(), Clock::now());
        let a = t.store_for(0, now);
        assert_eq!(t.store_for(0, now), a, "the same owner shares its store");
        let b = t.store_for(7, now);
        assert_ne!(a, b, "two owners never share a store");
        assert!(t.is_live(a) && t.is_live(b) && t.is_live(0));
        assert_eq!(t.retire(|s| s.owner == 0), vec![a]);
        assert!(!t.is_live(a), "a retired number is not live");
        assert!(t.is_live(b), "the other owner's store stays");
        let c = t.store_for(0, now);
        assert!(c != a && c != b, "a new store after a teardown, never an old number");
        assert!(!t.is_live(a));
        assert!(!t.is_live(999), "a number never given is not live");
    }

    #[test]
    fn retire_all_takes_every_owner() {
        let (mut t, now) = (Table::default(), Clock::now());
        let (a, b) = (t.store_for(0, now), t.store_for(3, now));
        let mut gone = t.retire(|_| true);
        gone.sort_unstable();
        assert_eq!(gone, vec![a, b]);
        assert!(!t.has_owner(0) && !t.has_owner(3));
        assert!(t.retire(|_| true).is_empty(), "a second teardown finds nothing");
        assert!(t.is_live(0), "visible tabs are never torn down here");
    }

    #[test]
    fn idle_counts_from_the_owners_last_call() {
        let (mut t, t0) = (Table::default(), Clock::now());
        let a = t.store_for(0, t0);
        let b = t.store_for(5, t0);
        // Owner 5 calls at 9 minutes; at 10 minutes only owner 0 is idle.
        t.touch(5, 0, after(t0, secs(540)));
        assert_eq!(t.retire(idle_at(after(t0, IDLE), IDLE)), vec![a]);
        assert!(t.is_live(b));
        // 599 s after its last call it is not idle yet; at 600 s it is.
        assert!(t.retire(idle_at(after(t0, secs(540 + 599)), IDLE)).is_empty());
        assert_eq!(t.retire(idle_at(after(t0, secs(540 + 600)), IDLE)), vec![b]);
    }

    #[test]
    fn the_longer_clock_counts_and_a_clock_set_back_ends_it() {
        let t0 = Clock::now();
        // The wall clock moved 11 minutes, the sleep-counting clock 1: the wall clock ends it early.
        let slept = Clock { mono: m(t0, secs(60)), wall: t0.wall + secs(660) };
        assert_eq!(t0.since(slept), secs(660));
        // The wall clock was set back an hour: the wait counts as over.
        let back = Clock { mono: m(t0, secs(5)), wall: t0.wall - secs(3600) };
        assert_eq!(t0.since(back), Duration::MAX);
        // The sleep-counting clock read earlier than the start (it should never): over, not zero.
        let mono_back = Clock { mono: t0.mono.map(|d| d - Duration::from_millis(1)), wall: t0.wall + secs(1) };
        assert_eq!(t0.since(mono_back), Duration::MAX);
        // With slack (the pairing's day limit): a wall clock put back under the slack is ignored and
        // the sleep-counting clock counts; at or past the slack, or the sleep-counting clock going
        // back, still counts as over. Plain `since` keeps no slack.
        let slack = secs(60);
        let small = Clock { mono: m(t0, secs(600)), wall: t0.wall - secs(30) };
        assert_eq!(t0.since_with_slack(small, slack), secs(600));
        assert_eq!(t0.since(small), Duration::MAX);
        let big = Clock { mono: m(t0, secs(600)), wall: t0.wall - secs(60) };
        assert_eq!(t0.since_with_slack(big, slack), Duration::MAX);
        assert_eq!(t0.since_with_slack(mono_back, slack), Duration::MAX);
        assert_eq!(t0.since_with_slack(slept, slack), secs(660), "a forward wall clock still ends it early");
        let mut t = Table::default();
        let a = t.store_for(0, t0);
        assert_eq!(t.retire(idle_at(slept, IDLE)), vec![a], "idle by the wall clock while asleep");
        let g = t.new_borrow(0, 0, "www.example.com", t0).unwrap();
        assert!(t.lend(g, t0));
        let asleep = Clock { mono: m(t0, secs(60)), wall: t0.wall + LIFE };
        assert!(t.mark(asleep, LIFE) && t.live[0].expired, "24 hours by the wall clock");
        assert!(!t.is_live(g) && t.lent(0, 0, "www.example.com").is_none());
        // Once expired it stays so, even with the clock put right again, and a call does not bring it back.
        t.touch(0, 0, t0);
        assert!(!t.mark(t0, LIFE) && !t.is_live(g));
        assert!(t.new_borrow(0, 0, "www.example.com", t0).is_ok_and(|n| n != g), "a new borrow is a new store");
    }

    #[test]
    fn the_sleep_counting_clock_reads_and_runs_on() {
        let (a, i) = (awake_or_asleep().expect("the clock reads"), Instant::now());
        std::thread::sleep(Duration::from_millis(30));
        let (b, took) = (awake_or_asleep().expect("the clock reads"), i.elapsed());
        assert!(b >= a, "it never goes back");
        // It moves with real time (Instant agrees while awake), give or take scheduling.
        assert!(b - a + Duration::from_millis(5) >= took && b - a <= took + Duration::from_millis(50), "{:?} vs {took:?}", b - a);
        // 24 hours on it end a borrow even if the wall clock did not move (a clock set back to the start).
        let t0 = Clock::now();
        let later = Clock { mono: m(t0, LIFE), wall: t0.wall };
        assert_eq!(t0.since(later), LIFE);
        let near = Clock { mono: m(t0, LIFE - secs(1)), wall: t0.wall };
        assert_eq!(t0.since(near), LIFE - secs(1));
    }

    #[test]
    fn a_failed_clock_read_never_lends_and_ends_a_borrow() {
        let (mut t, t0) = (Table::default(), Clock::now());
        let failed = Clock { mono: None, wall: t0.wall };
        // A failed read at either end counts as forever.
        assert_eq!(failed.since(t0), Duration::MAX);
        assert_eq!(t0.since(failed), Duration::MAX);
        // A failed read at the start of the 24 hours: nothing is lent.
        let g = t.new_borrow(0, 0, "www.example.com", t0).unwrap();
        assert!(!t.lend(g, failed) && t.lent(0, 0, "www.example.com").is_none());
        // Lent with a good read, then a failed read: it is expired at that look.
        assert!(t.lend(g, t0));
        assert!(t.mark(failed, LIFE) && !t.is_live(g));
        // And a failed read makes every store idle (fail closed).
        let a = t.store_for(0, t0);
        assert_eq!(t.retire(idle_at(failed, IDLE)), vec![g, a]);
    }

    #[test]
    fn a_dead_connection_gets_no_new_borrow() {
        let (mut t, now) = (Table::default(), Clock::now());
        t.dead.push(4);
        assert_eq!(t.new_borrow(0, 4, "www.example.com", now), Err(crate::borrow::NO_CONN));
        assert!(t.new_borrow(0, 5, "www.example.com", now).is_ok(), "another connection still can");
        assert!(t.new_borrow(7, 0, "www.example.com", now).is_ok(), "a sidebar job still can");
    }

    #[test]
    fn idle_for_a_borrow_counts_only_its_own_connection() {
        let (mut t, t0) = (Table::default(), Clock::now());
        let anon = t.store_for(0, t0);
        let a = t.new_borrow(0, 4, "www.example.com", t0).unwrap();
        let b = t.new_borrow(0, 5, "www.example.com", t0).unwrap();
        // Only connection 5 calls, at 9 minutes: at 10 minutes A's borrow is idle, B's and the shared
        // anonymous store are not.
        t.touch(0, 5, after(t0, secs(540)));
        let mut gone = t.retire(idle_at(after(t0, IDLE), IDLE));
        gone.sort_unstable();
        assert_eq!(gone, vec![a]);
        assert!(t.is_live(b) && t.is_live(anon));
    }

    #[test]
    fn the_log_says_the_limit_in_words() {
        assert_eq!(span(Duration::from_secs(600)), "10 minutes");
        assert_eq!(span(Duration::from_secs(60)), "1 minute");
        assert_eq!(span(Duration::from_millis(1500)), "1 second");
        assert_eq!(span(Duration::from_secs(90)), "90 seconds");
    }

    #[test]
    fn one_borrowed_store_per_owner_connection_and_host() {
        let (mut t, now) = (Table::default(), Clock::now());
        let anon = t.store_for(0, now);
        let a = t.new_borrow(0, 4, "www.example.com", now).unwrap();
        assert_ne!(a, anon, "a borrow never shares the anonymous store");
        assert_eq!(t.store_for(0, now), anon, "the anonymous store is still the owner's");
        assert_eq!(t.new_borrow(0, 4, "www.example.com", now), Err(crate::borrow::BUSY), "one at a time per host");
        assert_eq!(t.lent(0, 4, "www.example.com"), None, "not lent before its copy is done");
        let sib = t.new_borrow(0, 4, "mail.example.com", now).unwrap();
        let other = t.new_borrow(7, 0, "www.example.com", now).unwrap();
        let conn_b = t.new_borrow(0, 5, "www.example.com", now).unwrap();
        assert!(sib != a && other != a && other != sib && conn_b != a, "a sibling, another owner and another connection get their own");
        assert!(t.lend(a, now));
        assert_eq!(t.lent(0, 4, "www.example.com"), Some(a));
        assert_eq!(t.lent(7, 0, "www.example.com"), None, "another owner's borrow is not lent to this one");
        assert_eq!(t.lent(0, 5, "www.example.com"), None, "nor another connection's");
        assert!(t.visible_to(a, 4) && !t.visible_to(a, 5) && !t.visible_to(a, 0), "only its own connection sees its pages");
        assert!(t.visible_to(anon, 5) && t.visible_to(0, 5), "anonymous stores and visible tabs are not borrows");
        assert_eq!(t.host_of(a).as_deref(), Some("www.example.com"));
        assert_eq!(t.host_of(anon), None);
        assert!(!t.lend(anon, now), "an anonymous store is never lent");
        // Revoke takes that one store only.
        assert_eq!(t.retire(|s| s.gen == a), vec![a]);
        assert!(!t.is_live(a) && t.is_live(anon) && t.is_live(sib) && t.is_live(other));
        assert_eq!(t.lent(0, 4, "www.example.com"), None);
        assert!(!t.lend(a, now), "a retired borrow cannot be lent");
        let again = t.new_borrow(0, 4, "www.example.com", now).unwrap();
        assert!(again > conn_b, "a new borrow after a revoke is a new store");
        // A connection's end takes its borrows only.
        let mut gone = t.retire(|s| s.host.is_some() && s.owner == 0 && s.conn == 4);
        gone.sort_unstable();
        assert_eq!(gone, vec![sib, again]);
        assert!(t.is_live(conn_b) && t.is_live(other) && t.is_live(anon));
    }

    #[test]
    fn expiry_at_24_hours_takes_only_lent_stores() {
        let (mut t, t0) = (Table::default(), Clock::now());
        assert_eq!(LIFE, Duration::from_secs(86_400));
        let anon = t.store_for(0, t0);
        let copying = t.new_borrow(0, 0, "a.example.com", t0).unwrap();
        let lent = t.new_borrow(0, 0, "b.example.com", t0).unwrap();
        assert!(t.lend(lent, t0));
        // One second short of 24 hours nothing is over.
        let near = after(t0, LIFE - secs(1));
        assert!(!t.mark(near, LIFE));
        assert_eq!(listed(&t.live[2], near, LIFE).map(|l| (l.left_ms, l.ending)), Some((1000, false)));
        let end = after(t0, LIFE);
        assert!(t.mark(end, LIFE));
        let over: Vec<u64> = t.live.iter().filter(|s| s.expired).map(|s| s.gen).collect();
        assert_eq!(over, vec![lent]);
        assert!(t.is_live(anon) && t.is_live(copying) && !t.is_live(lent));
        assert_eq!(listed(&t.live[2], end, LIFE).map(|l| (l.left_ms, l.ending)), Some((0, true)), "listed as ending until it is wiped");
    }

    #[test]
    fn a_touch_without_a_store_makes_none() {
        let (mut t, now) = (Table::default(), Clock::now());
        t.touch(4, 0, now);
        assert!(!t.has_owner(4));
    }
}
