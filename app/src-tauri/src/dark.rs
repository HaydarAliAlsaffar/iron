// Dark pages: the saved settings (dark.json) and the script text. The script itself is dark.js.
// Filter mode only: the page is inverted by CSS when the Mac is dark and the page is light.
// Nothing is installed in a tab while the global switch is off, so the off state costs nothing.
// shortcut: Mac only, add WebView2 when Phase 2c starts
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tauri::AppHandle;

use crate::filters::normalize_host;

/// Most sites on the off list.
const MAX_OFF: usize = 1000;
const FILE: &str = "dark.json";
const JS: &str = include_str!("dark.js");

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Config {
    #[serde(default)]
    pub on: bool,
    /// Sites where dark pages are off (a site also covers its subdomains).
    #[serde(default)]
    pub off: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Config { on: false, off: vec![] } // off unless Ali turns it on (30/11/26)
    }
}

impl Config {
    /// Parse the file. Bad or duplicate hosts are dropped and the list is capped.
    fn parse(bytes: &[u8]) -> Option<Config> {
        let mut c: Config = serde_json::from_slice(bytes).ok()?;
        let mut clean: Vec<String> = vec![];
        for h in c.off.iter().filter_map(|h| normalize_host(h)) {
            if !clean.contains(&h) && clean.len() < MAX_OFF {
                clean.push(h);
            }
        }
        c.off = clean;
        Some(c)
    }

    fn is_off(&self, host: &str) -> bool {
        let host = host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase();
        self.off.iter().any(|h| host == *h || host.ends_with(&format!(".{h}")))
    }

    /// Turn dark pages off for `host`, or on again. Turning on also clears an entry for a parent
    /// site that covers it, or the check mark could never come back.
    fn set_site(&mut self, host: &str, on: bool) -> Result<(), String> {
        let host = normalize_host(host).ok_or("not a valid site name")?;
        if on {
            self.off.retain(|h| host != *h && !host.ends_with(&format!(".{h}")));
        } else if !self.is_off(&host) {
            if self.off.len() >= MAX_OFF {
                return Err("too many sites on the dark mode off list".into());
            }
            self.off.push(host);
        }
        Ok(())
    }

    /// The page script with the off list inside. serde_json writes the hosts, so no host text
    /// is ever pasted in raw. None while the global switch is off.
    fn script(&self, perf: bool) -> Option<String> {
        let off = serde_json::to_string(&self.off).ok()?;
        self.on.then(|| JS.replace("/*OFF*/[]", &off).replace("/*PERF*/false", if perf { "true" } else { "false" }))
    }
}

struct Store {
    dir: Option<PathBuf>,
    cfg: Config,
}

static STORE: Mutex<Store> = Mutex::new(Store { dir: None, cfg: Config { on: true, off: Vec::new() } });

fn store() -> std::sync::MutexGuard<'static, Store> {
    STORE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Temp file, fsync, rename (the pattern of session.rs), so a crash never leaves half a file.
fn write_atomic(dir: &Path, cfg: &Config) -> std::io::Result<()> {
    let tmp = dir.join(format!("{FILE}.tmp"));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&tmp)?;
    file.write_all(&serde_json::to_vec(cfg)?)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&tmp, dir.join(FILE))?;
    #[cfg(unix)]
    std::fs::File::open(dir)?.sync_all()?;
    Ok(())
}

pub fn is_on() -> bool {
    store().cfg.on
}

pub fn is_off(host: &str) -> bool {
    store().cfg.is_off(host)
}

/// Load dark.json and give the tabs the script. Call before any tab exists.
pub fn start(app: &AppHandle, dir: &Path) {
    #[cfg_attr(not(feature = "selftest"), allow(unused_mut))]
    let mut cfg = crate::session::read_capped(&dir.join(FILE)).and_then(|b| Config::parse(&b)).unwrap_or_default();
    #[cfg(feature = "selftest")]
    {
        crate::selftest::force_appearance();
        if let Some(on) = crate::selftest::dark_override() {
            cfg.on = on;
        }
        if crate::selftest::probe_no_init_flag() {
            cfg.on = false; // --no-init drops the dark script too
        }
    }
    let mut s = store();
    s.dir = Some(dir.to_path_buf());
    s.cfg = cfg;
    drop(s);
    apply(app);
}

/// The global switch. Open pages change on their next load.
pub fn set_enabled(app: &AppHandle, on: bool) -> Result<(), String> {
    change(app, |c| {
        c.on = on;
        Ok(())
    })
}

/// Dark pages on or off for one site (and its subdomains). The caller reloads that site's tabs.
pub fn set_site(app: &AppHandle, host: &str, on: bool) -> Result<(), String> {
    change(app, |c| c.set_site(host, on))
}

// Save first, keep the change in memory only if the save worked, then update the tabs.
fn change(app: &AppHandle, f: impl FnOnce(&mut Config) -> Result<(), String>) -> Result<(), String> {
    let mut s = store();
    let mut next = s.cfg.clone();
    f(&mut next)?;
    if let Some(dir) = &s.dir {
        write_atomic(dir, &next).map_err(|e| format!("could not save dark.json: {e}"))?;
    }
    s.cfg = next;
    drop(s);
    apply(app);
    Ok(())
}

#[cfg(target_os = "macos")]
fn apply(app: &AppHandle) {
    let js = store().cfg.script(cfg!(feature = "selftest"));
    let _ = app.run_on_main_thread(move || crate::mac::blocker::set_dark(js));
}

#[cfg(windows)]
fn apply(app: &AppHandle) {
    let js = store().cfg.script(cfg!(feature = "selftest"));
    let _ = app.run_on_main_thread(move || crate::winview::set_dark(js));
}

#[cfg(not(any(target_os = "macos", windows)))]
fn apply(_: &AppHandle) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(off: &[&str]) -> Config {
        Config { on: true, off: off.iter().map(|s| s.to_string()).collect() }
    }

    #[test]
    fn subdomains_match_but_lookalikes_do_not() {
        let c = cfg(&["example.com"]);
        assert!(c.is_off("example.com") && c.is_off("www.example.com") && c.is_off("A.B.EXAMPLE.com."));
        assert!(!c.is_off("notexample.com") && !c.is_off("example.com.evil.org") && !c.is_off("com"));
    }

    #[test]
    fn list_is_capped() {
        let mut c = Config::default();
        for i in 0..MAX_OFF {
            c.set_site(&format!("s{i}.test"), false).unwrap();
        }
        assert!(c.set_site("extra.test", false).is_err());
        assert_eq!(c.off.len(), MAX_OFF);
        let big = serde_json::to_vec(&Config { on: true, off: (0..MAX_OFF + 50).map(|i| format!("p{i}.test")).collect() }).unwrap();
        assert_eq!(Config::parse(&big).unwrap().off.len(), MAX_OFF);
    }

    #[test]
    fn bad_hosts_are_refused_or_dropped() {
        let mut c = Config::default();
        for bad in ["", "a/b", "exa mple.com", "x\"];alert(1);//", "host:80", "</script>"] {
            assert!(c.set_site(bad, false).is_err(), "{bad}");
        }
        assert!(c.off.is_empty());
        let parsed = Config::parse(br#"{"on":false,"off":["good.com","bad host","GOOD.com","a/b"]}"#).unwrap();
        assert_eq!((parsed.on, parsed.off), (false, vec!["good.com".to_string()]));
        assert!(Config::parse(b"not json").is_none());
        assert!(!Config::parse(b"{}").unwrap().on); // default is off
    }

    #[test]
    fn turning_on_clears_the_covering_entry() {
        let mut c = cfg(&["example.com", "other.org"]);
        c.set_site("www.example.com", true).unwrap();
        assert_eq!(c.off, vec!["other.org".to_string()]);
    }

    #[test]
    fn script_embeds_hosts_as_json_and_is_none_when_off() {
        let c = cfg(&["example.com"]);
        let js = c.script(false).unwrap();
        assert!(js.contains(r#"var OFF = ["example.com"];"#) && js.contains("var PERF = false;"));
        assert!(c.script(true).unwrap().contains("var PERF = true;"));
        // Even a hostile entry written straight into the struct stays inside a JSON string.
        let evil = cfg(&["a\"];alert(1);//"]).script(false).unwrap();
        assert!(evil.contains(r#"["a\"];alert(1);//"]"#));
        assert!(Config { on: false, ..c }.script(false).is_none());
    }

    #[test]
    fn file_round_trip_is_atomic_and_private() {
        let dir = std::env::temp_dir().join(format!("iron-dark-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let c = cfg(&["example.com"]);
        write_atomic(&dir, &c).unwrap();
        assert_eq!(Config::parse(&std::fs::read(dir.join(FILE)).unwrap()), Some(c));
        assert!(!dir.join("dark.json.tmp").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
