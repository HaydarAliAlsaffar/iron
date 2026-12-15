// Builds out/youtube-inject.js from uBO and EasyList filters using adblock-rust.
// Lists and resources are untrusted text: they are only parsed by the engine, never run here.
use adblock::lists::{FilterSet, ParseOptions};
use adblock::resources::{PermissionMask, Resource};
use adblock::Engine;
use std::path::{Path, PathBuf};
use std::process::Command;

const URL: &str = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
// brave/adblock-resources only holds Brave's own scriptlets (no set-constant, json-prune, ...),
// so the uBO scriptlets come from uBO itself, pinned to uBO master of 14/12/26 (1.77.4 plus later scriptlet fixes).
const UBO_RAW: &str = "https://raw.githubusercontent.com/gorhill/uBlock/7985217429bf342630c118c41bd30d40f79b67e9/src/js";
const UBO_FILES: [&str; 35] = [
    "urlskip.js", "arglist-parser.js", "jsonpath.js",
    "resources/abort-current-script.js", "resources/attribute.js", "resources/base.js", "resources/cookie.js",
    "resources/create-html.js", "resources/href-sanitizer.js", "resources/json-edit.js", "resources/json-prune.js",
    "resources/localstorage.js", "resources/noeval.js", "resources/object-prune.js", "resources/parse-replace.js",
    "resources/prevent-addeventlistener.js", "resources/prevent-bab.js", "resources/prevent-clipboard-write.js",
    "resources/prevent-dialog.js", "resources/prevent-fetch.js", "resources/prevent-innerHTML.js",
    "resources/prevent-navigation.js", "resources/prevent-settimeout.js", "resources/prevent-xhr.js",
    "resources/proxy-apply.js", "resources/replace-argument.js", "resources/run-at.js", "resources/safe-self.js",
    "resources/scriptlets.js", "resources/set-constant.js", "resources/shared.js", "resources/spoof-css.js",
    "resources/stack-trace.js", "resources/utils.js", "resources/vod.js",
];
const LISTS: [(&str, &str); 4] = [
    ("ubo-filters.txt", "https://ublockorigin.github.io/uAssets/filters/filters.txt"),
    ("ubo-quick-fixes.txt", "https://ublockorigin.github.io/uAssets/filters/quick-fixes.txt"),
    ("ubo-unbreak.txt", "https://ublockorigin.github.io/uAssets/filters/unbreak.txt"),
    ("easylist.txt", "https://easylist.to/easylist/easylist.txt"),
];

// Download with curl (no shell, fixed args). Skips files that already exist.
fn fetch(dir: &Path, name: &str, url: &str) -> Result<PathBuf, String> {
    let path = dir.join(name);
    if path.exists() {
        return Ok(path);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = dir.join(format!("{name}.part"));
    let ok = Command::new("curl")
        .args(["-fsSL", "--proto", "=https", "--max-filesize", "52428800", "-o"])
        .arg(&tmp)
        .arg(url)
        .status()
        .map_err(|e| e.to_string())?
        .success();
    if !ok {
        return Err(format!("download failed: {url}"));
    }
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
    Ok(path)
}

// Convert uBO's scriptlet modules to adblock-rust resources. The uBO JS is third-party code, so
// node runs it with --permission: read-only access to the source folder, no write, net or spawn.
fn load_scriptlets(lists: &Path, tools: &Path) -> Result<Vec<Resource>, String> {
    let src = lists.join("ubo-src");
    for f in UBO_FILES {
        fetch(&src, f, &format!("{UBO_RAW}/{f}"))?;
    }
    let script = tools.join("convert-scriptlets.mjs");
    let out = Command::new("node")
        .arg("--permission")
        .arg(format!("--allow-fs-read={}", src.display()))
        .arg(format!("--allow-fs-read={}", script.display()))
        .arg(&script)
        .arg(&src)
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!("node failed: {}", String::from_utf8_lossy(&out.stderr)));
    }
    serde_json::from_slice(&out.stdout).map_err(|e| format!("bad resources json: {e}"))
}

// JS string literal safe to paste into a script (JSON escaping, plus the line separators JSON allows).
fn js_str(s: &str) -> String {
    serde_json::to_string(s).unwrap().replace('\u{2028}', "\\u2028").replace('\u{2029}', "\\u2029")
}

fn main() -> Result<(), String> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").canonicalize().map_err(|e| e.to_string())?;
    let (lists, out) = (root.join("lists"), root.join("out"));
    std::fs::create_dir_all(&lists).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;

    let mut set = FilterSet::new(false);
    for (name, url) in LISTS {
        let text = std::fs::read_to_string(fetch(&lists, name, url)?).map_err(|e| e.to_string())?;
        // Rough count: lines that are not comments, headers or blank.
        let n = text.lines().filter(|l| !l.is_empty() && !l.starts_with('!') && !l.starts_with('[')).count();
        println!("list {name}: {n} rule lines");
        // uBO's own lists may use trusted scriptlets (bit 0). EasyList gets no extra permission.
        let permissions = PermissionMask::from_bits(u8::from(name.starts_with("ubo-")));
        set.add_filter_list(text, ParseOptions { permissions, ..Default::default() });
    }
    let mut engine = Engine::new_with_filter_set(set);

    let resources = load_scriptlets(&lists, &root.join("tools"))?;
    println!("scriptlet resources: {}", resources.len());
    engine.use_resources(resources);

    let r = engine.url_cosmetic_resources(URL);
    // Each scriptlet call is wrapped as "try { ... } catch ( e ) { }" by the engine.
    let scriptlets = r.injected_script.matches("} catch ( e ) { }").count();
    let mut sels: Vec<&String> = r.hide_selectors.iter().collect();
    sels.sort();
    let css = sels.iter().map(|s| format!("{s} {{ display: none !important; }}")).collect::<Vec<_>>().join("\n");
    println!("scriptlets: {scriptlets}");
    println!("hide selectors: {}", sels.len());
    println!("procedural/action filters (not applied in this spike): {}", r.procedural_actions.len());

    let js = format!(
        r#"// Generated by yt-gen for {URL}. Do not edit.
(function () {{
  var info = {{ scriptlets: {scriptlets}, selectors: {sel_n} }};
  try {{ window.__spikeAdblock = info; }} catch (e) {{}}
  // 1. Hide selectors: add the <style> as soon as there is a place to put it.
  try {{
    var css = {css};
    var addStyle = function () {{
      var host = document.head || document.documentElement;
      if (!host) return false;
      var s = document.createElement('style');
      s.textContent = css;
      host.appendChild(s);
      return true;
    }};
    if (!addStyle()) {{
      var mo = new MutationObserver(function () {{ if (addStyle()) mo.disconnect(); }});
      mo.observe(document, {{ childList: true, subtree: true }});
    }}
  }} catch (e) {{ info.styleError = String(e); }}
  // 2. Scriptlets: init scripts run in the page's main world at document start.
  try {{
{script}
  }} catch (e) {{ info.scriptletError = String(e); }}
}})();
"#,
        sel_n = sels.len(),
        css = js_str(&css),
        script = r.injected_script,
    );
    let file = out.join("youtube-inject.js");
    std::fs::write(&file, &js).map_err(|e| e.to_string())?;
    println!("wrote {} ({} bytes)", file.canonicalize().unwrap_or(file).display(), js.len());
    if scriptlets == 0 || sels.is_empty() {
        return Err("expected scriptlets > 0 and selectors > 0".into());
    }
    Ok(())
}
