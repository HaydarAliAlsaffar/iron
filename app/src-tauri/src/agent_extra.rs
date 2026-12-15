// CiC round 5 (02/12/26): `resize_window` and `gif_creator`, a child of agent_tools.rs (it uses that
// file's group, pick and log). `browser_batch` lives in agent.rs, next to the per-connection limits.
//
// resize_window: the Iron window that holds a shared tab gets a new inner size. Clamped to the
// window's own minimum (640 x 400) and to the screen it is on (mac/window.rs `fit` with only that
// screen, so it can never move to another one). Never full screen; a full-screen window is refused.
// The change runs on the main thread behind the same Stop gate as Claude's clicks.
//
// gif_creator: start_recording, stop_recording, export, clear. While a tab is recorded, each full
// screenshot Claude takes of it (screenshot, or computer screenshot at scale 1) is kept as a frame:
// the same picture Claude got, secret fields already painted over. Nothing new is captured, so a tab
// that is not recorded costs nothing. At most 50 frames and 30 MB per recording. A recording belongs
// to the caller that started it (an outside client or one sidebar task) and goes at a Stop, the end
// of the task, an unshare and when the tab's view closes (`drop_recordings`). Export makes a GIF with
// macOS's ImageIO (mac/gif.rs) and saves it as a new file in Downloads; Claude's file name is checked
// against a short list of characters, never cleaned into something else.
use super::*;
use std::sync::Arc;

/// The window's own minimum inner size (main.rs `min_inner_size`).
pub const MIN_W: f64 = 640.0;
pub const MIN_H: f64 = 400.0;
/// Frames and bytes kept per recording.
pub const MAX_FRAMES: usize = 50;
pub const MAX_REC_BYTES: usize = 30 << 20;
/// The biggest GIF Iron writes.
pub const MAX_GIF_BYTES: usize = 40 << 20;
/// Frames kept by all recordings together.
pub const MAX_ALL_BYTES: usize = 60 << 20;
/// Exports per owner (an outside connection, or one sidebar task) and their bytes in all.
pub const MAX_EXPORTS: usize = 10;
pub const MAX_EXPORT_BYTES: usize = 200 << 20;
/// Longest file name stem Claude may give (without ".gif").
pub const MAX_STEM: usize = 64;

const FULL_SCREEN: &str = "The Iron window is in full screen, so Iron does not resize it.";
const NO_SCREEN: &str = "Iron could not find the window's screen.";
const HIDDEN_NO_WINDOW: &str = "A hidden page has no window.";
const NO_RECORDING: &str = "No recording for that tab. Start one with action start_recording.";
const NO_FRAMES: &str = "The recording has no frames yet. Take a screenshot of the tab while it records.";
const GIF_FAILED: &str = "Iron could not make the GIF.";
const GIF_TOO_BIG: &str = "The GIF would be over 40 MB. Record fewer frames.";
const SAVE_FAILED: &str = "Iron could not save the GIF in Downloads.";
pub const GIF_BUSY: &str = "Another client is recording that tab.";
pub const EXPORT_LIMIT: &str = "This task or connection has saved its 10 GIFs (or 200 MB). Iron saves no more.";

// ---- resize_window ----

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawResize {
    width: f64,
    height: f64,
    #[serde(rename = "tabId")]
    tab_id: u32,
}

/// A checked `resize_window` call: the inner size wanted, in points.
#[derive(Debug, PartialEq)]
pub struct Resize {
    pub tab: u32,
    pub width: f64,
    pub height: f64,
}

/// `resize_window` takes `{width, height, tabId}`: sizes are numbers from 1 to 100000 (rounded).
pub fn parse_resize(args: &Value) -> Result<Resize, &'static str> {
    strict(args)?;
    let raw = serde_json::from_value::<RawResize>(args.clone()).map_err(|_| BAD_ARGS)?;
    let ok = |v: f64| v.is_finite() && (1.0..=100_000.0).contains(&v);
    if !ok(raw.width) || !ok(raw.height) {
        return Err(BAD_ARGS);
    }
    Ok(Resize { tab: raw.tab_id, width: raw.width.round(), height: raw.height.round() })
}

pub(super) fn resize_window(app: &AppHandle, seen: u64, a: &Resize) -> Result<Reply, &'static str> {
    let t = pick(&group(app, seen), a.tab).map_err(|e| gone_or(app, a.tab, seen, e))?.clone();
    if t.hidden {
        return Err(HIDDEN_NO_WINDOW);
    }
    let (w, h) = set_window_size(app, seen, a.tab, a.width, a.height)?;
    let clamped = (w - a.width).abs() > 1.0 || (h - a.height).abs() > 1.0;
    note("resize_window", &t.url, &format!("{w} x {h}"));
    let mut text = format!("Resized the Iron window to {w} x {h} (inner size, in points).");
    if clamped {
        text.push_str(" That is as close as the screen and the window's 640 x 400 minimum allow.");
    }
    Ok(Reply { text, error: false, image: None, gens: Vec::new() })
}

/// The frame wanted, fitted to the window's own screen: (x, y, outer width, outer height) in pixels.
/// `deco` is the outer size minus the inner size. Pure, for the unit tests.
#[cfg(any(target_os = "macos", windows))]
pub fn fit_frame(pos: (i32, i32), want: (f64, f64), deco: (u32, u32), scale: f64, screen: crate::plat::Frame) -> Option<crate::plat::Frame> {
    use crate::plat::{fit, Frame};
    let px = |v: f64, d: u32| ((v * scale).round().clamp(1.0, f64::from(u32::MAX / 2)) as u32).saturating_add(d);
    let f = Frame { x: pos.0, y: pos.1, w: px(want.0, deco.0), h: px(want.1, deco.1) };
    fit(f, &[screen], (px(MIN_W, deco.0), px(MIN_H, deco.1))).map(|(f, _)| f)
}

/// Resize on the main thread, under the Stop gate (`agent::send_if_live`): the caller's tab check
/// (fix round 2: it may have been unshared or handed to another owner since), the full-screen check,
/// the change and the read-back in one step. The real inner size after, in points.
#[cfg(any(target_os = "macos", windows))]
fn set_window_size(app: &AppHandle, seen: u64, tab: u32, w: f64, h: f64) -> Result<(f64, f64), &'static str> {
    let (tx, rx) = std::sync::mpsc::channel();
    let app2 = app.clone();
    // Taken here: the main thread serves no connection.
    let conn = conn_of(seen);
    app.run_on_main_thread(move || {
        let r = agent::send_if_live(seen, 0, || -> Result<(f64, f64), &'static str> {
            if pick(&group_as(&app2, seen, conn), tab)?.hidden {
                return Err(HIDDEN_NO_WINDOW);
            }
            // The window the tab is in (multi-window), never another one.
            let win = crate::tabs::win_of(&app2, tab).and_then(|s| crate::wins::window(&app2, s)).ok_or(NOT_READY)?;
            if win.is_fullscreen().unwrap_or(true) {
                return Err(FULL_SCREEN);
            }
            let mon = win.current_monitor().ok().flatten().ok_or(NO_SCREEN)?;
            let (pos, outer, inner) = (win.outer_position().map_err(|_| NO_SCREEN)?, win.outer_size().map_err(|_| NO_SCREEN)?, win.inner_size().map_err(|_| NO_SCREEN)?);
            let a = mon.work_area();
            let screen = crate::plat::Frame { x: a.position.x, y: a.position.y, w: a.size.width, h: a.size.height };
            let deco = (outer.width.saturating_sub(inner.width), outer.height.saturating_sub(inner.height));
            let k = mon.scale_factor();
            let f = fit_frame((pos.x, pos.y), (w, h), deco, k, screen).ok_or(NO_SCREEN)?;
            // Fix round 2: every tab's screenshot is old now (even a height-only change moves what a
            // pixel points at), before anything below can fail half way.
            forget_all_shots();
            if (f.x, f.y) != (pos.x, pos.y) {
                win.set_position(tauri::PhysicalPosition::new(f.x, f.y)).map_err(|_| NO_SCREEN)?;
            }
            win.set_size(tauri::PhysicalSize::new(f.w.saturating_sub(deco.0).max(1), f.h.saturating_sub(deco.1).max(1))).map_err(|_| NO_SCREEN)?;
            let now = win.inner_size().map_err(|_| NO_SCREEN)?.to_logical::<f64>(win.scale_factor().unwrap_or(k));
            Ok((now.width.round(), now.height.round()))
        });
        let _ = tx.send(r);
    })
    .map_err(|_| NOT_READY)?;
    match rx.recv_timeout(PAGE_WAIT) {
        Ok(Some(r)) => r,
        Ok(None) => Err(confirm::STOPPED),
        Err(_) => Err(TIMED_OUT),
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
fn set_window_size(_: &AppHandle, _: u64, _: u32, _: f64, _: f64) -> Result<(f64, f64), &'static str> {
    Err(NO_WINDOWS) // shortcut: 2c adds Windows
}

// ---- gif_creator ----

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawGif {
    action: String,
    #[serde(rename = "tabId")]
    tab_id: u32,
    download: Option<bool>,
    filename: Option<String>,
    /// CiC's overlay options (click circles, labels). Accepted and not drawn.
    options: Option<serde_json::Map<String, Value>>,
}

#[derive(Debug, PartialEq)]
pub enum Gif {
    Start(u32),
    Stop(u32),
    Clear(u32),
    /// The tab and the file name stem Claude gave (checked), if any.
    Export(u32, Option<String>),
}

/// `gif_creator` takes `{action, tabId}`; export also `download` (true or absent: Iron only saves),
/// `filename` and `options`. Only export takes the last three.
pub fn parse_gif(args: &Value) -> Result<Gif, &'static str> {
    strict(args)?;
    let raw = serde_json::from_value::<RawGif>(args.clone()).map_err(|_| BAD_ARGS)?;
    let extra = raw.download.is_some() || raw.filename.is_some() || raw.options.is_some();
    let tab = raw.tab_id;
    match raw.action.as_str() {
        "start_recording" if !extra => Ok(Gif::Start(tab)),
        "stop_recording" if !extra => Ok(Gif::Stop(tab)),
        "clear" if !extra => Ok(Gif::Clear(tab)),
        "export" if raw.download != Some(false) => Ok(Gif::Export(tab, raw.filename.map(|f| stem(&f)).transpose()?)),
        _ => Err(BAD_ARGS),
    }
}

/// Claude's file name, without ".gif" (any case): 1 to 64 of A-Z a-z 0-9 space . _ - and not
/// starting with a dot or a space. Anything else is refused, not cleaned.
pub fn stem(name: &str) -> Result<String, &'static str> {
    let s = name.len().checked_sub(4).filter(|&i| name.is_char_boundary(i) && name[i..].eq_ignore_ascii_case(".gif")).map_or(name, |i| &name[..i]);
    let ok = (1..=MAX_STEM).contains(&s.len()) && !s.starts_with(['.', ' ']) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b" ._-".contains(&b));
    if ok {
        Ok(s.to_string())
    } else {
        Err(BAD_ARGS)
    }
}

/// Who a recording belongs to: (sidebar job, outside connection). An outside client is (0, its
/// connection); a sidebar task is (its job, 0). A direct call (selftest) is (0, 0).
type Owner = (u64, u64);

fn owner_of(seen: u64) -> Owner {
    (agent::job_of(seen), conn_of(seen))
}

struct Rec {
    owner: Owner,
    /// The start call's stop mark.
    mark: u64,
    /// This recording's own number (`next_gen`): an export saves only while the same recording is
    /// still there, so a drop or a new start during the encode refuses the save (fix round 2).
    gen: u64,
    on: bool,
    frames: Vec<(Arc<[u8]>, Instant, u64)>,
    bytes: usize,
    /// Frames past a cap, not kept.
    skipped: usize,
}

struct Recs {
    by_tab: Vec<(u32, Rec)>,
    /// Exports so far per owner: (owner, count, bytes).
    exports: Vec<(Owner, usize, usize)>,
}

/// Recordings by tab. A leaf lock except in `publish`, which holds it (under INPUT) while it reads
/// the tab list and links the file: INPUT, then RECS, then the tabs lock. Nothing takes RECS while
/// it holds the tabs lock (`drop_recordings` runs outside `tabs::with`).
static RECS: Mutex<Recs> = Mutex::new(Recs { by_tab: Vec::new(), exports: Vec::new() });
static GENS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn next_gen() -> u64 {
    GENS.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
}

fn recs() -> MutexGuard<'static, Recs> {
    RECS.lock().unwrap_or_else(|e| e.into_inner())
}

/// These tabs' recordings go (tabs.rs `stop_capture`: a Stop, a task's end, an unshare; shield.rs
/// `forget`: the view closed). Selftest control `IRON_GIF_CONTROL=keeprec` keeps them.
pub fn drop_recordings(ids: &[u32]) {
    if gif_control("keeprec") {
        return;
    }
    recs().by_tab.retain(|(t, _)| !ids.contains(t));
}

/// An outside connection closed (`conn`, job 0) or a sidebar task ended (`job`, conn 0): its
/// recordings and its export count go.
pub fn forget_owner(job: u64, conn: u64) {
    if gif_control("keeprec") {
        return;
    }
    let mut g = recs();
    g.by_tab.retain(|(_, r)| r.owner != (job, conn));
    g.exports.retain(|e| e.0 != (job, conn));
}

/// Selftest negative control `IRON_GIF_CONTROL=<what>`. Always false in a normal build.
pub fn gif_control(what: &str) -> bool {
    cfg!(feature = "selftest") && std::env::var("IRON_GIF_CONTROL").is_ok_and(|v| v == what)
}

/// Is `r` this owner's? Selftest control `anyowner`: every caller's (the bug the owner rule stops).
fn mine(r: &Rec, owner: Owner) -> bool {
    r.owner == owner || gif_control("anyowner")
}

/// How many frames tab `tab`'s recording holds (selftest).
#[cfg(any(test, feature = "selftest"))]
pub fn frames_of(tab: u32) -> Option<usize> {
    recs().by_tab.iter().find(|(t, _)| *t == tab).map(|(_, r)| r.frames.len())
}

/// A full screenshot of `tab` that Claude got through call mark `seen`: a frame if this caller is
/// recording that tab. The recording's own Stop mark must still hold (a Stop or the task's end
/// stops it even before its hooks run). Frames of all recordings together stay under 60 MB.
pub(super) fn frame(tab: u32, seen: u64, jpeg: &[u8]) {
    let owner = owner_of(seen);
    let mut g = recs();
    let all: usize = g.by_tab.iter().map(|(_, r)| r.bytes).sum();
    let Some((_, r)) = g.by_tab.iter_mut().find(|(t, _)| *t == tab) else { return };
    if !r.on || !mine(r, owner) || (agent::stopped(r.mark) && !gif_control("nostop")) {
        return;
    }
    if r.frames.len() >= MAX_FRAMES || r.bytes + jpeg.len() > MAX_REC_BYTES || all + jpeg.len() > MAX_ALL_BYTES {
        r.skipped += 1;
        return;
    }
    r.bytes += jpeg.len();
    r.frames.push((Arc::from(jpeg), Instant::now(), next_gen()));
}

/// The number the next frame will get: a batch takes it before each action.
pub fn frame_mark() -> u64 {
    GENS.load(std::sync::atomic::Ordering::SeqCst)
}

/// A batch cut an action's picture from its reply: this caller's frames numbered `from` or later go,
/// so nothing Claude did not see ends up in a GIF. A recording that lost a frame gets a new number,
/// so an export already encoding it saves nothing. Call on the call's own thread (`owner_of`).
pub fn forget_frames_since(seen: u64, from: u64) {
    let owner = owner_of(seen);
    for (_, r) in recs().by_tab.iter_mut().filter(|(_, r)| mine(r, owner)) {
        let n = r.frames.len();
        r.frames.retain(|f| f.2 < from);
        if r.frames.len() != n {
            r.bytes = r.frames.iter().map(|f| f.0.len()).sum();
            r.gen = next_gen();
        }
    }
}

pub(super) fn gif_creator(app: &AppHandle, seen: u64, g: &Gif) -> Result<Reply, &'static str> {
    let tab = match g {
        Gif::Start(t) | Gif::Stop(t) | Gif::Clear(t) | Gif::Export(t, _) => *t,
    };
    let t = pick(&group(app, seen), tab).map_err(|e| gone_or(app, tab, seen, e))?.clone();
    let owner = owner_of(seen);
    let done = |text: String| Ok(Reply { text, error: false, image: None, gens: Vec::new() });
    match g {
        Gif::Start(_) => {
            if t.hidden {
                return Err(HIDDEN_NO_WINDOW);
            }
            // The Stop check and the start in one step under the lock, so a Stop's drop cannot land
            // between them and leave a live recording. Another owner's recording that its Stop has
            // not ended is never replaced.
            {
                let mut g = recs();
                if agent::stopped(seen) {
                    return Err(confirm::STOPPED);
                }
                if g.by_tab.iter().any(|(id, r)| *id == tab && !mine(r, owner) && !agent::stopped(r.mark)) {
                    return Err(GIF_BUSY);
                }
                g.by_tab.retain(|(id, _)| *id != tab);
                g.by_tab.push((tab, Rec { owner, mark: seen, gen: next_gen(), on: true, frames: Vec::new(), bytes: 0, skipped: 0 }));
            }
            note("gif_creator", &t.url, "recording started");
            done(format!("Recording tab {tab}. Each screenshot of this tab is now a frame (at most {MAX_FRAMES}). Take one now for the first frame, and one before stop_recording for the last."))
        }
        Gif::Stop(_) => {
            let n = with_rec(tab, owner, |r| {
                r.on = false;
                r.frames.len()
            })?;
            note("gif_creator", &t.url, &format!("recording stopped, {n} frames"));
            done(format!("Stopped recording tab {tab}: {n} frames kept. Use export to save the GIF."))
        }
        Gif::Clear(_) => {
            with_rec(tab, owner, |_| ())?;
            recs().by_tab.retain(|(id, r)| !(*id == tab && mine(r, owner)));
            note("gif_creator", &t.url, "recording cleared");
            done(format!("Cleared the recording of tab {tab}."))
        }
        Gif::Export(_, name) => {
            let (frames, skipped, gen) = with_rec(tab, owner, |r| (r.frames.clone(), r.skipped, r.gen))?;
            if frames.is_empty() {
                return Err(NO_FRAMES);
            }
            let used = |g: &Recs| g.exports.iter().find(|e| e.0 == owner).map_or((0, 0), |e| (e.1, e.2));
            if used(&recs()).0 >= MAX_EXPORTS {
                return Err(EXPORT_LIMIT);
            }
            let count = frames.len();
            let gif = encode(&frames)?;
            drop(frames);
            // The budget is taken before the file is written (one step under the lock), so two
            // exports at once cannot both pass it.
            {
                let mut g = recs();
                let (n, bytes) = used(&g);
                if n >= MAX_EXPORTS || bytes + gif.len() > MAX_EXPORT_BYTES {
                    return Err(EXPORT_LIMIT);
                }
                g.exports.retain(|e| e.0 != owner);
                g.exports.push((owner, n + 1, bytes + gif.len()));
            }
            let stem = name.clone().unwrap_or_else(|| format!("recording-{}", crate::db::now_ms()));
            let saved = save(app, &stem, &gif, seen, (tab, owner, gen))?;
            note("gif_creator", &t.url, &format!("saved a GIF, {count} frames, {} KB", gif.len() / 1024));
            let mut text = format!("Saved {saved} in Downloads: {count} frames, {} KB.", gif.len() / 1024);
            if skipped > 0 {
                text.push_str(&format!(" {skipped} later screenshots were not kept (at most {MAX_FRAMES} frames, 30 MB)."));
            }
            done(text)
        }
    }
}

/// Run `f` on the caller's recording of `tab`, or NO_RECORDING (another caller's looks the same).
fn with_rec<T>(tab: u32, owner: Owner, f: impl FnOnce(&mut Rec) -> T) -> Result<T, &'static str> {
    let mut g = recs();
    g.by_tab.iter_mut().find(|(t, r)| *t == tab && mine(r, owner)).map(|(_, r)| f(r)).ok_or(NO_RECORDING)
}

/// Each frame shows until the next one was taken (0.2 to 5 s); the last one for 2 s.
pub fn delays(at: &[Instant]) -> Vec<f64> {
    let mut d: Vec<f64> = at.windows(2).map(|w| w[1].saturating_duration_since(w[0]).as_secs_f64().clamp(0.2, 5.0)).collect();
    if !at.is_empty() {
        d.push(2.0);
    }
    d
}

#[cfg(target_os = "macos")]
fn encode(frames: &[(Arc<[u8]>, Instant, u64)]) -> Result<Vec<u8>, &'static str> {
    let at: Vec<Instant> = frames.iter().map(|f| f.1).collect();
    let input: Vec<(&[u8], f64)> = frames.iter().zip(delays(&at)).map(|(f, d)| (&*f.0, d)).collect();
    let gif = crate::mac::gif::encode(&input).map_err(|_| GIF_FAILED)?;
    if gif.len() > MAX_GIF_BYTES {
        return Err(GIF_TOO_BIG);
    }
    Ok(gif)
}

#[cfg(windows)]
fn encode(frames: &[(Arc<[u8]>, Instant, u64)]) -> Result<Vec<u8>, &'static str> {
    let at: Vec<Instant> = frames.iter().map(|f| f.1).collect();
    let input: Vec<(&[u8], f64)> = frames.iter().zip(delays(&at)).map(|(f, d)| (&*f.0, d)).collect();
    let gif = crate::wingif::encode(&input).map_err(|_| GIF_FAILED)?;
    if gif.len() > MAX_GIF_BYTES {
        return Err(GIF_TOO_BIG);
    }
    Ok(gif)
}

#[cfg(not(any(target_os = "macos", windows)))]
fn encode(_: &[(Arc<[u8]>, Instant, u64)]) -> Result<Vec<u8>, &'static str> {
    Err(NO_WINDOWS)
}

/// The selftest's Downloads folder (never Ali's real one).
#[cfg(feature = "selftest")]
pub static TEST_DIR: Mutex<Option<std::path::PathBuf>> = Mutex::new(None);

/// Selftest hook: how long an export waits between its temp file and the publish, so a line can
/// Stop or unshare in between.
#[cfg(feature = "selftest")]
pub static HOLD_PUBLISH_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub const REC_ENDED: &str = "The recording ended before the GIF was saved (a Stop, an unshare or a closed tab). Nothing was saved.";

/// Our own temp file, removed when dropped whatever happened (a published GIF keeps its own name).
struct Temp(std::path::PathBuf);

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// The recording an export is for: (tab, owner, its `gen`).
type Want = (u32, Owner, u64);

/// Are `a` and `b` on one volume (so a hard link between them works)?
fn same_volume(a: &std::path::Path, b: &std::path::Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        matches!((std::fs::metadata(a), std::fs::metadata(b)), (Ok(x), Ok(y)) if x.dev() == y.dev())
    }
    #[cfg(not(unix))]
    {
        let _ = (a, b);
        true
    }
}

/// Save `gif` as a new file "<stem>.gif" in Downloads, or "<stem> (2).gif" and on if taken
/// (downloads.rs `publish`). Fix round 2: the bytes go to a temp file of our own first, off the main
/// thread, in the private downloads staging folder; the real name appears only in `publish`, under
/// the Stop gate and the recordings lock, so once a Stop, an unshare or a closed tab returns, no GIF
/// of that recording can appear. The file name saved.
fn save(app: &AppHandle, stem: &str, gif: &[u8], seen: u64, want: Want) -> Result<String, &'static str> {
    use std::io::Write;
    use tauri::Manager;
    #[cfg(feature = "selftest")]
    let test = TEST_DIR.lock().unwrap_or_else(|e| e.into_inner()).clone();
    #[cfg(not(feature = "selftest"))]
    let test: Option<std::path::PathBuf> = None;
    let dir = match test {
        Some(d) => d,
        None => crate::downloads::resolve_dir(app).map_err(|_| SAVE_FAILED)?,
    };
    let staging = crate::downloads::staging_dir(&app.state::<crate::db::DataDir>().0).map_err(|_| SAVE_FAILED)?;
    // shortcut: a Downloads folder on another volume gets the temp file next to it (the link must
    // stay on one volume, and a copy under the Stop gate would block the main thread); a crash
    // right then leaves a hidden .iron-gif-*.tmp there. Upgrade if Ali moves Downloads off the disk.
    let near = if same_volume(&staging, &dir) { staging } else { dir.clone() };
    let path = near.join(format!(".iron-gif-{}.tmp", crate::sync::new_id()));
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // The default mode, so the published file follows the umask like any other download.
        o.custom_flags(libc::O_NOFOLLOW);
    }
    // Not ours until this open made it: only then may Temp remove it.
    let mut f = o.open(&path).map_err(|_| SAVE_FAILED)?;
    let tmp = Temp(path);
    f.write_all(gif).and_then(|()| f.sync_all()).map_err(|_| SAVE_FAILED)?;
    drop(f);
    #[cfg(feature = "selftest")]
    std::thread::sleep(Duration::from_millis(HOLD_PUBLISH_MS.load(std::sync::atomic::Ordering::SeqCst)));
    let (tx, rx) = std::sync::mpsc::channel();
    // 0: waiting, 1: the main thread took it, 2: this thread gave up (the main step then only
    // removes the temp file).
    let state = Arc::new(Mutex::new(0u8));
    let (app2, state2, stem2) = (app.clone(), state.clone(), stem.to_string());
    app.run_on_main_thread(move || {
        let mut s = state2.lock().unwrap_or_else(|e| e.into_inner());
        if *s == 2 {
            return;
        }
        *s = 1;
        let r = agent::send_if_live(seen, 0, || publish(&app2, &dir, &stem2, &tmp, seen, want)).unwrap_or(Err(confirm::STOPPED));
        drop(tmp);
        let _ = tx.send(r);
    })
    .map_err(|_| SAVE_FAILED)?;
    match rx.recv_timeout(PAGE_WAIT) {
        Ok(r) => r,
        Err(_) => {
            let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
            if *s == 0 {
                *s = 2;
                return Err(TIMED_OUT);
            }
            drop(s);
            // The main step ran (it sends before it lets go of the state), so this is at once.
            rx.recv_timeout(Duration::from_secs(1)).unwrap_or(Err(SAVE_FAILED))
        }
    }
}

/// On the main thread under INPUT (no Stop passes) with RECS held (no drop of the recording passes):
/// the same recording, not stopped, still this caller's, of a tab still shared with it. Then
/// downloads.rs `publish` links the temp file in under a free name (never over a file or a link).
/// Selftest control `IRON_GIF_CONTROL=publishany` skips the recording and tab checks.
fn publish(app: &AppHandle, dir: &std::path::Path, stem: &str, tmp: &Temp, seen: u64, (tab, owner, gen): Want) -> Result<String, &'static str> {
    let g = recs();
    let same = g.by_tab.iter().any(|(t, r)| *t == tab && r.gen == gen && mine(r, owner) && !agent::stopped(r.mark));
    if !gif_control("publishany") && (!same || pick(&group_as(app, seen, owner.1), tab).is_err()) {
        return Err(REC_ENDED);
    }
    let saved = crate::downloads::publish(&tmp.0, dir, &format!("{stem}.gif"), true).map_err(|_| SAVE_FAILED)?;
    drop(g);
    saved.file_name().map(|n| n.to_string_lossy().into_owned()).ok_or(SAVE_FAILED)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resize_arguments() {
        assert_eq!(parse_resize(&json!({"width": 800.4, "height": 600, "tabId": 3})), Ok(Resize { tab: 3, width: 800.0, height: 600.0 }));
        for bad in [json!({"width": 800, "height": 600}), json!({"width": 0, "height": 600, "tabId": 1}), json!({"width": 800, "height": 1e9, "tabId": 1}), json!({"width": "800", "height": 600, "tabId": 1}), json!({"width": 800, "height": 600, "tabId": 1, "x": 0}), json!({"width": null, "height": 600, "tabId": 1})] {
            assert_eq!(parse_resize(&bad), Err(BAD_ARGS), "{bad}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn resize_stays_on_its_screen_and_above_the_minimum() {
        use crate::mac::window::Frame;
        // A 2x screen of 1512 x 945 points at the origin; the window at (200, 100) px with a 0 px border.
        let screen = Frame { x: 0, y: 0, w: 3024, h: 1890 };
        assert_eq!(fit_frame((200, 100), (1000.0, 700.0), (0, 0), 2.0, screen), Some(Frame { x: 200, y: 100, w: 2000, h: 1400 }));
        // Too big: the screen's size, moved onto it.
        assert_eq!(fit_frame((200, 100), (90_000.0, 90_000.0), (0, 0), 2.0, screen), Some(screen));
        // Too small: the 640 x 400 minimum.
        assert_eq!(fit_frame((200, 100), (100.0, 50.0), (0, 0), 2.0, screen), Some(Frame { x: 200, y: 100, w: 1280, h: 800 }));
        // A window on a second screen to the right stays there (only its own screen is passed).
        let right = Frame { x: 3024, y: 0, w: 2000, h: 1000 };
        let f = fit_frame((3500, 50), (5000.0, 5000.0), (0, 0), 1.0, right).unwrap();
        assert!(f.x >= 3024 && f.x + f.w as i32 <= 5024 && f.h <= 1000, "{f:?}");
    }

    #[test]
    fn gif_arguments_and_names() {
        assert_eq!(parse_gif(&json!({"action": "start_recording", "tabId": 2})), Ok(Gif::Start(2)));
        assert_eq!(parse_gif(&json!({"action": "export", "tabId": 2, "download": true, "filename": "Demo run.GIF", "options": {"showClickIndicators": true}})), Ok(Gif::Export(2, Some("Demo run".into()))));
        assert_eq!(parse_gif(&json!({"action": "export", "tabId": 2})), Ok(Gif::Export(2, None)));
        for bad in [
            json!({"action": "export", "tabId": 2, "download": false}),
            json!({"action": "export", "tabId": 2, "coordinate": [1, 2]}),
            json!({"action": "start_recording", "tabId": 2, "filename": "a"}),
            json!({"action": "record", "tabId": 2}),
            json!({"action": "clear"}),
        ] {
            assert_eq!(parse_gif(&bad), Err(BAD_ARGS), "{bad}");
        }
        for bad in ["../x", "a/b", ".hidden", " lead", "", ".gif", "name\u{202e}fig", "a\nb", &"x".repeat(65), "é"] {
            assert_eq!(stem(bad), Err(BAD_ARGS), "{bad:?}");
        }
        assert_eq!(stem("run-2_final.v1"), Ok("run-2_final.v1".into()));
    }

    #[test]
    fn frames_follow_the_owner_and_the_caps() {
        let tab = 9_901;
        recs().by_tab.push((tab, Rec { owner: (0, 0), mark: agent::mark(0), gen: 0, on: true, frames: Vec::new(), bytes: 0, skipped: 0 }));
        // Other unit tests press Stop at any time: each frame here uses a fresh mark for the
        // recording and the call (the Stop rule is a selftest line).
        let add = |what: &[u8], seen_job: u64| {
            if let Some((_, r)) = recs().by_tab.iter_mut().find(|(t, _)| *t == tab) {
                r.mark = agent::mark(0);
            }
            frame(tab, agent::mark(seen_job), what);
        };
        add(b"one", 0);
        add(b"another owner", 5);
        assert_eq!(frames_of(tab), Some(1));
        for _ in 0..MAX_FRAMES + 3 {
            add(b"x", 0);
        }
        assert_eq!(frames_of(tab), Some(MAX_FRAMES));
        drop_recordings(&[tab]);
        assert_eq!(frames_of(tab), None);
        add(b"after", 0);
        assert_eq!(frames_of(tab), None, "no recording, no frame");
        // A connection's close drops only its own recordings.
        let mark = agent::mark(0);
        recs().by_tab.push((tab, Rec { owner: (0, 77), mark, gen: 0, on: true, frames: Vec::new(), bytes: 0, skipped: 0 }));
        recs().by_tab.push((tab + 1, Rec { owner: (0, 78), mark, gen: 0, on: true, frames: Vec::new(), bytes: 0, skipped: 0 }));
        forget_owner(0, 77);
        assert_eq!((frames_of(tab), frames_of(tab + 1)), (None, Some(0)));
        forget_owner(0, 78);
        assert_eq!(frames_of(tab + 1), None);
    }

    #[test]
    fn delays_are_the_gaps_clamped() {
        let t = Instant::now();
        let d = delays(&[t, t + Duration::from_millis(50), t + Duration::from_secs(2), t + Duration::from_secs(60)]);
        assert_eq!(d, vec![0.2, 1.95, 5.0, 2.0]);
        assert!(delays(&[]).is_empty());
    }
}
