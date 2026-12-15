// Tab sleeping (Phase 7 item 4): the switch, its saved choice and the one timer. The sleeping itself is in
// tabs.rs (`sleep_round`). Off by default: a marker file in the data folder says "on".
// The timer thread exists only while the switch is on, so with it off there is no new wakeup at all.
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use tauri::{AppHandle, Manager};

const MARKER: &str = "sleep-tabs";
/// A background tab sleeps after this long idle (Ali, 29/11/26: 30 minutes).
const IDLE_SECS: u64 = 30 * 60;
/// How often the timer looks.
const TICK: Duration = Duration::from_secs(60);

static ON: AtomicBool = AtomicBool::new(false);
static RUNNING: AtomicBool = AtomicBool::new(false);
/// The selftest's short idle time in seconds (0: the real one).
static IDLE_FOR_TESTS: AtomicU64 = AtomicU64::new(0);

pub fn is_on() -> bool {
    ON.load(Ordering::SeqCst)
}

/// Read the saved choice. Call once at start, after the data folder is known.
pub fn start(app: &AppHandle, dir: &std::path::Path) {
    ON.store(dir.join(MARKER).is_file(), Ordering::SeqCst);
    if is_on() {
        spawn_timer(app);
    }
}

/// The menu click. On is saved first and takes effect only if the save worked.
pub fn set(app: &AppHandle, on: bool) -> Result<(), String> {
    let marker = app.state::<crate::db::DataDir>().0.join(MARKER);
    if on {
        std::fs::write(&marker, b"on").map_err(|e| e.to_string())?;
        ON.store(true, Ordering::SeqCst);
        spawn_timer(app);
    } else {
        ON.store(false, Ordering::SeqCst);
        if marker.exists() {
            std::fs::remove_file(&marker).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn idle() -> Duration {
    Duration::from_secs(match IDLE_FOR_TESTS.load(Ordering::Relaxed) {
        0 => IDLE_SECS,
        n => n,
    })
}

/// Is the timer thread alive? (selftest)
#[cfg(feature = "selftest")]
pub fn timer_running() -> bool {
    RUNNING.load(Ordering::SeqCst)
}

#[cfg(feature = "selftest")]
pub fn set_idle_for_tests(secs: u64) {
    IDLE_FOR_TESTS.store(secs, Ordering::SeqCst);
}

#[cfg(feature = "selftest")]
pub fn round_for_tests(app: &AppHandle, pressure: bool) -> usize {
    crate::tabs::sleep_round(app, idle(), pressure)
}

fn spawn_timer(app: &AppHandle) {
    if RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    std::thread::spawn(move || loop {
        std::thread::sleep(TICK);
        if !is_on() {
            // Say we are gone, then look once more: a switch turned on in between must not lose its timer.
            RUNNING.store(false, Ordering::SeqCst);
            if is_on() && !RUNNING.swap(true, Ordering::SeqCst) {
                continue;
            }
            return;
        }
        // Under a macOS memory warning every idle-or-not background tab that may sleep does.
        crate::tabs::sleep_round(&app, idle(), crate::plat::memory_pressure());
    });
}
