use adblock::content_blocking::{CbRuleEquivalent, CbType};
use adblock::lists::{parse_filter, ParseOptions, ParsedLine};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;
use std::sync::Mutex;

#[cfg(test)]
mod tests;

const LIST_LIMIT: u64 = 30 * 1024 * 1024;
const SMALL_LIMIT: u64 = 1024 * 1024;
const HOUR: u64 = 3_600_000;
static OPERATION: Mutex<()> = Mutex::new(());

#[derive(Deserialize)]
struct Source { name: String, url: String }

#[derive(Default, Deserialize, Serialize)]
pub struct Meta { pub etag: Option<String>, pub fetched_ms: u64, #[serde(default)] pub last_attempt_ms: Option<u64> }

pub struct SourceStatus { pub name: String, pub result: Result<String, String> }

/// `trusted[i]` says list `i` came from uBlock Origin's own list site (see `trusted_source`).
/// `modes` is the one snapshot of sites.json that this build used.
pub struct EngineInputs { pub trusted: Vec<bool>, pub lists: Vec<String>, pub custom: String, pub dropped_sites: Vec<String>, pub modes: BTreeMap<String, String> }

/// Only lists fetched from uBlock Origin's own list site may use trusted scriptlets. The decision
/// is by address, never by the name in sources.json. (Redirects: a uBO address that redirects
/// elsewhere would still count, as ureq follows up to 3. uAssets does not redirect.)
pub fn trusted_source(url: &str) -> bool {
    ["https://ublockorigin.github.io/uAssets/", "https://raw.githubusercontent.com/uBlockOrigin/uAssets/"].iter().any(|p| url.starts_with(p))
}

pub fn should_update(meta: &Meta, now_ms: u64) -> bool {
    let fetch_due = meta.fetched_ms > now_ms || now_ms - meta.fetched_ms >= HOUR;
    let attempt_due = meta.last_attempt_ms.is_none_or(|time| time > now_ms || now_ms - time >= HOUR);
    fetch_due && attempt_due
}

fn read_limited(path: &Path, limit: u64) -> Result<String, String> {
    let file = fs::File::open(path).map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    if bytes.len() as u64 > limit { return Err("file too large".into()); }
    String::from_utf8(bytes).map_err(|e| e.to_string())
}

fn optional_file(path: &Path, limit: u64) -> Result<String, String> {
    match read_limited(path, limit) {
        Err(_) if !path.exists() => Ok(String::new()),
        other => other,
    }
}

fn safe_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let reserved = matches!(lower.as_str(), "con" | "nul" | "aux" | "prn")
        || (lower.len() == 4 && (lower.starts_with("com") || lower.starts_with("lpt")) && matches!(lower.as_bytes()[3], b'1'..=b'9'));
    !reserved && !name.is_empty() && name.len() <= 100 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn sources(dir: &Path) -> Result<Vec<Source>, String> {
    let text = read_limited(&dir.join("sources.json"), SMALL_LIMIT)?;
    let sources: Vec<Source> = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let mut names = HashSet::new();
    if sources.iter().any(|s| !safe_name(&s.name) || !names.insert(s.name.to_ascii_lowercase())) {
        return Err("invalid or duplicate source name".into());
    }
    Ok(sources)
}

fn clean_temps(dir: &Path) -> Result<(), String> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.to_string()),
    };
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(".filters-") && name.ends_with(".tmp") && entry.file_type().map_err(|e| e.to_string())?.is_file() {
            fs::remove_file(entry.path()).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn clean_all(dir: &Path, out: &Path) -> Result<(), String> {
    clean_temps(dir)?;
    clean_temps(&dir.join("lists"))?;
    clean_temps(out)
}

fn stage(path: &Path, data: &[u8], backup: bool) -> Result<PathBuf, String> {
    let parent = path.parent().ok_or("missing parent")?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    for n in 0..1000 {
        let suffix = if backup { "bak" } else { "tmp" };
        let tmp = parent.join(format!(".filters-{}-{n}.{suffix}", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(mut file) => {
                let result = file.write_all(data).and_then(|()| file.sync_all());
                if result.is_err() { let _ = fs::remove_file(&tmp); }
                return result.map(|()| tmp).map_err(|e| e.to_string());
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("cannot create temporary file".into())
}

fn write_group(files: &[(&Path, &[u8])]) -> Result<(), String> {
    let mut staged = Vec::new();
    let mut backups = Vec::new();
    let prepare = (|| {
        for (path, data) in files {
            staged.push(stage(path, data, false)?);
            let backup = match fs::read(path) {
                Ok(old) => Some(stage(path, &old, true)?),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(e.to_string()),
            };
            backups.push(backup);
        }
        Ok(())
    })();
    if let Err(error) = prepare {
        for path in staged.iter().chain(backups.iter().flatten()) { let _ = fs::remove_file(path); }
        return Err(error);
    }
    let mut failure = None;
    let mut preserve_backups = false;
    for (index, ((path, _), temp)) in files.iter().zip(&staged).enumerate() {
        if let Err(error) = fs::rename(temp, path) {
            let mut rollback_failed = false;
            for previous in (0..index).rev() {
                let result = match &backups[previous] {
                    Some(backup) => fs::rename(backup, files[previous].0),
                    None => fs::remove_file(files[previous].0),
                };
                if result.is_err() { rollback_failed = true; }
            }
            preserve_backups = rollback_failed;
            failure = Some(if rollback_failed { format!("{error}; rollback failed; backups retained") } else { error.to_string() });
            break;
        }
    }
    for path in &staged { let _ = fs::remove_file(path); }
    if !preserve_backups { for path in backups.iter().flatten() { let _ = fs::remove_file(path); } }
    failure.map_or(Ok(()), Err)
}

fn rule_line(line: &str) -> bool {
    let line = line.trim();
    !line.is_empty() && !line.starts_with('!') && !line.starts_with('[') && !line.starts_with("# ")
}

fn looks_like_list(text: &str) -> bool {
    if text.trim_start().starts_with('<') { return false; }
    let mut total = 0usize;
    let mut rules = 0usize;
    for line in text.lines().filter(|line| rule_line(line)) {
        total += 1;
        let line = line.trim();
        // Cosmetic and scriptlet rules (`##+js(set, a, b)`) carry spaces in their arguments.
        if (line.contains('#') || !line.chars().any(char::is_whitespace))
            && !line.starts_with('<')
            && (line.contains('.') || line.contains('/') || line.contains('*') || line.contains('#') || line.contains('^') || line.starts_with('|'))
            && parse_filter(line, true, ParseOptions::default()).is_ok() { rules += 1; }
    }
    rules > 0 && rules >= total.div_ceil(2)
}

pub fn update_all(dir: &Path, now_ms: u64) -> Result<Vec<SourceStatus>, String> {
    update_with(dir, now_ms, Duration::from_secs(20), false)
}

fn update_with(dir: &Path, now_ms: u64, timeout: Duration, loopback: bool) -> Result<Vec<SourceStatus>, String> {
    let _guard = OPERATION.lock().map_err(|_| "filter operation lock poisoned")?;
    clean_all(dir, &dir.join("compiled"))?;
    Ok(sources(dir)?.into_iter().map(|source| {
        let result = update_one(dir, &source, now_ms, timeout, loopback);
        SourceStatus { name: source.name, result }
    }).collect())
}

fn update_one(dir: &Path, source: &Source, now_ms: u64, timeout: Duration, loopback: bool) -> Result<String, String> {
    let list = dir.join("lists").join(format!("{}.txt", source.name));
    let meta_path = dir.join("lists").join(format!("{}.meta.json", source.name));
    let (mut meta, valid_meta): (Meta, bool) = match read_limited(&meta_path, SMALL_LIMIT) {
        Ok(text) => match serde_json::from_str(&text) { Ok(meta) => (meta, true), Err(_) => (Meta::default(), false) },
        Err(_) if !meta_path.exists() => (Meta::default(), false),
        Err(e) => return Err(e),
    };
    if valid_meta && !should_update(&meta, now_ms) { return Ok("not due".into()); }
    meta.last_attempt_ms = Some(now_ms);
    let attempt = serde_json::to_vec(&meta).map_err(|e| e.to_string())?;
    write_group(&[(&meta_path, &attempt)])?;
    let test_http = loopback && source.url.strip_prefix("http://127.0.0.1:").is_some_and(|s| s.split('/').next().is_some_and(|port| port.parse::<u16>().is_ok()));
    if !source.url.starts_with("https://") && !test_http { return Err("HTTPS required".into()); }
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(timeout)).max_redirects(3).http_status_as_error(false).https_only(!test_http).build().into();
    let mut request = agent.get(&source.url);
    if list.is_file() { if let Some(etag) = &meta.etag { request = request.header("If-None-Match", etag); } }
    let response = request.call().map_err(|e| e.to_string())?;
    let status = response.status().as_u16();
    let etag = response.headers().get("etag").map(|v| v.to_str().map(str::to_owned)).transpose().map_err(|e| e.to_string())?;
    let downloaded = match status {
        304 => { if !list.is_file() { return Err("304 without saved list".into()); } None }
        200 => {
            let mut bytes = Vec::new();
            response.into_body().into_reader().take(LIST_LIMIT + 1).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
            if bytes.len() as u64 > LIST_LIMIT { return Err("list too large".into()); }
            let text = std::str::from_utf8(&bytes).map_err(|e| e.to_string())?;
            if !looks_like_list(text) { return Err("not a filter list".into()); }
            Some(bytes)
        }
        _ => return Err(format!("HTTP {status}")),
    };
    let updated = Meta { etag: if status == 304 { etag.or(meta.etag) } else { etag }, fetched_ms: now_ms, last_attempt_ms: Some(now_ms) };
    let metadata = serde_json::to_vec(&updated).map_err(|e| e.to_string())?;
    if let Some(bytes) = downloaded { write_group(&[(&list, &bytes), (&meta_path, &metadata)])?; }
    else { write_group(&[(&meta_path, &metadata)])?; }
    Ok(if status == 304 { "unchanged" } else { "updated" }.into())
}

fn valid_host(host: &str) -> bool {
    // An IPv6 address in brackets, as a URL shows it.
    if let Some(inner) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        return !inner.is_empty() && inner.len() <= 45 && inner.bytes().all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.');
    }
    !host.is_empty() && host.len() <= 253 && host.split('.').all(|label| !label.is_empty() && label.len() <= 63 && !label.starts_with('-') && !label.ends_with('-') && label.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))
}

fn site_modes(dir: &Path) -> Result<(BTreeMap<String, String>, Vec<String>), String> {
    let text = optional_file(&dir.join("sites.json"), SMALL_LIMIT)?;
    if text.is_empty() { return Ok((BTreeMap::new(), Vec::new())); }
    let values: BTreeMap<String, Value> = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let mut modes = BTreeMap::new();
    let mut dropped = Vec::new();
    for (host, value) in values {
        let normalized = host.strip_suffix('.').unwrap_or(&host).to_ascii_lowercase();
        match value.as_str() {
            Some(mode) if valid_host(&normalized) && matches!(mode, "off" | "light" | "full") && !modes.contains_key(&normalized) => { modes.insert(normalized, mode.to_owned()); }
            _ => dropped.push(host),
        }
    }
    Ok((modes, dropped))
}

/// From `a.com,b.com#@#sel` lines in all the lists: for each selector, the sites where a generic
/// `##sel` must not hide (uBO drops the hide there). `convert` puts them in the hide rule's
/// `unless-domain`, since the exception line itself is skipped (see `is_cosmetic_exception`).
// shortcut: `~site`, `site.*` and site-less `#@#sel` exceptions, and `site##sel` hides, stay as
// before (WebKit has no way to say most of them). Add them if a real site breaks.
fn hide_exceptions<'a>(texts: impl IntoIterator<Item = &'a str>) -> HashMap<String, Vec<String>> {
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    for line in texts.into_iter().flat_map(str::lines).filter(|l| rule_line(l)) {
        let Some((sites, sel)) = line.trim().split_once("#@#") else { continue };
        if sites.is_empty() || sel.is_empty() || sel.starts_with("+js(") { continue; }
        let names = map.entry(sel.to_owned()).or_default();
        for site in sites.split(',').map(|s| s.trim().to_ascii_lowercase()).filter(|s| valid_host(s)) {
            let name = format!("*{site}");
            if !names.contains(&name) { names.push(name); }
        }
    }
    map.retain(|_, names| !names.is_empty());
    map
}

fn convert(text: &str, unhide: &HashMap<String, Vec<String>>, normal: &mut Vec<Value>, exceptions: &mut Vec<Value>) -> Result<usize, String> {
    let mut count = 0;
    for line in text.lines().filter(|line| rule_line(line)) {
        // Cosmetic exceptions (`site#@#sel`) come out of adblock-rust as a hide-everywhere-else
        // rule, which would hide `sel` on every site (redtube.com#@#svg hid all icons). Skip them.
        if is_cosmetic_exception(line) { continue; }
        let Ok(parsed) = parse_filter(line, true, ParseOptions::default()) else { continue };
        if matches!(&parsed, ParsedLine::Network(f) if f.is_badfilter()) { continue; }
        let Ok(rules) = CbRuleEquivalent::try_from(parsed) else { continue };
        // Host-only rules (`||ads.com^`) stay as they are: the fix on them made WebKit compile 13x slower.
        let pattern = line.split('$').next().unwrap_or("").trim_end_matches('|');
        let trailing_sep = pattern.ends_with('^') && pattern.trim_start_matches(['|', '@']).contains('/');
        let spared = line.trim().strip_prefix("##").and_then(|sel| unhide.get(sel));
        for mut rule in rules {
            fix_separators(&mut rule.trigger.url_filter, trailing_sep);
            if let (Some(sites), None) = (spared, &rule.trigger.if_domain) {
                rule.trigger.unless_domain.get_or_insert_with(Vec::new).extend(sites.iter().cloned());
            }
            let is_exception = rule.action.typ == CbType::IgnorePreviousRules;
            let value = serde_json::to_value(rule).map_err(|e| e.to_string())?;
            if is_exception { exceptions.push(value); } else { normal.push(value); }
            count += 1;
        }
    }
    Ok(count)
}

/// The saved list texts and custom rules, in source order. Does not write anything.
pub fn read_inputs(dir: &Path) -> Result<EngineInputs, String> {
    let mut inputs = EngineInputs { trusted: Vec::new(), lists: Vec::new(), custom: optional_file(&dir.join("custom.txt"), SMALL_LIMIT)?, dropped_sites: Vec::new(), modes: BTreeMap::new() };
    for source in sources(dir)? {
        let path = dir.join("lists").join(format!("{}.txt", source.name));
        match fs::metadata(&path) {
            Ok(_) => { inputs.lists.push(read_limited(&path, LIST_LIMIT)?); inputs.trusted.push(trusted_source(&source.url)); }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(inputs)
}

#[cfg(test)]
pub fn build(dir: &Path) -> Result<EngineInputs, String> {
    build_to(dir, &dir.join("compiled"))
}

pub fn build_to(dir: &Path, out: &Path) -> Result<EngineInputs, String> {
    let _guard = OPERATION.lock().map_err(|_| "filter operation lock poisoned")?;
    clean_all(dir, out)?;
    let mut inputs = read_inputs(dir)?;
    if inputs.lists.is_empty() { return Err("no saved lists".into()); }
    let (mut modes, dropped) = site_modes(dir)?;
    add_always_off(&mut modes);
    inputs.dropped_sites = dropped;
    inputs.modes = modes.clone();
    let (mut normal, mut exceptions) = (Vec::new(), Vec::new());
    #[allow(unused_mut)]
    let mut unhide = hide_exceptions(inputs.lists.iter().chain([&inputs.custom]).map(String::as_str));
    // Selftest "before" build (IRON_YT_CONTROL=old): hides as they were before 01/12/26.
    #[cfg(feature = "selftest")]
    if std::env::var("IRON_YT_CONTROL").is_ok_and(|v| v == "old") {
        unhide.clear();
    }
    for list in &inputs.lists {
        if convert(list, &unhide, &mut normal, &mut exceptions)? == 0 { return Err("list has no convertible rules".into()); }
    }
    convert(&inputs.custom, &unhide, &mut normal, &mut exceptions)?;
    normal.extend(exceptions);
    let mut light: Vec<Value> = normal.iter().filter(|r| r["action"]["type"] != "css-display-none").cloned().collect();
    // Full cannot ignore only cosmetic rules for one site. The caller attaches Light there.
    for (host, mode) in modes {
        let host = host.replace('.', "\\.").replace('[', "\\[").replace(']', "\\]");
        let rule = json!({"trigger": {"url-filter": ".*", "if-top-url": [format!("^https?://([^/]+\\.)?{host}/"), format!("^https?://([^/]+\\.)?{host}:")]}, "action": {"type": "ignore-previous-rules"}});
        if mode == "off" { light.push(rule.clone()); }
        if mode == "off" || mode == "light" { normal.push(rule); }
    }
    // WebKit rejects an empty list. This rule cannot match a web URL.
    if normal.is_empty() { normal.push(json!({"trigger":{"url-filter":"^iron-noop:"},"action":{"type":"ignore-previous-rules"}})); }
    if light.is_empty() { light.push(json!({"trigger":{"url-filter":"^iron-noop:"},"action":{"type":"ignore-previous-rules"}})); }
    let full = serde_json::to_vec(&normal).map_err(|e| e.to_string())?;
    let light = serde_json::to_vec(&light).map_err(|e| e.to_string())?;
    write_group(&[(&out.join("full.json"), &full), (&out.join("light.json"), &light)])?;
    Ok(inputs)
}

const MAX_SITES: usize = 5000;

/// First run: copy the bundled defaults (sources, empty custom rules, no site modes) into the
/// filters folder. Files that already exist are never touched.
pub fn seed(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir.join("lists")).map_err(|e| e.to_string())?;
    let defaults: [(&str, &str); 3] = [
        ("sources.json", include_str!("../../filters-default/sources.json")),
        ("custom.txt", include_str!("../../filters-default/custom.txt")),
        ("sites.json", include_str!("../../filters-default/sites.json")),
    ];
    for (name, text) in defaults {
        let path = dir.join(name);
        if !path.exists() { write_group(&[(&path, text.as_bytes())])?; }
    }
    Ok(())
}

/// Lowercase, no trailing dot. None if it is not a plain host name or address.
pub fn normalize_host(host: &str) -> Option<String> {
    let host = host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase();
    valid_host(&host).then_some(host)
}

/// Sites where Iron never blocks anything (Ali 03/12/26: Canvas quizzes). Covers subdomains.
const ALWAYS_OFF: [&str; 2] = ["instructure.com", "canvaslms.com"];

fn add_always_off(modes: &mut BTreeMap<String, String>) {
    for host in ALWAYS_OFF { modes.insert(host.into(), "off".into()); }
}

/// True when `host` is an always-off site or a subdomain of one.
pub fn always_off(host: &str) -> bool {
    ALWAYS_OFF.iter().any(|a| host == *a || host.strip_suffix(a).is_some_and(|p| p.ends_with('.')))
}

/// The saved site modes (invalid entries are skipped), plus the always-off sites.
pub fn read_modes(dir: &Path) -> Result<BTreeMap<String, String>, String> {
    let mut modes = site_modes(dir)?.0;
    add_always_off(&mut modes);
    Ok(modes)
}

/// The mode that decides for `host`. A mode set on a site also covers its subdomains (the
/// compiled rules match `host` and `*.host`), and a stricter entry wins: any `off` on the host
/// or a parent gives off, else any `light` gives light, else full (the default).
pub fn effective_mode(modes: &BTreeMap<String, String>, host: &str) -> &'static str {
    if always_off(host) { return "off"; }
    let (mut off, mut light) = (false, false);
    let mut rest = host;
    loop {
        match modes.get(rest).map(String::as_str) {
            Some("off") => off = true,
            Some("light") => light = true,
            _ => {}
        }
        match rest.split_once('.') { Some((_, parent)) => rest = parent, None => break }
    }
    if off { "off" } else if light { "light" } else { "full" }
}

/// Save one site's mode in sites.json (full removes the entry). The caller rebuilds the lists.
pub fn set_site(dir: &Path, host: &str, mode: &str) -> Result<(), String> {
    let host = normalize_host(host).ok_or("not a valid site name")?;
    if !matches!(mode, "off" | "light" | "full") { return Err("mode must be off, light or full".into()); }
    let _guard = OPERATION.lock().map_err(|_| "filter operation lock poisoned")?;
    let (mut modes, _) = site_modes(dir)?;
    if mode == "full" { modes.remove(&host); } else { modes.insert(host, mode.to_owned()); }
    if modes.len() > MAX_SITES { return Err("too many site settings".into()); }
    let data = serde_json::to_vec_pretty(&modes).map_err(|e| e.to_string())?;
    write_group(&[(&dir.join("sites.json"), &data)])
}

/// Move a good staged build (from `build_to` into `staged`) over the published one, both files
/// together. Call only after the lists compiled in WebKit.
pub fn publish(staged: &Path, compiled: &Path) -> Result<(), String> {
    let _guard = OPERATION.lock().map_err(|_| "filter operation lock poisoned")?;
    let full = fs::read(staged.join("full.json")).map_err(|e| e.to_string())?;
    let light = fs::read(staged.join("light.json")).map_err(|e| e.to_string())?;
    write_group(&[(&compiled.join("full.json"), &full), (&compiled.join("light.json"), &light), (&compiled.join("version"), CONVERT_VERSION.as_bytes())])
}

/// Bump when `convert` changes its output: start-up then rebuilds from the saved lists.
pub const CONVERT_VERSION: &str = "4";

/// True when the compiled lists were made by an older `convert`.
pub fn compiled_is_stale(compiled: &Path) -> bool {
    fs::read_to_string(compiled.join("version")).map_or(true, |v| v.trim() != CONVERT_VERSION)
}

// adblock-rust drops a trailing `^` and keeps a middle one as a literal `\^`, so
// `||google.com/log^` blocked google.com/logos/ (the doodle). WebKit has no `|`, so a trailing
// separator becomes "a separator and anything, or the end"; a middle one becomes a separator.
const SEP: &str = "[^-A-Za-z0-9_.%]";
fn fix_separators(filter: &mut String, trailing: bool) {
    if filter.contains("\\^") { *filter = filter.replace("\\^", SEP); }
    if trailing && !filter.ends_with('$') { filter.push_str(&format!("({SEP}.*)?$")); }
}

fn is_cosmetic_exception(line: &str) -> bool {
    ["#@#", "#@?#", "#@$#", "#@%#"].iter().any(|m| line.contains(m))
}

/// The saved sites.json text, to put back if a rebuild fails ("" if there is none).
pub fn sites_backup(dir: &Path) -> Result<String, String> {
    optional_file(&dir.join("sites.json"), SMALL_LIMIT)
}

pub fn sites_restore(dir: &Path, text: &str) -> Result<(), String> {
    let _guard = OPERATION.lock().map_err(|_| "filter operation lock poisoned")?;
    write_group(&[(&dir.join("sites.json"), text.as_bytes())])
}
