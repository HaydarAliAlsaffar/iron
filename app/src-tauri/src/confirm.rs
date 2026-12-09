// Agent confirms (Phase 3 step 2): Iron asks Ali before Claude acts, and waits for his answer.
// A tool thread calls `ask`, which shows the confirm bar in the chrome and blocks until one of:
// Ali answers, 120 s pass (deny), or Stop (deny). Deny by default everywhere.
//
// Allow has no command at all: the answer is Ali's real mouse press and release on the button, as
// mac.rs's event monitor sees them. Rust matches both to the button, with the press at least 1 s
// after the bar showed and the whole address on screen, and records the answer itself, under the
// same lock as the waiting thread and Stop. A keyboard or accessibility press makes no mouse event,
// a page's look-alike bar gets no chrome click, and `agent_answer` from the chrome carries only
// Deny. Rust pins the button row (y and height) itself; the chrome only says where each button is
// across (it alone can call `agent_bar`, see DECISIONS).
// An allowed confirm gives a `Pass`, bound to {tab, origin, nav, element, action, fingerprint} and to
// the Stop count. It is used once (`spend` takes it by value). `spend` checks Stop and saves the
// grant Ali chose in one section under the lock Stop takes, so a Stop either refuses the pass or
// clears what it granted. So a denied, timed out or stopped action never leaves a grant behind.
//
// Rule (as in agent.rs): nothing that can block runs while BOOK is held. Stop takes it on the main
// thread, and so does the event monitor.
use crate::grants;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager, Url};

/// No answer in this long means no.
pub const TIMEOUT: Duration = Duration::from_secs(120);
/// Presses this soon after the bar showed do not count.
pub const ARM: Duration = Duration::from_millis(1000);
/// Page words and the path are cut to this many characters.
pub const MAX_TEXT: usize = 60;
/// An upload's label: the file's path, its size and the field, on a line of its own that wraps.
/// Longer than the longest label `upload_label` builds, so the bar never cuts it.
pub const MAX_UPLOAD_LABEL: usize = 140;
/// The folder on an upload bar's "Always allow from" button. Longer than the 32 the caller cuts it
/// to (upload.rs `short_path`), so the bar never cuts it again.
pub const MAX_FOLDER: usize = 40;
/// A script's label (CiC round 4 fix H2): the whole code, exactly as it runs, in a scroll box of
/// its own. agent_tools MAX_JS is the same, so the bar never cuts it.
pub const MAX_SCRIPT_LABEL: usize = 4000;
/// Confirms waiting at once (2 outside connections plus the sidebar, one call each, and room).
const MAX_PENDING: usize = 8;
/// Longest sleep between stop checks while waiting.
const SLICE: Duration = Duration::from_millis(200);
/// The bar's band, pinned by Rust: under the tab strip (38) and the toolbar (44), the first three
/// slim rows (3 x 28). The bar may grow below it when the origin wraps.
pub const BAND_TOP: f64 = 82.0;
pub const BAND_H: f64 = 84.0;
/// The button row inside the band (AgentBar.svelte: 10 px padding, 24 px buttons).
pub const BTN_TOP: f64 = BAND_TOP + 10.0;
pub const BTN_H: f64 = 24.0;
/// How far a reported button may sit from Rust's row (rounding).
const SLACK: f64 = 1.5;
const MIN_BTN_W: f64 = 8.0;
/// Room for "Always allow from <folder of 32> (and folders in it)" on an upload bar.
const MAX_BTN_W: f64 = 600.0;
const MAX_BAR_W: f64 = 20000.0;

// Iron's sentences for the agent (step 3 turns them into MCP results).
pub const DENIED: &str = "The user said no.";
pub const TIMED_OUT: &str = "No answer in 120 s, so Iron said no.";
pub const STOPPED: &str = "Claude was stopped, so Iron said no.";
/// The hidden page the question was about was closed (its store was torn down).
pub const CLOSED: &str = "That hidden page was closed, so Iron said no.";
pub const CHANGED: &str = "The page changed after the question, so Iron did not act.";
pub const BUSY: &str = "Iron is already asking too many questions.";
pub const BAD_REQUEST: &str = "Iron could not ask about that address.";

// Iron's sentences for the chrome.
pub const GONE: &str = "That question is no longer open.";
pub const WINDOW_CLOSED: &str = "The window closed, so Iron said no.";
pub const TAB_MOVED: &str = "The tab moved to another window, so Iron said no.";
pub const NO_CLICK: &str = "Click the button with the mouse or trackpad to allow.";
pub const TOO_SOON: &str = "Wait until the buttons light up, then click again.";
pub const MISSED: &str = "Press and release on the same button.";
pub const HIDDEN: &str = "Make the window taller to see the full address and details.";
const BAD_CHOICE: &str = "That is not an answer to this question.";
const BAD_RECT: &str = "Bad bar size.";

/// Answers refused (chrome calls and native clicks on an allow button). Read by the selftest.
pub static REFUSED: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    Open,
    Click,
    Type,
    Key,
    Choose,
    Drag,
    Hover,
    /// Lend Ali's sign-in for one host to a hidden page (Phase 4 step 3).
    Borrow,
    /// Put a file from the Mac into a page's file field (upload_file).
    Upload,
    /// Run Claude's JavaScript in the page (javascript_tool, CiC round 4).
    Script,
    /// Go on with a long sidebar job (claude.rs asks every 30 minutes). Nothing to spend.
    KeepGoing,
}

impl Action {
    /// Iron's words for the bar: "Claude wants to <words> on this site".
    fn words(self) -> &'static str {
        match self {
            Action::Open => "open a page",
            Action::Click => "click",
            Action::Type => "type",
            Action::Key => "press a key",
            Action::Choose => "choose an option",
            Action::Drag => "drag",
            Action::Hover => "point at something",
            Action::Borrow => "use your sign-in",
            Action::Upload => "upload a file",
            Action::Script => "run a script",
            Action::KeepGoing => "keep going",
        }
    }
}

/// What an allowed confirm may be used for, exactly.
#[derive(Clone, Debug, PartialEq)]
pub struct Binding {
    pub tab: u32,
    /// grants::origin_key of the page.
    pub origin: String,
    /// The tab's page commit count when Iron asked.
    pub nav: u64,
    /// The element id ("nav.n", step 4), empty for open_url.
    pub element: String,
    pub action: Action,
    /// Tag, type, name, href or form action, box (step 5). Compared exactly.
    pub fingerprint: String,
    /// A hidden page's store number (hidden.rs), 0 for a visible tab. Once the store is torn down
    /// the question says no and the pass cannot be spent.
    pub gen: u64,
}

/// Which bar: `Site` (no grant yet: Allow this session, Always allow, No), `Once` (Allow, Deny),
/// `Stop` (step 5: Iron stopped a page change after Claude's click; Continue and Leave it, which are
/// Allow and Deny underneath), or `Borrow` (Phase 4 step 3: lend Ali's sign-in for the exact host,
/// shown large, for 24 hours; Allow and Deny, single use like every bar), or `Upload` (upload_file on
/// a page where a folder's setting could count: Allow, Always allow from this folder, Deny).
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Site,
    Once,
    Stop,
    Borrow,
    Upload,
}

pub struct Request {
    pub bind: Binding,
    pub kind: Kind,
    /// The full address. The bar shows its origin in full and its path, elided.
    pub url: Url,
    /// Why Iron asks, in Iron's own words.
    pub reason: String,
    /// The page's words for the target (untrusted). Cleaned and capped here.
    pub label: String,
    /// A risk rule fired (step 5). A site grant alone never allows a risky action: Iron asks again.
    pub risky: bool,
    /// An upload bar's folder (Iron's own text, ~ for home), named on "Always allow from" (empty otherwise).
    pub folder: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Choice {
    Allow,
    Session,
    Always,
    /// Always allow from this folder (an upload bar).
    Folder,
    Deny,
}

impl Choice {
    fn parse(s: &str) -> Option<Choice> {
        Some(match s {
            "allow" => Choice::Allow,
            "session" => Choice::Session,
            "always" => Choice::Always,
            "folder" => Choice::Folder,
            "deny" => Choice::Deny,
            _ => return None,
        })
    }

    /// The buttons each bar has.
    fn set(kind: Kind) -> &'static [Choice] {
        match kind {
            Kind::Once | Kind::Stop | Kind::Borrow => &[Choice::Allow, Choice::Deny],
            Kind::Site => &[Choice::Session, Choice::Always, Choice::Deny],
            Kind::Upload => &[Choice::Allow, Choice::Folder, Choice::Deny],
        }
    }

    fn grant(self) -> Option<Grant> {
        match self {
            Choice::Session => Some(Grant::Session),
            Choice::Always => Some(Grant::Always),
            Choice::Folder => Some(Grant::Folder),
            _ => None,
        }
    }
}

/// A grant Ali chose on a site bar, or the folder setting on an upload bar. A site grant is saved
/// when the pass is spent; the folder setting by the caller, only after `spend` said yes.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Grant {
    Session,
    Always,
    Folder,
}

/// Where one button is, as the chrome reports it (CSS pixels). Rust uses x and w only; y and h
/// must match Rust's own button row, or the report is refused.
#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Button {
    pub choice: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// A button as Rust keeps it: x and width from the chrome, the row from Rust.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Spot {
    choice: Choice,
    x: f64,
    w: f64,
}

impl Spot {
    fn contains(&self, (x, y): (f64, f64)) -> bool {
        x >= self.x && x <= self.x + self.w && y >= BTN_TOP && y <= BTN_TOP + BTN_H
    }
}

/// Check a report: exactly the bar's buttons, sane, on Rust's row, not overlapping.
fn spots(kind: Kind, buttons: &[Button]) -> Result<Vec<Spot>, &'static str> {
    let want = Choice::set(kind);
    if buttons.len() != want.len() {
        return Err(BAD_RECT);
    }
    let mut out: Vec<Spot> = vec![];
    for b in buttons {
        let choice = Choice::parse(&b.choice).filter(|c| want.contains(c)).ok_or(BAD_RECT)?;
        let finite = [b.x, b.y, b.w, b.h].iter().all(|v| v.is_finite());
        let sane = finite && b.x >= 0.0 && (MIN_BTN_W..=MAX_BTN_W).contains(&b.w) && b.x + b.w <= MAX_BAR_W;
        let on_row = finite && (b.y - BTN_TOP).abs() <= SLACK && (b.h - BTN_H).abs() <= SLACK;
        let s = Spot { choice, x: b.x, w: b.w };
        let clash = out.iter().any(|o| o.choice == choice || (s.x < o.x + o.w && o.x < s.x + s.w));
        if !sane || !on_row || clash {
            return Err(BAD_RECT);
        }
        out.push(s);
    }
    Ok(out)
}

/// A real left click on the chrome, from mac.rs's event monitor: where it was pressed and released.
#[derive(Clone, Copy, Debug)]
pub struct Click {
    pub down_at: Instant,
    pub down: (f64, f64),
    pub up_at: Instant,
    pub up: (f64, f64),
}

/// What the chrome shows. Every string is plain text, cleaned; only the path and page words are cut.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct View {
    pub id: u64,
    pub kind: Kind,
    /// The whole canonical origin, never cut. A borrow bar shows the exact host instead (the unit Ali
    /// lends), from the address Iron will load, never from page text.
    pub origin: String,
    /// The path, no query or fragment, elided in the middle.
    pub path: String,
    pub action: &'static str,
    pub reason: String,
    pub label: String,
    /// The folder an `upload` bar's "Always allow from" button turns on (empty on other bars).
    pub folder: String,
    /// No sidebar task asked (an outside client or a share): the "this time" grant lasts until Stop,
    /// and the button says so.
    pub until_stop: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Outcome {
    Allowed(Option<Grant>),
    Denied(&'static str),
}

/// The bar as the chrome last reported it.
#[derive(Clone, Debug, PartialEq)]
struct Shown {
    spots: Vec<Spot>,
    /// Bottom of the origin row (CSS pixels). It must be inside the window.
    origin_bottom: f64,
    /// When this report came. A press before `at + ARM` does not count.
    at: Instant,
    /// The `agent-confirm` emit the chrome was showing. Only the latest one's buttons count.
    seq: u64,
    /// The chrome's own report number: reports can arrive out of order (a resize), so only a newer
    /// (seq, n) replaces this one.
    n: u64,
}

struct Entry {
    #[allow(dead_code)] // kept with the question; step 5's tools compare against it
    bind: Binding,
    view: View,
    /// The tool call's stop mark (`agent::mark`). An answer after a Stop is refused.
    seen: u64,
    /// No answer is taken at or after this.
    deadline: Instant,
    shown: Option<Shown>,
    outcome: Option<Outcome>,
    /// The window (slot) whose chrome shows this question: the bound tab's window when it was asked.
    /// Only that chrome may report its buttons or say no, and only a click on that chrome's view counts.
    slot: u8,
}

/// An Always grant `spend` is writing, and whether a Stop came.
#[derive(Clone, Debug, PartialEq)]
struct Write {
    token: u64,
    stopped: bool,
}

/// What every `agent-confirm` emit carries: its number (the chrome drops an older one that arrives
/// late) and the confirm to show, or none.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Head {
    pub seq: u64,
    pub confirm: Option<View>,
}

/// The pending confirms, the Always grants being written, and the latest emit. Pure:
/// time, clicks, the Stop count and the layout come in as arguments.
pub struct Book {
    next: u64,
    list: Vec<Entry>,
    next_write: u64,
    /// Always grants being written by `spend`. Stop marks them stopped, which revokes them.
    writes: Vec<Write>,
    /// The latest emit's number and the confirm id it carried to each window (by slot; index 0 unused).
    seq: u64,
    seq_id: [Option<u64>; SLOTS],
}

/// Window slots 1..=8 plus the unused index 0.
const SLOTS: usize = crate::ipc_guard::MAX_WINDOWS as usize + 1;

impl Book {
    const fn new() -> Book {
        Book { next: 0, list: Vec::new(), next_write: 0, writes: Vec::new(), seq: 0, seq_id: [None; SLOTS] }
    }

    fn open(&self, id: u64) -> Option<&Entry> {
        self.list.iter().find(|e| e.view.id == id && e.outcome.is_none())
    }

    fn open_mut(&mut self, id: u64) -> Option<&mut Entry> {
        self.list.iter_mut().find(|e| e.view.id == id && e.outcome.is_none())
    }

    #[cfg(test)]
    fn raise(&mut self, req: &Request, kind: Kind, seen: u64, deadline: Instant) -> Result<u64, &'static str> {
        self.raise_in(req, kind, seen, deadline, 1)
    }

    /// A new question, shown in window `slot` (0: no window, so no click can ever answer it).
    fn raise_in(&mut self, req: &Request, kind: Kind, seen: u64, deadline: Instant, slot: u8) -> Result<u64, &'static str> {
        if self.list.len() >= MAX_PENDING {
            return Err(BUSY);
        }
        // The binding's origin must be the address's own.
        if grants::origin_key(&req.url).as_deref() != Some(req.bind.origin.as_str()) {
            return Err(BAD_REQUEST);
        }
        // A script is shown exactly as it runs or not at all (fix H2).
        if req.bind.action == Action::Script && code_text(&req.label, MAX_SCRIPT_LABEL).is_none() {
            return Err(BAD_REQUEST);
        }
        // Only https can be granted, so http never gets the grant buttons.
        let kind = if kind == Kind::Site && req.url.scheme() != "https" { Kind::Once } else { kind };
        // The folder button always names its folder: without one there is no button.
        let folder = if kind == Kind::Upload { clean(&req.folder, MAX_FOLDER) } else { String::new() };
        let kind = if kind == Kind::Upload && folder.is_empty() { Kind::Once } else { kind };
        self.next += 1;
        let id = self.next;
        let view = View {
            id,
            kind,
            origin: match kind {
                Kind::Borrow => req.url.host_str().unwrap_or_default().to_string(),
                // The new-site bar names what the grant covers: the whole site when it is keyed by one.
                Kind::Site => grants::granted_shown(&req.url),
                _ => grants::display_origin(&req.url).unwrap_or_default(),
            },
            path: short_path(&req.url),
            action: req.bind.action.words(),
            reason: clean(&req.reason, MAX_TEXT),
            // An upload's label (file, size, field) and a script's (the code) are their own line in
            // the bar, so they may be longer.
            label: match req.bind.action {
                Action::Script => req.label.clone(),
                Action::Upload => clean(&req.label, MAX_UPLOAD_LABEL),
                _ => clean(&req.label, MAX_TEXT),
            },
            folder,
            // An outside client or a share (no sidebar task): "Allow this time" lasts until Stop.
            until_stop: crate::agent::job_of(seen) == 0,
        };
        self.list.push(Entry { bind: req.bind.clone(), view, seen, deadline, shown: None, outcome: None, slot });
        Ok(id)
    }

    /// The chrome shows confirm `id` from emit `seq`, with its buttons here, in its report `n`.
    /// `detail`: where an upload's details line (file, size, field) ends; it must be on screen too.
    #[cfg(test)]
    fn set_shown(&mut self, id: u64, seq: u64, n: u64, buttons: &[Button], origin_bottom: f64, detail: Option<f64>, now: Instant) -> Result<(), &'static str> {
        self.set_shown_in(id, seq, n, buttons, origin_bottom, detail, now, 1)
    }

    /// The same, from the chrome of window `slot`: only the chrome of the question's own window may report it.
    #[allow(clippy::too_many_arguments)]
    fn set_shown_in(&mut self, id: u64, seq: u64, n: u64, buttons: &[Button], origin_bottom: f64, detail: Option<f64>, now: Instant, slot: u8) -> Result<(), &'static str> {
        let e = self.open_mut(id).filter(|e| e.slot == slot).ok_or(GONE)?;
        let spots = spots(e.view.kind, buttons)?;
        if !origin_bottom.is_finite() || origin_bottom < BAND_TOP {
            return Err(BAD_RECT);
        }
        // The lowest line Ali must see before Allow counts (`click` checks it against the window). A
        // script's box reports it only once Ali has scrolled to the end of the code (AgentBar.svelte;
        // selftest control `noscroll` lets a script's bar count without it).
        let noscroll = e.bind.action == Action::Script && crate::agent_tools::dev_control("noscroll");
        let needs_detail = matches!(e.bind.action, Action::Upload | Action::Script) && !e.view.label.is_empty() && !noscroll;
        let origin_bottom = match detail {
            Some(d) if d.is_finite() && d >= origin_bottom => d,
            None if !needs_detail => origin_bottom,
            _ => return Err(BAD_RECT),
        };
        match &mut e.shown {
            // Calls can arrive out of order: a report no newer than the one kept changes nothing.
            Some(s) if (seq, n) <= (s.seq, s.n) => {}
            // The same bar again (a newer emit or report of the same confirm) keeps its time.
            Some(s) if s.spots == spots && s.origin_bottom == origin_bottom => (s.seq, s.n) = (seq, n),
            // Anything that moved starts the arm delay over.
            _ => e.shown = Some(Shown { spots, origin_bottom, at: now, seq, n }),
        }
        Ok(())
    }

    /// The chrome's Deny (a click or a key: saying no is always safe).
    #[cfg(test)]
    fn deny(&mut self, id: u64, now: Instant) -> Result<(), &'static str> {
        self.deny_in(id, now, 1)
    }

    /// Deny from the chrome of window `slot` (only the question's own window).
    fn deny_in(&mut self, id: u64, now: Instant, slot: u8) -> Result<(), &'static str> {
        let e = self.open_mut(id).filter(|e| e.slot == slot).ok_or(GONE)?;
        if now >= e.deadline {
            return Err(GONE);
        }
        e.outcome = Some(Outcome::Denied(DENIED));
        Ok(())
    }

    /// A real click on the chrome. None: it was not on an allow button of the bar on screen (the
    /// oldest open one), so it means nothing here. Some((id, result)): it was, and this is the answer.
    /// The buttons count only if the chrome reported them for the latest emit, and that emit carried
    /// this confirm: else the chrome may be showing another question there.
    /// `top`: where the tabs start; `win_h`: the window's content height (both Rust's own).
    /// `now_mark`: what an entry's `seen` must still equal (agent::now_mark; a Stop or the end of its sidebar job changes it).
    #[cfg(test)]
    fn click(&mut self, c: Click, top: f64, win_h: f64, now_mark: impl Fn(u64) -> u64, now: Instant) -> Option<(u64, Result<(), &'static str>)> {
        self.click_in(c, 1, top, win_h, now_mark, now)
    }

    /// A real click on the chrome of window `slot` (press and release both on it): only the bar that
    /// window shows (its oldest open question) can take it. `top` and `win_h` are that window's.
    fn click_in(&mut self, c: Click, slot: u8, top: f64, win_h: f64, now_mark: impl Fn(u64) -> u64, now: Instant) -> Option<(u64, Result<(), &'static str>)> {
        let seq = self.seq;
        let seq_id = self.seq_id.get(slot as usize).copied().flatten();
        let e = self.list.iter_mut().find(|e| e.outcome.is_none() && e.slot == slot && slot != 0)?;
        let shown = e.shown.as_ref()?;
        let spot = *shown.spots.iter().find(|s| s.choice != Choice::Deny && s.contains(c.up))?;
        let r = if now >= e.deadline || now_mark(e.seen) != e.seen {
            Err(GONE)
        } else if shown.seq != seq || seq_id != Some(e.view.id) {
            Err(TOO_SOON) // the chrome has not shown the latest bar yet
        } else if !spot.contains(c.down) || c.down_at > c.up_at {
            Err(MISSED)
        } else if c.down_at < shown.at + ARM {
            Err(TOO_SOON)
        } else if BAND_TOP + BAND_H > top + 0.5 {
            Err(NO_CLICK) // the band reaches into the page (or the layout is unknown)
        } else if !(shown.origin_bottom <= win_h && shown.origin_bottom <= top + 0.5) {
            Err(HIDDEN) // below the window, or under the page while its inset catches up
        } else {
            Ok(())
        };
        if r.is_ok() {
            e.outcome = Some(Outcome::Allowed(spot.choice.grant()));
        }
        Some((e.view.id, r))
    }

    /// Stop: every open confirm is a no, and every Always grant being written is revoked.
    fn deny_all(&mut self, why: &'static str) {
        for e in self.list.iter_mut().filter(|e| e.outcome.is_none()) {
            e.outcome = Some(Outcome::Denied(why));
        }
        for w in &mut self.writes {
            w.stopped = true;
        }
    }

    /// The outcome once there is one, and the entry goes. A missing entry is a no.
    fn take_done(&mut self, id: u64) -> Option<Outcome> {
        let Some(i) = self.list.iter().position(|e| e.view.id == id) else { return Some(Outcome::Denied(DENIED)) };
        let o = self.list[i].outcome?;
        self.list.remove(i);
        Some(o)
    }

    fn remove(&mut self, id: u64) {
        self.list.retain(|e| e.view.id != id);
    }

    /// The oldest open confirm in any window (the selftest and `asking`).
    fn head(&self) -> Option<View> {
        self.list.iter().find(|e| e.outcome.is_none()).map(|e| e.view.clone())
    }

    /// The bar window `slot` shows: its oldest open confirm.
    fn head_in(&self, slot: u8) -> Option<View> {
        self.list.iter().find(|e| e.outcome.is_none() && e.slot == slot).map(|e| e.view.clone())
    }

    /// The next emit: a new number, and each window's head, recorded as the latest. Returns slot 1's.
    fn emit(&mut self) -> Head {
        self.seq += 1;
        for s in 1..SLOTS {
            self.seq_id[s] = self.head_in(s as u8).map(|v| v.id);
        }
        Head { seq: self.seq, confirm: self.head_in(1) }
    }

    /// A window closed: its open questions are a no (nothing can answer them now).
    /// Tab `tab` moved to another window: its open questions are answered no (their bar is in the old one).
    fn close_tab(&mut self, tab: u32) {
        for e in self.list.iter_mut().filter(|e| e.outcome.is_none() && e.bind.tab == tab) {
            e.outcome = Some(Outcome::Denied(TAB_MOVED));
        }
    }

    fn close_slot(&mut self, slot: u8) {
        for e in self.list.iter_mut().filter(|e| e.outcome.is_none() && e.slot == slot) {
            e.outcome = Some(Outcome::Denied(WINDOW_CLOSED));
        }
    }

    fn begin_write(&mut self) -> u64 {
        self.next_write += 1;
        self.writes.push(Write { token: self.next_write, stopped: false });
        self.next_write
    }

    /// True if the write stands: Stop did not mark it, and the Stop count is still `seen`. The count
    /// catches a Stop that bumped it but has not reached BOOK yet.
    fn end_write(&mut self, token: u64, seen: u64, stops: u64) -> bool {
        let Some(i) = self.writes.iter().position(|w| w.token == token) else { return false };
        let w = self.writes.remove(i);
        !w.stopped && stops == seen
    }
}

/// An allowed confirm. Not Clone: it is spent once, only on the target it was asked for, and only
/// if no Stop came since the tool call began.
#[derive(Debug)]
pub struct Pass {
    bind: Binding,
    seen: u64,
    /// The site grant Ali chose, saved by `spend`.
    grant: Option<Grant>,
}

impl Pass {
    /// Ali pressed "Always allow from this folder" (an upload bar). Read it before `spend`.
    pub fn folder(&self) -> bool {
        self.grant == Some(Grant::Folder)
    }

    /// The pure check: same target, no Stop since.
    fn check(&self, now: &Binding, stops: u64) -> Result<(), &'static str> {
        if stops != self.seen {
            Err(STOPPED)
        } else if !crate::hidden::is_live(self.bind.gen) {
            Err(CLOSED)
        } else if self.bind != *now {
            Err(CHANGED)
        } else {
            Ok(())
        }
    }

    /// Right before Iron acts. Ok is the go-ahead to act at once.
    /// One section under BOOK (the lock Stop takes to deny waits and clear grants): the Stop check,
    /// and the session grant. Stop bumps its count before it takes BOOK, so it either refuses this
    /// pass here or clears the grant just after. The database can block, so an Always grant is
    /// written outside the lock, in two halves. First a `pending` row, which grants nothing. Then a
    /// second Stop check under BOOK (Stop's mark on the write and the Stop count). Only if no Stop
    /// came does the row with this pass's own time become `act`. So a Stop, a failed write or a crash
    /// in between leaves at most a pending row, and the site reads as new. A Stop after that check
    /// meets an action (and its grant) already on its way (step 3 dispatches right after).
    pub fn spend(self, app: &AppHandle, now: &Binding) -> Result<(), &'static str> {
        self.spend_lasting(app, now).map(|_| ())
    }

    /// `spend`, and whether the site is now really granted: true for "Allow this session" that landed
    /// and for an Always write that reached `act`. False for a single-use Allow, a failed write or a
    /// row left pending. A caller that remembers the origin for a tab uses this, so a grant that did
    /// not land never leaves a lasting approval behind.
    pub fn spend_lasting(self, app: &AppHandle, now: &Binding) -> Result<bool, &'static str> {
        let write = {
            let mut g = book();
            self.check(now, crate::agent::now_mark(self.seen))?;
            match self.grant {
                Some(Grant::Session) => return Ok(grants::grant_session(&self.bind.origin, self.seen, self.bind.gen)),
                Some(Grant::Always) => Some(g.begin_write()),
                // The folder setting is no site grant: the upload caller saves it after this said yes.
                Some(Grant::Folder) | None => None,
            }
        };
        let Some(token) = write else { return Ok(false) };
        #[cfg(feature = "selftest")]
        hold(&PAUSE_SPEND);
        let db = app.state::<crate::db::Db>();
        let stamp = crate::db::now_ms();
        let pending = db.run(|c| grants::save_pending(c, &self.bind.origin, stamp)).is_ok();
        #[cfg(feature = "selftest")]
        hold(&PAUSE_SAVED);
        if !book().end_write(token, self.seen, crate::agent::now_mark(self.seen)) {
            return Err(STOPPED);
        }
        // The hidden page's store and the promote in one step under the retire gate: a retire waits
        // for a promote under way, and none starts after it. Torn down means no promote. A failed
        // save or promote leaves only this one action allowed (db.rs logs why).
        let done = crate::hidden::admit(self.bind.gen, || pending && db.run(|c| grants::promote(c, &self.bind.origin, stamp)).unwrap_or(false)).ok_or(CLOSED);
        // Agent > Always Allowed Sites shows the new site (a thread of its own: menu calls go through the main thread).
        #[cfg(target_os = "macos")]
        if done == Ok(true) {
            let app = app.clone();
            std::thread::spawn(move || crate::menu::sync_always(&app));
        }
        done
    }
}

/// Selftest only: hold `spend` between its section and the database write.
#[cfg(feature = "selftest")]
pub static PAUSE_SPEND: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Selftest only: hold `spend` between the pending row and the check before its promote.
#[cfg(feature = "selftest")]
pub static PAUSE_SAVED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(feature = "selftest")]
fn hold(flag: &std::sync::atomic::AtomicBool) {
    while flag.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(10));
    }
}

// ---- text ----

/// Zero width, bidi, filler and other invisible characters that can hide or reorder text.
pub fn invisible(c: char) -> bool {
    matches!(c,
        '\u{00AD}' | '\u{034F}' | '\u{061C}' | '\u{115F}' | '\u{1160}' | '\u{17B4}' | '\u{17B5}'
        | '\u{180B}'..='\u{180F}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{206F}'
        | '\u{3164}' | '\u{FE00}'..='\u{FE0F}' | '\u{FEFF}' | '\u{FFA0}' | '\u{FFF9}'..='\u{FFFB}'
        | '\u{E0000}'..='\u{E007F}' | '\u{E0100}'..='\u{E01EF}')
}

/// A script as the bar shows it (CiC round 4 fix H2): exactly the code, its line breaks and tabs
/// kept. None if it is longer than `max` characters or holds a character the bar could not show
/// as JavaScript reads it: a control character other than \n and \t (\r and NEL end a line in
/// JavaScript), the line and paragraph separators (they end a `//` comment), or an invisible or
/// bidi character (it hides or reorders code).
pub fn code_text(s: &str, max: usize) -> Option<String> {
    let bad = |c: char| (c.is_control() && c != '\n' && c != '\t') || matches!(c, '\u{2028}' | '\u{2029}') || invisible(c);
    (s.chars().count() <= max && !s.chars().any(bad)).then(|| s.to_string())
}

/// Plain text for the bar: invisible characters dropped, control characters and runs of white
/// space made one space, trimmed, and cut to `max` characters (the last one becomes "…").
pub fn clean(s: &str, max: usize) -> String {
    // Sized up front and cut in place, so text such as a username leaves no grown or cut-off copy.
    let mut out = String::with_capacity(s.len() + '…'.len_utf8());
    let mut gap = false;
    for c in s.chars().filter(|c| !invisible(*c)) {
        if c.is_whitespace() || c.is_control() {
            gap = true;
            continue;
        }
        if gap && !out.is_empty() {
            out.push(' ');
        }
        gap = false;
        out.push(c);
    }
    if out.chars().count() > max {
        let cut = out.char_indices().nth(max.saturating_sub(1)).map_or(out.len(), |(i, _)| i);
        // SAFETY: zero bytes are valid UTF-8, and `cut` is a char boundary.
        crate::passwords::wipe_bytes(unsafe { &mut out.as_mut_vec()[cut..] });
        out.truncate(cut);
        out.push('…');
    }
    out
}

/// Cut out the middle so the start and the end both show.
fn elide(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max || max < 3 {
        return s.chars().take(max).collect();
    }
    let head = (max - 1) / 2;
    let tail = max - 1 - head;
    s.chars().take(head).chain(['…']).chain(s.chars().skip(n - tail)).collect()
}

/// The path only (the origin is shown whole on its own row), cleaned and elided in the middle.
fn short_path(url: &Url) -> String {
    elide(&clean(url.path(), usize::MAX), MAX_TEXT)
}

// ---- the live book ----

static BOOK: Mutex<Book> = Mutex::new(Book::new());
static WAKE: Condvar = Condvar::new();
/// The last press on a chrome: when, which window's chrome, where (None if the last press was elsewhere).
static DOWN: Mutex<Option<(Instant, u8, (f64, f64))>> = Mutex::new(None);
/// Where the tabs start and the window's content height (f64 bits), per window slot, from tabs::layout.
/// 0 until known, which refuses every click.
static TABS_TOP: [AtomicU64; SLOTS] = [const { AtomicU64::new(0) }; SLOTS];
static WIN_H: [AtomicU64; SLOTS] = [const { AtomicU64::new(0) }; SLOTS];
/// For notes to the chrome from the event monitor. Set by the first `show`.
static APP: OnceLock<AppHandle> = OnceLock::new();

fn book() -> MutexGuard<'static, Book> {
    BOOK.lock().unwrap_or_else(|e| e.into_inner())
}

/// tabs::layout tells us where window `slot`'s tabs start and how tall it is (CSS pixels).
pub fn set_layout(slot: u8, top: f64, win_h: f64) {
    if let (Some(t), Some(h)) = (TABS_TOP.get(slot as usize), WIN_H.get(slot as usize)) {
        t.store(top.to_bits(), Ordering::SeqCst);
        h.store(win_h.to_bits(), Ordering::SeqCst);
    }
}

/// Window `slot`'s (where the tabs start, content height); (0, 0) when unknown.
pub fn layout_of(slot: u8) -> (f64, f64) {
    match (TABS_TOP.get(slot as usize), WIN_H.get(slot as usize)) {
        (Some(t), Some(h)) => (f64::from_bits(t.load(Ordering::SeqCst)), f64::from_bits(h.load(Ordering::SeqCst))),
        _ => (0.0, 0.0),
    }
}

/// Window 1's layout (the selftest reads it).
#[cfg(feature = "selftest")]
pub fn layout() -> (f64, f64) {
    layout_of(1)
}

/// A real left button press (`down`) or release on the window, from mac.rs's event monitor on the
/// main thread (and from the selftest, which cannot make a real click). `at` is the point in the
/// chrome's CSS pixels, or None if it was not on the chrome. A release on an allow button of the bar
/// on screen, pressed on the same button, is the answer. Quick: memory only. Window 1 (selftest).
#[cfg(feature = "selftest")]
pub fn chrome_mouse(down: bool, at: Option<(f64, f64)>) {
    mouse(down, at.map(|p| (1, p)));
}

/// The same with the window: `at` is (the slot of the chrome the point is on, the point). A press and a
/// release count together only on the same window's chrome, and only for the bar that window shows.
pub fn mouse(down: bool, at: Option<(u8, (f64, f64))>) {
    let now = Instant::now();
    let at = at.filter(|(_, (x, y))| x.is_finite() && y.is_finite());
    let mut press = DOWN.lock().unwrap_or_else(|e| e.into_inner());
    if down {
        *press = at.map(|(s, p)| (now, s, p));
        return;
    }
    let Some(((down_at, down_slot, down), (slot, up))) = press.take().zip(at) else { return };
    drop(press);
    if down_slot != slot {
        return; // pressed on one window's chrome, released on another's: no click
    }
    let (top, win_h) = layout_of(slot);
    let r = book().click_in(Click { down_at, down, up_at: now, up }, slot, top, win_h, crate::agent::now_mark, now);
    match r {
        Some((_, Ok(()))) => WAKE.notify_all(),
        Some((id, Err(why))) => {
            REFUSED.fetch_add(1, Ordering::SeqCst);
            if let Some(app) = APP.get() {
                crate::ipc_guard::emit_win(app, slot, "agent-confirm-note", serde_json::json!({ "id": id, "text": why }));
            }
        }
        None => {}
    }
}

/// Tell the chrome which confirm to show (or none). Never called with BOOK held. Two threads can
/// emit out of order, so each emit is numbered under BOOK and the chrome drops an older one.
fn show(app: &AppHandle) {
    let _ = APP.set(app.clone());
    // Every window gets its own head with the same number, taken under one lock (so `seq_id` matches).
    let slots = crate::ipc_guard::slots();
    let heads: Vec<(u8, Head)> = {
        let mut g = book();
        let seq = g.emit().seq;
        slots.iter().map(|&s| (s, Head { seq, confirm: g.head_in(s) })).collect()
    };
    for (s, head) in heads {
        crate::ipc_guard::emit_win(app, s, "agent-confirm", head);
    }
}

/// Window `slot` closed (wins.rs): its open questions are a no, and the other windows are told.
/// Tab `tab` moved to another window (tabs.rs, after the move's commit): its open questions are a no.
pub fn tab_moved(app: &AppHandle, tab: u32) {
    book().close_tab(tab);
    WAKE.notify_all();
    show(app);
}

pub fn slot_closed(app: &AppHandle, slot: u8) {
    book().close_slot(slot);
    WAKE.notify_all();
    show(app);
}

/// Ask Ali and wait. `seen` is the tool call's stop mark (`agent::mark`): a Stop since then, or the end of its sidebar job, is a no.
pub fn ask(app: &AppHandle, req: Request, seen: u64) -> Result<Pass, &'static str> {
    #[cfg(feature = "selftest")]
    {
        let ms = ASK_MS.load(Ordering::SeqCst);
        if ms > 0 {
            return ask_within(app, req, seen, Duration::from_millis(ms));
        }
    }
    ask_within(app, req, seen, TIMEOUT)
}

/// Selftest only: a shorter limit for `ask` (0: the real 120 s).
#[cfg(feature = "selftest")]
pub static ASK_MS: AtomicU64 = AtomicU64::new(0);

/// `ask` with its own time limit (the selftest uses a short one). A site grant for a risky action
/// asks a second time with Allow and Deny; the grant is kept only if both say yes. The folder answer
/// on an upload bar is no site grant, so it never asks twice.
pub fn ask_within(app: &AppHandle, req: Request, seen: u64, timeout: Duration) -> Result<Pass, &'static str> {
    let grant = match wait_one(app, &req, req.kind, seen, timeout)? {
        Some(g) if req.risky && g != Grant::Folder => {
            wait_one(app, &req, Kind::Once, seen, timeout)?;
            Some(g)
        }
        g => g,
    };
    Ok(Pass { bind: req.bind, seen, grant })
}

/// Show one bar and wait for it. Ok carries the grant chosen, if any.
fn wait_one(app: &AppHandle, req: &Request, kind: Kind, seen: u64, timeout: Duration) -> Result<Option<Grant>, &'static str> {
    if crate::agent::stopped(seen) {
        return Err(STOPPED);
    }
    let deadline = Instant::now() + timeout;
    // The bar shows in the window of the tab it is about. A tab in no window (gone, or not made yet)
    // asks in the front window, as the one-window Iron did; spend still checks the binding.
    let slot = crate::tabs::win_of(app, req.bind.tab).unwrap_or_else(crate::wins::key);
    let id = book().raise_in(req, kind, seen, deadline, slot)?;
    // Read again now the question is in the book: a move committed after `slot` was read is seen here,
    // and one committed after this read finds the question in the book (tab_moved).
    if crate::tabs::win_of(app, req.bind.tab).is_some_and(|s| s != slot) {
        book().close_tab(req.bind.tab);
    }
    show(app);
    let mut g = book();
    // Every wake checks Stop first, then the answer, then the clock. Stop also wakes us (deny_all).
    // An answer is taken only before the deadline, under this same lock.
    let outcome = loop {
        if crate::agent::stopped(seen) {
            g.remove(id);
            break Outcome::Denied(STOPPED);
        }
        if !crate::hidden::is_live(req.bind.gen) {
            g.remove(id);
            break Outcome::Denied(CLOSED);
        }
        if let Some(o) = g.take_done(id) {
            break o;
        }
        let now = Instant::now();
        if now >= deadline {
            g.remove(id);
            break Outcome::Denied(TIMED_OUT);
        }
        g = WAKE.wait_timeout(g, SLICE.min(deadline - now)).unwrap_or_else(|e| e.into_inner()).0;
    };
    drop(g);
    show(app);
    match outcome {
        // A Stop that came just after the answer still wins.
        Outcome::Allowed(_) if crate::agent::stopped(seen) => Err(STOPPED),
        Outcome::Allowed(_) if !crate::hidden::is_live(req.bind.gen) => Err(CLOSED),
        Outcome::Allowed(grant) => Ok(grant),
        Outcome::Denied(why) => Err(why),
    }
}

/// Grant `origin` for this session, in the same section Stop takes (so a Stop since `seen` either
/// refuses this or clears it just after). Used when Ali shares a tab: sharing is his own act.
pub fn session_grant(origin: &str, seen: u64) -> bool {
    let _g = book();
    grants::grant_session(origin, seen, 0)
}

/// The same for a grant made by Let Claude Visit Any Site (no question asked).
pub fn switch_grant(origin: &str, seen: u64, gen: u64) -> bool {
    let _g = book();
    grants::grant_by_switch(origin, seen, gen)
}

/// The switch's grant for a page change, made only if `unfreeze` lifts that very freeze (see
/// `grants::grant_unfreeze`). Memory only, so it is safe on the main thread.
pub fn switch_unfreeze(origin: &str, seen: u64, unfreeze: impl FnOnce() -> bool) -> bool {
    let _g = book();
    grants::grant_unfreeze(origin, seen, unfreeze)
}

/// Wake every waiting confirm so it looks at its stop mark again (a sidebar job ended).
pub fn wake() {
    WAKE.notify_all();
}

/// Stop: every waiting confirm is a no, every "this session" grant ends and every Always grant
/// being written is revoked, in one section. Never blocks (memory only).
pub fn deny_all() {
    {
        let mut g = book();
        g.deny_all(STOPPED);
        grants::clear_session();
    }
    WAKE.notify_all();
}

/// The chrome reports which confirm it shows (id and emit number), its own report number, where the
/// bar's buttons are and where its origin row ends.
/// `slot` is the caller chrome's window (ipc_guard::caller_slot), never an argument from the page.
/// A window closed and rebuilt in the slot since the caller was read gets "no longer open".
pub fn set_buttons(c: impl Into<crate::ipc_guard::Caller>, id: u64, seq: u64, n: u64, buttons: &[Button], origin_bottom: f64, detail: Option<f64>) -> Result<(), String> {
    let c = c.into();
    let mut b = book();
    if !crate::ipc_guard::current(c) {
        return Err(GONE.into());
    }
    b.set_shown_in(id, seq, n, buttons, origin_bottom, detail, Instant::now(), c.slot).map_err(String::from)
}

/// The chrome's answer. Only Deny: an allow is a real mouse click, never a call.
pub fn answer(c: impl Into<crate::ipc_guard::Caller>, id: u64, choice: &str) -> Result<(), String> {
    let c = c.into();
    let r = match Choice::parse(choice) {
        // The window is checked to be the build the caller saw while the book is held.
        Some(Choice::Deny) => {
            let mut b = book();
            if crate::ipc_guard::current(c) {
                b.deny_in(id, Instant::now(), c.slot)
            } else {
                Err(GONE)
            }
        }
        Some(_) => Err(NO_CLICK),
        None => Err(BAD_CHOICE),
    };
    match r {
        Ok(()) => WAKE.notify_all(),
        Err(_) => {
            REFUSED.fetch_add(1, Ordering::SeqCst);
        }
    }
    r.map_err(String::from)
}

/// Is any question up or waiting? (claude.rs asks "Keep going?" only when none is.)
pub fn asking() -> bool {
    book().head().is_some()
}

// ---- selftest views ----

/// How many questions were ever raised (each one has its own id). Emits are not questions: a bar
/// that closes emits too.
#[cfg(feature = "selftest")]
pub fn raised() -> u64 {
    book().next
}

#[cfg(feature = "selftest")]
pub fn head_id() -> Option<u64> {
    book().head().map(|v| v.id)
}

#[cfg(feature = "selftest")]
pub fn head() -> Option<View> {
    book().head()
}

/// What Rust holds for an open confirm: buttons as (choice, x, w), the origin row's bottom, and
/// when they were reported.
#[cfg(feature = "selftest")]
pub fn shown_of(id: u64) -> Option<(Vec<(&'static str, f64, f64)>, f64, Instant)> {
    let name = |c: Choice| match c {
        Choice::Allow => "allow",
        Choice::Session => "session",
        Choice::Always => "always",
        Choice::Folder => "folder",
        Choice::Deny => "deny",
    };
    book().open(id).and_then(|e| e.shown.as_ref().map(|s| (s.spots.iter().map(|s| (name(s.choice), s.x, s.w)).collect(), s.origin_bottom, s.at)))
}

#[cfg(feature = "selftest")]
pub fn is_open(id: u64) -> bool {
    book().open(id).is_some()
}

/// The latest emit: its number and the confirm id it carried.
#[cfg(feature = "selftest")]
pub fn emitted() -> (u64, Option<u64>) {
    let g = book();
    (g.seq, g.seq_id[1])
}

/// The emit number and report number the chrome sent with an open confirm's buttons.
#[cfg(feature = "selftest")]
pub fn shown_report(id: u64) -> Option<(u64, u64)> {
    book().open(id).and_then(|e| e.shown.as_ref().map(|s| (s.seq, s.n)))
}

/// An emit that arrives late: open confirm `id`, numbered `seq` (older than the latest).
#[cfg(feature = "selftest")]
pub fn stale_emit(app: &AppHandle, id: u64, seq: u64) -> bool {
    let Some(confirm) = book().open(id).map(|e| e.view.clone()) else { return false };
    let Some(slot) = book().open(id).map(|e| e.slot) else { return false };
    crate::ipc_guard::emit_win(app, slot, "agent-confirm", Head { seq, confirm: Some(confirm) });
    true
}

// ---- The pairing code bar (Phase 5 step 2) ----
// The password helper pairs with a 6-digit code macOS shows. Ali types it into this bar in the
// chrome, in the confirm bar slot. Chrome only, like every bar: a page cannot draw, read or answer
// it (`pw_pair_code` and `pw_pair_cancel` pass ipc_guard and the capability). Rust checks the code
// is exactly 6 ASCII digits, and takes it only while the helper is waiting for one. Never logged.
// One bar at a time (mac/apw.rs runs one request at a time). Lock order: PAIR is never held while
// mac/apw.rs's LIVE is taken (apw takes PAIR inside LIVE, never the other way). Cancel stays set
// until the bar closes, and it stops the helper itself through the hook apw registers.

pub const PAIR_ASK: &str = "Type the 6-digit code macOS is showing.";
pub const PAIR_WRONG: &str = "That code did not work. macOS will show a new one.";
const PAIR_NOT_YET: &str = "Wait for the new code, then type it.";

/// What the helper thread gets from the bar.
pub enum PairAnswer {
    Code(crate::passwords::Code),
    Cancel,
    Timeout,
    /// The bar went away (another bar, or the helper stopped).
    Closed,
}

#[derive(Clone, Serialize)]
pub struct PairView {
    pub id: u64,
    pub text: &'static str,
}

#[derive(Clone, Serialize)]
struct PairHead {
    seq: u64,
    pair: Option<PairView>,
}

struct PairOpen {
    view: PairView,
    /// The helper is waiting for a code (a challenge is out, so macOS shows one).
    want: bool,
    answer: Option<PairAnswer>,
    /// Cancel was pressed. Never cleared while the bar is open.
    cancelled: bool,
    /// The pairing succeeded (`pair_commit`): from then on Cancel is refused.
    done: bool,
    /// The helper this bar pairs (mac/apw.rs's helper id): Cancel stops exactly that one.
    owner: u64,
}

struct PairBook {
    seq: u64,
    next: u64,
    open: Option<PairOpen>,
}

static PAIR: Mutex<PairBook> = Mutex::new(PairBook { seq: 0, next: 0, open: None });
static PAIR_WAKE: Condvar = Condvar::new();
/// mac/apw.rs's stop for a bar's helper (by helper id), run on its own thread after Cancel.
static PAIR_STOP: std::sync::OnceLock<fn(u64)> = std::sync::OnceLock::new();

pub fn pair_on_cancel(f: fn(u64)) {
    let _ = PAIR_STOP.set(f);
}

fn pair_book() -> MutexGuard<'static, PairBook> {
    PAIR.lock().unwrap_or_else(|e| e.into_inner())
}

/// Tell the chrome what the bar shows (or none). Numbered; the chrome drops an older emit.
fn pair_show(app: &AppHandle) {
    let head = {
        let mut g = pair_book();
        g.seq += 1;
        PairHead { seq: g.seq, pair: g.open.as_ref().map(|o| o.view.clone()) }
    };
    // The bar shows in the front window only (one popover); the others get "none" with the same number.
    let key = crate::wins::key();
    for s in crate::ipc_guard::slots() {
        let h = if s == key { head.clone() } else { PairHead { seq: head.seq, pair: None } };
        crate::ipc_guard::emit_win(app, s, "pw-pair", h);
    }
}

/// Show a new bar for helper `owner` (any older one closes). Returns its id.
pub fn pair_open(app: &AppHandle, owner: u64) -> u64 {
    let id = {
        let mut g = pair_book();
        g.next += 1;
        let id = g.next;
        g.open = Some(PairOpen { view: PairView { id, text: PAIR_ASK }, want: false, answer: None, cancelled: false, done: false, owner });
        id
    };
    PAIR_WAKE.notify_all();
    pair_show(app);
    id
}

/// A wrong code: the bar says so and clears; macOS shows a new code after the next challenge. A
/// Cancel stays.
pub fn pair_wrong(app: &AppHandle, id: u64) {
    if let Some(o) = pair_book().open.as_mut().filter(|o| o.view.id == id && !o.cancelled) {
        o.view.text = PAIR_WRONG;
        o.answer = None;
    }
    pair_show(app);
}

pub fn pair_close(app: &AppHandle, id: u64) {
    {
        let mut g = pair_book();
        if g.open.as_ref().is_some_and(|o| o.view.id == id) {
            g.open = None;
        }
    }
    PAIR_WAKE.notify_all();
    pair_show(app);
}

/// Wake a waiting helper thread so it looks at `stop` again.
pub fn pair_wake() {
    PAIR_WAKE.notify_all();
}

/// Wait for Ali's code or Cancel on bar `id`, until `deadline` or `stop()` says the helper is gone.
pub fn pair_wait(id: u64, deadline: Instant, stop: impl Fn() -> bool) -> PairAnswer {
    loop {
        {
            let mut g = pair_book();
            match g.open.as_mut().filter(|o| o.view.id == id) {
                None => return PairAnswer::Closed,
                Some(o) if o.cancelled => return PairAnswer::Cancel,
                Some(o) => match o.answer.take() {
                    Some(a) => {
                        o.want = false;
                        return a;
                    }
                    None => o.want = true,
                },
            }
        }
        // Outside PAIR: `stop` takes the helper's own lock.
        if stop() {
            return PairAnswer::Closed;
        }
        let now = Instant::now();
        if now >= deadline {
            return PairAnswer::Timeout;
        }
        let g = pair_book();
        if g.open.as_ref().is_some_and(|o| o.view.id == id && o.answer.is_none()) {
            let _ = PAIR_WAKE.wait_timeout(g, SLICE.min(deadline - now));
        }
    }
}

/// The bar's Connect: exactly 6 ASCII digits, for the bar that is open and waiting.
pub fn pair_code(id: u64, code: &str) -> Result<(), String> {
    if code.len() > 64 {
        return Err("Type the 6 digits.".into());
    }
    let c = crate::passwords::code(code)?;
    {
        let mut g = pair_book();
        let o = g.open.as_mut().filter(|o| o.view.id == id).ok_or(GONE)?;
        if !o.want || o.answer.is_some() || o.cancelled || o.done {
            return Err(PAIR_NOT_YET.into());
        }
        o.answer = Some(PairAnswer::Code(c));
    }
    PAIR_WAKE.notify_all();
    Ok(())
}

/// The bar's Cancel: set for good on this bar, and the helper stops (on its own thread: a stop
/// can wait up to 2 s, and this runs on the main thread).
pub fn pair_cancel(id: u64) -> Result<(), String> {
    let owner = {
        let mut g = pair_book();
        // After a successful pairing (done) Cancel is too late: one side wins, under PAIR.
        let o = g.open.as_mut().filter(|o| o.view.id == id && !o.done).ok_or(GONE)?;
        o.cancelled = true;
        o.answer = None;
        o.owner
    };
    PAIR_WAKE.notify_all();
    if let Some(&f) = PAIR_STOP.get() {
        std::thread::spawn(move || f(owner));
    }
    Ok(())
}

/// The front window changed (wins.rs): an open pairing bar is cancelled as its Cancel would (the
/// helper stops; Ali starts again from the new front window).
pub fn pair_cancel_open() {
    let id = pair_book().open.as_ref().filter(|o| !o.done && !o.cancelled).map(|o| o.view.id);
    if let Some(id) = id {
        let _ = pair_cancel(id);
    }
}

/// The pairing succeeded: under PAIR, if bar `id` is open and not cancelled, run `paired` (the
/// helper's switch to paired) and mark the bar done, so a later Cancel is refused. False: Cancel
/// won (or the bar is gone), and `paired` never ran. The caller holds LIVE (order LIVE, PAIR).
pub fn pair_commit(id: u64, paired: impl FnOnce()) -> bool {
    let mut g = pair_book();
    match g.open.as_mut().filter(|o| o.view.id == id && !o.cancelled && !o.done) {
        Some(o) => {
            paired();
            o.done = true;
            true
        }
        None => false,
    }
}

/// Was Cancel pressed on bar `id`? A bar that is not open counts as cancelled (fail closed).
pub fn pair_cancelled(id: u64) -> bool {
    !pair_book().open.as_ref().is_some_and(|o| o.view.id == id && !o.cancelled)
}

/// The open bar's id and text, if it waits for a code (selftest).
#[cfg(feature = "selftest")]
pub fn pair_waiting() -> Option<(u64, &'static str)> {
    pair_book().open.as_ref().filter(|o| o.want && o.answer.is_none()).map(|o| (o.view.id, o.view.text))
}

#[cfg(feature = "selftest")]
pub fn pair_open_id() -> Option<u64> {
    pair_book().open.as_ref().map(|o| o.view.id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pair_code_only_while_waiting_and_only_6_digits() {
        let id = {
            let mut g = pair_book();
            g.next += 1;
            let id = g.next;
            g.open = Some(PairOpen { view: PairView { id, text: PAIR_ASK }, want: false, answer: None, cancelled: false, done: false, owner: 7 });
            id
        };
        // Not waiting yet: refused.
        assert!(pair_code(id, "123456").is_err());
        pair_book().open.as_mut().unwrap().want = true;
        for bad in ["12345", "1234567", "12345a", " 123456", "١٢٣٤٥٦", &"1".repeat(100)] {
            assert!(pair_code(id, bad).is_err(), "{bad:?}");
        }
        assert!(pair_code(id + 1, "123456").is_err(), "another bar's id");
        assert!(pair_code(id, "123456").is_ok());
        assert!(pair_code(id, "654321").is_err(), "one code per round");
        match pair_wait(id, Instant::now() + Duration::from_secs(1), || false) {
            PairAnswer::Code(c) => assert_eq!(c.as_str(), "123456"),
            _ => panic!("no code"),
        }
        assert!(matches!(pair_wait(id, Instant::now() + Duration::from_millis(50), || false), PairAnswer::Timeout));
        assert!(matches!(pair_wait(id, Instant::now() + Duration::from_secs(5), || true), PairAnswer::Closed));
        assert!(!pair_cancelled(id));
        assert!(pair_cancel(id).is_ok());
        assert!(matches!(pair_wait(id, Instant::now() + Duration::from_secs(1), || false), PairAnswer::Cancel));
        // Cancel stays: a second wait, a wrong-code reset and a late code do not undo it.
        assert!(matches!(pair_wait(id, Instant::now() + Duration::from_secs(1), || false), PairAnswer::Cancel));
        {
            let mut g = pair_book();
            let o = g.open.as_mut().unwrap();
            (o.cancelled, o.want) = (true, true);
            o.view.text = PAIR_ASK;
        }
        assert!(pair_code(id, "123456").is_err(), "no code after Cancel");
        assert!(pair_cancelled(id));
        assert!(pair_cancelled(id + 1), "a bar that is not open counts as cancelled");
        let mut ran = false;
        assert!(!pair_commit(id, || ran = true) && !ran, "no commit after Cancel");
        // A fresh bar: the commit wins, and a Cancel after it is refused.
        pair_book().open.as_mut().unwrap().cancelled = false;
        assert!(pair_commit(id, || ran = true) && ran);
        assert!(pair_cancel(id).is_err(), "Cancel after a commit is refused");
        assert!(!pair_commit(id, || {}), "one commit per bar");
        pair_book().open = None;
        assert!(matches!(pair_wait(id, Instant::now() + Duration::from_secs(1), || false), PairAnswer::Closed));
        assert!(pair_cancel(id).is_err());
    }

    fn bind() -> Binding {
        Binding { tab: 3, origin: "https://shop.test:443".into(), nav: 7, element: "7.12".into(), action: Action::Click, fingerprint: "button|submit|buy|/checkout|10,20,80,24".into(), gen: 0 }
    }

    fn req(url: &str, kind: Kind) -> Request {
        let url = Url::parse(url).unwrap();
        let mut b = bind();
        b.origin = grants::origin_key(&url).unwrap();
        Request { bind: b, kind, url, reason: "word: Buy".into(), label: "Buy now".into(), risky: false, folder: String::new() }
    }

    fn btn(choice: &str, x: f64) -> Button {
        Button { choice: choice.into(), x, y: BTN_TOP, w: 60.0, h: BTN_H }
    }

    fn once_buttons() -> Vec<Button> {
        vec![btn("allow", 1100.0), btn("deny", 1180.0)]
    }

    const TOP: f64 = 166.0;
    const WIN: f64 = 800.0;
    const S: u64 = 5; // the Stop count
    const Y: f64 = BTN_TOP + 12.0;
    const LONG: Duration = Duration::from_secs(120);

    /// Press and release at the same point.
    fn click(at: Instant, x: f64, y: f64) -> Click {
        Click { down_at: at, down: (x, y), up_at: at, up: (x, y) }
    }

    #[test]
    fn pass_is_exact_single_use_and_stopped() {
        let pass = |grant| Pass { bind: bind(), seen: S, grant };
        assert!(pass(None).check(&bind(), S).is_ok());
        assert_eq!(pass(None).check(&bind(), S + 1), Err(STOPPED), "a Stop since the call began");
        assert_eq!(pass(Some(Grant::Always)).check(&bind(), S + 1), Err(STOPPED));
        // A pass for a hidden page whose store is gone (u64::MAX was never given out).
        let gone = Pass { bind: Binding { gen: u64::MAX, ..bind() }, seen: S, grant: None };
        assert_eq!(gone.check(&Binding { gen: u64::MAX, ..bind() }, S), Err(CLOSED));
        // `spend` takes the pass by value, so a second spend does not compile. Each field alone:
        let changes: [fn(&mut Binding); 6] = [
            |b| b.tab = 4,
            |b| b.origin = "https://shop.test:8443".into(),
            |b| b.nav = 8,
            |b| b.element = "7.13".into(),
            |b| b.action = Action::Type,
            |b| b.fingerprint = "button|submit|buy|/checkout|10,24,80,24".into(),
        ];
        for (i, change) in changes.iter().enumerate() {
            let mut other = bind();
            change(&mut other);
            assert_eq!(pass(None).check(&other, S), Err(CHANGED), "field {i}");
        }
    }

    // CiC round 4: a script's code is its own line, never cut, and must be on screen before Allow.
    #[test]
    fn a_script_shows_its_code_before_allow() {
        let t0 = Instant::now();
        let mut b = Book::new();
        let mut r = req("https://shop.test/", Kind::Once);
        r.bind.action = Action::Script;
        r.label = format!("// line one\n\tfetch('/x');\n{}", "x".repeat(MAX_SCRIPT_LABEL - 30));
        let id = b.raise(&r, Kind::Once, S, t0 + LONG).unwrap();
        let q = b.emit().seq;
        assert_eq!(b.open(id).map(|e| (e.view.action, e.view.label.as_str())), Some(("run a script", r.label.as_str())), "the whole code, line breaks kept");
        // Code the bar cannot show as it runs, or longer than the box, is never asked about.
        for bad in [format!("{}x", "x".repeat(MAX_SCRIPT_LABEL)), "// c\u{2028}fetch(1)".into(), "a\rb".into(), "a\u{202E}b".into()] {
            let mut r2 = req("https://shop.test/", Kind::Once);
            r2.bind.action = Action::Script;
            r2.label = bad.clone();
            assert_eq!(b.raise(&r2, Kind::Once, S, t0 + LONG), Err(BAD_REQUEST), "{bad:?}");
        }
        assert_eq!(b.set_shown(id, q, 1, &once_buttons(), 140.0, None, t0), Err(BAD_RECT), "the code line must be reported");
        assert_eq!(b.set_shown(id, q, 2, &once_buttons(), 140.0, Some(120.0), t0), Err(BAD_RECT), "above the origin");
        assert!(b.set_shown(id, q, 3, &once_buttons(), 140.0, Some(220.0), t0).is_ok());
    }

    #[test]
    fn the_click_on_allow_is_the_answer() {
        let t0 = Instant::now();
        let mut b = Book::new();
        let id = b.raise(&req("https://shop.test/cart?token=secret#x", Kind::Once), Kind::Once, S, t0 + LONG).unwrap();
        let q = b.emit().seq;
        let armed = t0 + ARM;
        let c = |b: &mut Book, c, now| b.click(c, TOP, WIN, |_| S, now);
        // No buttons reported yet: a click means nothing.
        assert_eq!(c(&mut b, click(armed, 1110.0, Y), armed), None);
        b.set_shown(id, q, 1, &once_buttons(), 140.0, None, t0).unwrap();
        // Not on an allow button: nothing happens, the question stays open.
        assert_eq!(c(&mut b, click(armed, 1190.0, Y), armed), None, "a click on Deny");
        assert_eq!(c(&mut b, click(armed, 500.0, Y), armed), None, "blank space in the bar");
        assert_eq!(c(&mut b, click(armed, 1110.0, Y + 20.0), armed), None, "under the button row");
        assert_eq!(c(&mut b, click(armed, 1110.0, BTN_TOP - 1.0), armed), None, "above the button row");
        // On Allow, but refused.
        assert_eq!(c(&mut b, click(t0 + Duration::from_millis(500), 1110.0, Y), armed), Some((id, Err(TOO_SOON))), "pressed before the arm delay");
        let drag = Click { down: (500.0, Y), ..click(armed, 1110.0, Y) };
        assert_eq!(c(&mut b, drag, armed), Some((id, Err(MISSED))), "pressed outside, released on Allow");
        assert_eq!(b.click(click(armed, 1110.0, Y), 150.0, WIN, |_| S, armed), Some((id, Err(NO_CLICK))), "the band reaching into the page");
        assert_eq!(b.click(click(armed, 1110.0, Y), 0.0, 0.0, |_| S, armed), Some((id, Err(NO_CLICK))), "layout unknown");
        assert_eq!(b.click(click(armed, 1110.0, Y), TOP, 130.0, |_| S, armed), Some((id, Err(HIDDEN))), "origin row below the window");
        assert_eq!(b.click(click(armed, 1110.0, Y), TOP, WIN, |_| S + 1, armed), Some((id, Err(GONE))), "a Stop since the call began");
        assert_eq!(c(&mut b, click(t0 + LONG, 1110.0, Y), t0 + LONG), Some((id, Err(GONE))), "at the deadline");
        assert!(b.open(id).is_some());
        // Moved buttons start the arm delay over; the same report keeps it.
        b.set_shown(id, q, 2, &once_buttons(), 140.0, None, armed).unwrap();
        b.set_shown(id, q, 3, &[btn("allow", 1000.0), btn("deny", 1180.0)], 140.0, None, t0 + Duration::from_millis(200)).unwrap();
        assert_eq!(c(&mut b, click(armed, 1010.0, Y), armed), Some((id, Err(TOO_SOON))), "moved: not armed yet");
        let late = t0 + Duration::from_millis(1200);
        assert_eq!(c(&mut b, click(late, 1010.0, Y), late), Some((id, Ok(()))));
        // One answer only.
        assert_eq!(c(&mut b, click(late, 1010.0, Y), late), None, "a second click: no open question");
        assert_eq!(b.deny(id, late), Err(GONE));
        assert_eq!(b.set_shown(id, q, 4, &once_buttons(), 140.0, None, late), Err(GONE));
        assert_eq!(b.take_done(id), Some(Outcome::Allowed(None)));
        assert_eq!(b.take_done(id), Some(Outcome::Denied(DENIED)), "gone means no");
    }

    // Multi-window P4: a question belongs to its tab's window. Another window's chrome cannot report its
    // buttons, say no to it or click it; each window's bar is its own oldest question.
    #[test]
    fn a_bar_answers_only_in_its_own_window() {
        let t0 = Instant::now();
        let armed = t0 + ARM;
        let mut b = Book::new();
        let one = b.raise_in(&req("https://one.test/", Kind::Once), Kind::Once, S, t0 + LONG, 1).unwrap();
        let two = b.raise_in(&req("https://two.test/", Kind::Once), Kind::Once, S, t0 + LONG, 2).unwrap();
        let q = b.emit().seq;
        assert_eq!((b.seq_id[1], b.seq_id[2], b.seq_id[3]), (Some(one), Some(two), None), "each window's head");
        // Window 1's chrome cannot touch window 2's question, and the other way round.
        assert_eq!(b.set_shown_in(two, q, 1, &once_buttons(), 140.0, None, t0, 1), Err(GONE));
        assert_eq!(b.deny_in(two, t0, 1), Err(GONE));
        assert_eq!(b.deny_in(one, t0, 2), Err(GONE));
        b.set_shown_in(two, q, 2, &once_buttons(), 140.0, None, t0, 2).unwrap();
        // An Allow press on window 1's chrome at the same spot as window 2's button: window 1's bar has no
        // buttons reported, so nothing; window 2's question stays open.
        assert_eq!(b.click_in(click(armed, 1110.0, Y), 1, TOP, WIN, |_| S, armed), None);
        assert!(b.open(two).is_some());
        // No window (slot 0) never takes a click.
        let none = b.raise_in(&req("https://none.test/", Kind::Once), Kind::Once, S, t0 + LONG, 0).unwrap();
        assert_eq!(b.click_in(click(armed, 1110.0, Y), 0, TOP, WIN, |_| S, armed), None);
        // Window 2's own click is the answer.
        assert_eq!(b.click_in(click(armed, 1110.0, Y), 2, TOP, WIN, |_| S, armed), Some((two, Ok(()))));
        // Window 1 closes: its question is a no.
        b.close_slot(1);
        assert_eq!(b.take_done(one), Some(Outcome::Denied(WINDOW_CLOSED)));
        assert!(b.open(none).is_some());
    }

    // P2a fix round 1: a tab that moves to another window has its open questions answered no; another
    // tab's question in the same window stays open.
    #[test]
    fn a_moved_tab_loses_its_questions() {
        let t0 = Instant::now();
        let mut b = Book::new();
        let mut moved = req("https://one.test/", Kind::Once);
        moved.bind.tab = 7;
        let mut other = req("https://two.test/", Kind::Once);
        other.bind.tab = 8;
        let a = b.raise_in(&moved, Kind::Once, S, t0 + LONG, 1).unwrap();
        let c = b.raise_in(&other, Kind::Once, S, t0 + LONG, 1).unwrap();
        b.close_tab(7);
        assert_eq!(b.take_done(a), Some(Outcome::Denied(TAB_MOVED)));
        assert!(b.open(c).is_some(), "another tab's question stays");
        assert_eq!(b.take_done(c), None);
    }

    #[test]
    fn deny_and_grants() {
        let t0 = Instant::now();
        let mut b = Book::new();
        let id = b.raise(&req("https://new.test/", Kind::Site), Kind::Site, S, t0 + LONG).unwrap();
        assert_eq!(b.deny(id, t0 + LONG), Err(GONE), "a Deny after the deadline is not taken either");
        assert_eq!(b.deny(id, t0), Ok(()), "no click, no arm delay");
        assert_eq!(b.take_done(id), Some(Outcome::Denied(DENIED)));
        let id = b.raise(&req("https://new.test/", Kind::Site), Kind::Site, S, t0 + LONG).unwrap();
        let q = b.emit().seq;
        b.set_shown(id, q, 5, &[btn("session", 900.0), btn("always", 1000.0), btn("deny", 1100.0)], 140.0, None, t0).unwrap();
        let at = t0 + ARM;
        assert_eq!(b.click(click(at, 1010.0, Y), TOP, WIN, |_| S, at), Some((id, Ok(()))));
        assert_eq!(b.take_done(id), Some(Outcome::Allowed(Some(Grant::Always))));
    }

    #[test]
    fn stop_revokes_always_writes() {
        let mut b = Book::new();
        // No Stop: the write stands.
        let w = b.begin_write();
        assert!(b.end_write(w, S, S));
        // Stop marks the write.
        let w = b.begin_write();
        b.deny_all(STOPPED);
        assert!(!b.end_write(w, S, S + 1), "a Stop during the write revokes it");
        // A Stop that bumped the count after the save but before it took BOOK: Stop has not marked
        // the write yet, so the count must catch it.
        let w = b.begin_write();
        assert!(!b.end_write(w, S, S + 1), "the Stop count alone revokes it");
        assert!(b.writes.is_empty());
        // A token end_write does not know never stands.
        assert!(!b.end_write(99, S, S));
    }

    #[test]
    fn reports_out_of_order() {
        let t0 = Instant::now();
        let mut b = Book::new();
        let id = b.raise(&req("https://a.test/", Kind::Once), Kind::Once, S, t0 + LONG).unwrap();
        let q = b.emit().seq;
        let moved = [btn("allow", 1000.0), btn("deny", 1180.0)];
        let kept = |b: &Book| b.open(id).unwrap().shown.as_ref().map(|s| (s.spots[0].x, s.n, s.at));
        b.set_shown(id, q, 5, &moved, 140.0, None, t0).unwrap();
        // A resize: report 6 (old place) arrives after report 7 (new place). Only 7 counts.
        let t1 = t0 + Duration::from_millis(100);
        b.set_shown(id, q, 7, &once_buttons(), 140.0, None, t1).unwrap();
        b.set_shown(id, q, 6, &moved, 140.0, None, t1).unwrap();
        assert_eq!(kept(&b), Some((1100.0, 7, t1)), "an older report from the same emit is dropped");
        b.set_shown(id, q, 7, &moved, 140.0, None, t1).unwrap();
        assert_eq!(kept(&b), Some((1100.0, 7, t1)), "the same report number again is dropped too");
        // A newer emit wins even if the chrome's counter started over (a reload).
        let q2 = b.emit().seq;
        b.set_shown(id, q2, 1, &once_buttons(), 140.0, None, t1 + Duration::from_millis(50)).unwrap();
        assert_eq!(kept(&b), Some((1100.0, 1, t1)), "same bar, newer emit: kept time");
    }

    #[test]
    fn a_click_needs_the_latest_emit() {
        let t0 = Instant::now();
        let at = t0 + ARM;
        let mut b = Book::new();
        let a = b.raise(&req("https://a.test/", Kind::Once), Kind::Once, S, t0 + LONG).unwrap();
        let h1 = b.emit();
        assert_eq!((h1.seq, h1.confirm.map(|v| v.id)), (1, Some(a)));
        b.set_shown(a, h1.seq, 6, &once_buttons(), 140.0, None, t0).unwrap();
        // A second confirm: the next emit still carries `a` (the oldest open one).
        let c = b.raise(&req("https://c.test/", Kind::Once), Kind::Once, S, t0 + LONG).unwrap();
        let h2 = b.emit();
        assert_eq!((h2.seq, h2.confirm.as_ref().map(|v| v.id)), (2, Some(a)));
        // The chrome has not reported emit 2 yet: refused, and the question stays open.
        assert_eq!(b.click(click(at, 1110.0, Y), TOP, WIN, |_| S, at), Some((a, Err(TOO_SOON))));
        // An older report after it changes nothing; the same bar from emit 2 keeps its time.
        b.set_shown(a, h2.seq, 7, &once_buttons(), 140.0, None, at).unwrap();
        b.set_shown(a, h1.seq, 8, &once_buttons(), 140.0, None, at).unwrap();
        assert_eq!(b.open(a).unwrap().shown.as_ref().map(|s| (s.seq, s.at)), Some((2, t0)));
        // `c` has buttons on record from an emit number that is the latest one.
        b.set_shown(c, h2.seq, 9, &once_buttons(), 140.0, None, t0).unwrap();
        // Rust records an answer for `a` before its emit: the head is now `c`, but the latest emit
        // still carries `a`, so a click on `c`'s old buttons must not answer `c`.
        b.deny(a, at).unwrap();
        assert_eq!(b.click(click(at, 1110.0, Y), TOP, WIN, |_| S, at), Some((c, Err(TOO_SOON))), "the screen may still show a's bar");
        let h3 = b.emit();
        assert_eq!(h3.confirm.as_ref().map(|v| v.id), Some(c));
        assert_eq!(b.click(click(at, 1110.0, Y), TOP, WIN, |_| S, at), Some((c, Err(TOO_SOON))), "c's buttons are from emit 2, not 3");
        b.set_shown(c, h3.seq, 10, &once_buttons(), 140.0, None, t0).unwrap();
        assert_eq!(b.click(click(at, 1110.0, Y), TOP, WIN, |_| S, at), Some((c, Ok(()))), "bound to (c, 3): the answer");
        let h4 = b.emit();
        assert_eq!((h4.seq, h4.confirm), (4, None));
    }

    #[test]
    fn button_reports() {
        let t0 = Instant::now();
        let mut b = Book::new();
        let id = b.raise(&req("https://shop.test/", Kind::Once), Kind::Once, S, t0 + LONG).unwrap();
        for bad in [
            vec![btn("allow", 1100.0)],                                             // one missing
            vec![btn("allow", 1100.0), btn("allow", 1180.0)],                        // twice
            vec![btn("allow", 1100.0), btn("always", 1180.0)],                       // not on this bar
            vec![btn("allow", 1100.0), btn("deny", 1130.0)],                         // overlapping
            vec![Button { y: BTN_TOP + 5.0, ..btn("allow", 1100.0) }, btn("deny", 1180.0)], // off Rust's row
            vec![Button { h: 84.0, ..btn("allow", 1100.0) }, btn("deny", 1180.0)],   // the whole band
            vec![Button { w: 2000.0, ..btn("allow", 0.0) }, btn("deny", 2100.0)],    // too wide
            vec![Button { x: f64::NAN, ..btn("allow", 0.0) }, btn("deny", 1180.0)],
            vec![Button { x: -5.0, ..btn("allow", 0.0) }, btn("deny", 1180.0)],
        ] {
            assert_eq!(b.set_shown(id, 1, 11, &bad, 140.0, None, t0), Err(BAD_RECT), "{bad:?}");
        }
        assert_eq!(b.set_shown(id, 1, 12, &once_buttons(), f64::NAN, None, t0), Err(BAD_RECT));
        assert_eq!(b.set_shown(id, 1, 13, &once_buttons(), 10.0, None, t0), Err(BAD_RECT), "an origin above the bar");
        assert!(b.open(id).unwrap().shown.is_none());
        assert!(b.set_shown(id, 1, 14, &once_buttons(), 140.0, None, t0).is_ok());
    }

    /// An upload's details line must be reported and on screen: Allow is refused while it is below
    /// the window, even with the origin row in view.
    #[test]
    fn an_upload_needs_its_details_on_screen() {
        let t0 = Instant::now();
        let mut b = Book::new();
        let mut r = req("https://shop.test/upload", Kind::Once);
        r.bind.action = Action::Upload;
        r.label = "~/Movies/clip.mp4, 2.5 MB, into File box".into();
        let id = b.raise(&r, Kind::Once, S, t0 + LONG).unwrap();
        let q = b.emit().seq;
        let armed = t0 + ARM;
        assert_eq!(b.set_shown(id, q, 1, &once_buttons(), 140.0, None, t0), Err(BAD_RECT), "no details line reported");
        assert_eq!(b.set_shown(id, q, 2, &once_buttons(), 140.0, Some(f64::NAN), t0), Err(BAD_RECT));
        assert_eq!(b.set_shown(id, q, 3, &once_buttons(), 140.0, Some(120.0), t0), Err(BAD_RECT), "details above the origin");
        b.set_shown(id, q, 4, &once_buttons(), 140.0, Some(200.0), t0).unwrap();
        assert_eq!(b.click(click(armed, 1110.0, Y), 210.0, 180.0, |_| S, armed), Some((id, Err(HIDDEN))), "origin in view, details below the window");
        assert_eq!(b.click(click(armed, 1110.0, Y), 190.0, WIN, |_| S, armed), Some((id, Err(HIDDEN))), "details under the page");
        assert_eq!(b.click(click(armed, 1110.0, Y), 210.0, WIN, |_| S, armed), Some((id, Ok(()))));
    }

    /// The upload bar has Allow, Always allow from this folder and Deny. The folder button is an
    /// allow button (a real click only), its answer is the folder setting, never a site grant, and
    /// the chrome cannot give it.
    #[test]
    fn the_upload_bar_has_the_folder_button() {
        let t0 = Instant::now();
        let mut b = Book::new();
        let mut r = req("https://shop.test/upload", Kind::Upload);
        r.bind.action = Action::Upload;
        r.label = "~/Movies/clip.mp4, 2.5 MB, into File box".into();
        // No folder to name: no button (a plain Allow and Deny bar).
        let id0 = b.raise(&r, Kind::Upload, S, t0 + LONG).unwrap();
        assert_eq!(b.open(id0).map(|e| (e.view.kind, e.view.folder.clone())), Some((Kind::Once, String::new())));
        b.deny(id0, t0).unwrap();
        b.take_done(id0);
        r.folder = "~/Movies/clips\u{202e}\n".into();
        let id = b.raise(&r, Kind::Upload, S, t0 + LONG).unwrap();
        assert_eq!(b.open(id).map(|e| (e.view.kind, e.view.folder.as_str())), Some((Kind::Upload, "~/Movies/clips")), "the folder, cleaned");
        let q = b.emit().seq;
        let three = [btn("allow", 900.0), Button { w: 190.0, ..btn("folder", 970.0) }, btn("deny", 1170.0)];
        assert_eq!(b.set_shown(id, q, 1, &once_buttons(), 140.0, Some(200.0), t0), Err(BAD_RECT), "two buttons on an upload bar");
        b.set_shown(id, q, 2, &three, 140.0, Some(200.0), t0).unwrap();
        let armed = t0 + ARM;
        assert_eq!(b.click(click(armed, 1180.0, Y), 210.0, WIN, |_| S, armed), None, "Deny is no click answer");
        assert_eq!(b.click(click(armed, 1000.0, Y), 210.0, WIN, |_| S, armed), Some((id, Ok(()))));
        assert_eq!(b.take_done(id), Some(Outcome::Allowed(Some(Grant::Folder))));
        // Only Deny comes from the chrome.
        assert_eq!(Choice::parse("folder"), Some(Choice::Folder));
        let id2 = b.raise(&r, Kind::Upload, S, t0 + LONG).unwrap();
        assert!(b.open(id2).is_some());
        assert_eq!(Choice::set(Kind::Once), &[Choice::Allow, Choice::Deny], "a bar that always asks has no folder button");
        // The pass: the folder flag is readable, and its check is the same single-use check.
        let pass = Pass { bind: bind(), seen: S, grant: Some(Grant::Folder) };
        assert!(pass.folder());
        assert_eq!(pass.check(&bind(), S + 1), Err(STOPPED));
        assert!(!Pass { bind: bind(), seen: S, grant: None }.folder());
    }

    #[test]
    fn raise_rules_and_stop() {
        let t0 = Instant::now();
        let mut b = Book::new();
        // http never gets the grant buttons; https keeps the kind it asked for.
        let a = b.raise(&req("http://plain.test/", Kind::Site), Kind::Site, S, t0 + LONG).unwrap();
        let s = b.raise(&req("https://new.test/", Kind::Site), Kind::Site, S, t0 + LONG).unwrap();
        assert_eq!(b.head().unwrap().kind, Kind::Once);
        assert_eq!(b.open(s).unwrap().view.kind, Kind::Site);
        // The binding must name the address's own origin.
        let mut r = req("https://shop.test/", Kind::Once);
        r.bind.origin = "https://evil.test:443".into();
        assert_eq!(b.raise(&r, Kind::Once, S, t0 + LONG).err(), Some(BAD_REQUEST));
        // Not more than MAX_PENDING at once.
        for _ in 2..MAX_PENDING {
            b.raise(&req("https://shop.test/", Kind::Once), Kind::Once, S, t0 + LONG).unwrap();
        }
        assert_eq!(b.raise(&req("https://shop.test/", Kind::Once), Kind::Once, S, t0 + LONG).err(), Some(BUSY));
        // The head is the oldest open one.
        assert_eq!(b.head().unwrap().id, a);
        b.deny(a, t0).unwrap();
        assert_eq!(b.head().unwrap().id, s);
        // Stop: every open one is a no; an answered one keeps its answer.
        b.deny_all(STOPPED);
        assert!(b.head().is_none());
        assert_eq!(b.take_done(a), Some(Outcome::Denied(DENIED)));
        assert_eq!(b.take_done(s), Some(Outcome::Denied(STOPPED)));
    }

    #[test]
    fn bar_text_is_plain_and_the_origin_whole() {
        let mut b = Book::new();
        let host = format!("{}.example.com", "a".repeat(120));
        let mut r = req(&format!("https://user:pw@{host}:8443/a/very/long/path/that/goes/on/and/on/and/on/and/on/and/on/to/the/end.html?q=secret#frag"), Kind::Once);
        r.label = "Pay\u{202E}evil\u{200B}\u{206A}\u{3164}\u{FE0F}\u{115F} \n\t now <b>x</b>\u{0007}".into();
        r.reason = "x".repeat(200);
        let id = b.raise(&r, Kind::Once, S, Instant::now() + LONG).unwrap();
        let v = b.open(id).unwrap().view.clone();
        assert_eq!(v.origin, format!("https://{host}:8443"), "never cut, port shown");
        assert_eq!(v.label, "Payevil now <b>x</b>", "bidi, fillers, selectors, zero width and controls gone; markup stays text");
        assert_eq!(v.reason.chars().count(), MAX_TEXT);
        assert!(v.reason.ends_with('…'));
        assert!(!v.path.contains("secret") && !v.path.contains("frag") && !v.path.contains("pw") && !v.path.contains("example"), "{}", v.path);
        assert_eq!(v.path.chars().count(), MAX_TEXT);
        assert!(v.path.starts_with("/a/very/") && v.path.ends_with("/the/end.html") && v.path.contains('…'), "{}", v.path);
        assert_eq!(v.action, "click");
        assert_eq!(clean("  a  b  ", 60), "a b");
        assert_eq!(clean("\u{2066}\u{2069}\u{FEFF}\u{FFA0}\u{1160}\u{E0101}", 60), "");
        assert_eq!(clean("abcdef", 4), "abc…");
        assert_eq!(clean("ab", 0), "…");
        let c = clean(&"é".repeat(70), 64);
        assert_eq!((c.chars().count(), c.ends_with('…')), (64, true));
        assert!(c.capacity() <= "é".repeat(70).len() + 3, "cut in place, never grown");
        assert_eq!(elide("abcdefghij", 5), "ab…ij");
        assert_eq!(elide("abc", 5), "abc");
    }

    #[test]
    fn chrome_answers_only_deny() {
        assert_eq!(answer(1, 0, "allow"), Err(NO_CLICK.to_string()));
        assert_eq!(answer(1, 0, "always"), Err(NO_CLICK.to_string()));
        assert_eq!(answer(1, 0, "yes"), Err(BAD_CHOICE.to_string()));
        assert_eq!(answer(1, 0, "deny"), Err(GONE.to_string()));
    }
}
