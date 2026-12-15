// Scriptlets and hide rules for Full sites. adblock-rust's engine reads the same lists as the
// network rules, plus uBlock Origin's scriptlets (resources/ubo-scriptlets.json, made by
// scripts/gen-scriptlets.sh). Given a frame's URL it returns the JavaScript that frame should run.
// YouTube frames also get Iron's own ad fallback (yt_ads.js). Nothing here is Mac-only, so the
// Windows build uses the same code.
use adblock::lists::{FilterSet, ParseOptions};
use adblock::resources::{PermissionMask, Resource};
use adblock::Engine;

const RESOURCES: &str = include_str!("../resources/ubo-scriptlets.json");
const YT_ADS: &str = include_str!("yt_ads.js");

/// Hosts whose frames get Iron's YouTube ad fallback: youtube.com and its subdomains (www, m,
/// music) and the no-cookie embed host.
fn is_youtube(url: &str) -> bool {
    let Ok(u) = tauri::Url::parse(url) else { return false };
    if u.scheme() != "https" {
        return false;
    }
    let Some(h) = u.host_str().map(str::to_ascii_lowercase) else { return false };
    ["youtube.com", "youtube-nocookie.com"].iter().any(|d| h == *d || h.ends_with(&format!(".{d}")))
}

/// Build the engine from list texts. Lists marked `trusted` (fetched from uBlock Origin's own list
/// site, see filters::trusted_source) may use the trusted scriptlets. Everything else may not. Slow with real
/// lists (about a second), so call it off the main thread.
pub fn build_engine(trusted: &[bool], lists: &[String], custom: &str) -> Result<Engine, String> {
    let mut set = FilterSet::new(false);
    for (&trusted, text) in trusted.iter().zip(lists) {
        let permissions = PermissionMask::from_bits(u8::from(trusted));
        set.add_filter_list(text.clone(), ParseOptions { permissions, ..Default::default() });
    }
    set.add_filter_list(custom.to_string(), ParseOptions::default());
    let mut engine = Engine::new_with_filter_set(set);
    #[allow(unused_mut)]
    let mut resources: Vec<Resource> = serde_json::from_str(RESOURCES).map_err(|e| format!("bad scriptlet resources: {e}"))?;
    // Selftest negative control (IRON_YT_CONTROL=nodetext, or old): the resources as they were before 01/12/26.
    #[cfg(feature = "selftest")]
    if std::env::var("IRON_YT_CONTROL").is_ok_and(|v| v == "nodetext" || v == "old") {
        resources.retain(|r| !matches!(r.name.as_str(), "remove-node-text.js" | "trusted-replace-node-text.js"));
    }
    engine.use_resources(resources);
    Ok(engine)
}

// A JavaScript string literal (JSON, plus the two line separators JSON allows but old parsers do not).
fn js_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into()).replace('\u{2028}', "\\u2028").replace('\u{2029}', "\\u2029")
}

/// What a frame gets: the code, and what is in it (for the rule log, rulelog.rs).
pub struct Frame {
    pub js: String,
    pub hides: usize,
    pub scriptlets: bool,
}

/// The code a frame at `url` runs at document start: a style element with the hide rules, then the
/// scriptlets. None if the lists have nothing for this URL. Procedural rules (`:has-text()` and
/// friends) are not applied yet.
pub fn frame_js(engine: &Engine, url: &str) -> Option<Frame> {
    let r = engine.url_cosmetic_resources(url);
    let mut selectors: Vec<&String> = r.hide_selectors.iter().collect();
    selectors.sort();
    let youtube = is_youtube(url);
    if selectors.is_empty() && r.injected_script.is_empty() && !youtube {
        return None;
    }
    let css = selectors.iter().map(|s| format!("{s} {{ display: none !important; }}")).collect::<Vec<_>>().join("\n");
    let style = if css.is_empty() {
        String::new()
    } else {
        format!(
            "try {{ var css = {}; var add = function () {{ var h = document.head || document.documentElement; if (!h) return false; var s = document.createElement('style'); s.id = 'iron-hide'; s.textContent = css; h.appendChild(s); return true; }}; if (!add()) {{ var mo = new MutationObserver(function () {{ if (add()) mo.disconnect(); }}); mo.observe(document, {{ childList: true, subtree: true }}); }} }} catch (e) {{}}\n",
            js_str(&css)
        )
    };
    // uBO's scriptlets read `scriptletGlobals`, which uBO's own wrapper declares. The resources do not.
    let mut js = format!("{style}var scriptletGlobals = {{}};\n{}", r.injected_script);
    if youtube {
        // Its own try block, so an error in a scriptlet above cannot stop it, and the other way round.
        js.push_str("\ntry {\n");
        js.push_str(YT_ADS);
        js.push_str("\n} catch (e) {}\n");
    }
    Some(Frame { js, hides: selectors.len(), scriptlets: !r.injected_script.is_empty() || youtube })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn engine(list: &str) -> Engine {
        build_engine(&[true], &[list.into()], "").unwrap()
    }

    #[test]
    fn resources_load_and_cover_the_scriptlets_we_need() {
        let r: Vec<Resource> = serde_json::from_str(RESOURCES).unwrap();
        assert!(r.len() > 100);
        for name in ["set-constant.js", "json-prune.js"] {
            assert!(r.iter().any(|x| x.name == name), "{name}");
        }
    }

    #[test]
    fn hide_css_and_scriptlet_by_host() {
        let e = engine("example.com##.advert\nexample.com##+js(set-constant, adsOn, false)\n127.0.0.1##.box\n127.0.0.1##+js(set-constant, ironA, true)\n");
        let js = frame_js(&e, "https://www.example.com/page").unwrap().js;
        assert!(js.contains(".advert { display: none !important; }"), "{js}");
        assert!(js.contains("adsOn"));
        let js = frame_js(&e, "http://127.0.0.1:8080/x").unwrap().js;
        assert!(js.contains(".box { display: none") && js.contains("ironA"), "{js}");
        assert!(frame_js(&e, "https://other.org/").is_none());
        assert!(js.contains("var scriptletGlobals = {};"));
        assert!(frame_js(&e, "http://localhost:8080/").is_none());
    }

    #[test]
    fn node_text_scriptlets_reach_the_page() {
        // The shape of uBO's YouTube rules (quick-fixes, 01/12/26): escaped commas and quotes in a
        // replacement, named options, and a quoted argument with a comma inside.
        let list = "example.com##+js(rpnt, script, /(\\(function serverContract\\(\\))/, (()=>{var a=[\"x\"\\,\"y\"]})();$1, sedCount, 1, condition, serverContract)\nexample.com##+js(rmnt, script, 'window,\"fetch\"')\n";
        let js = frame_js(&engine(list), "https://example.com/").unwrap().js;
        assert!(js.contains("function replaceNodeTextFn("), "{js}");
        assert!(js.contains(r#"(()=>{var a=[\"x\",\"y\"]})();$1"#), "{js}");
        assert!(js.contains(r#"window,\"fetch\""#), "{js}");
        assert!(js.contains("\nreplaceNodeText(\"script\"") && js.contains("\nremoveNodeText(\"script\""), "{js}");
        // rpnt needs trust; rmnt does not.
        let plain = build_engine(&[false], &[list.into()], "").unwrap();
        let js = frame_js(&plain, "https://example.com/").unwrap().js;
        assert!(!js.contains("\nreplaceNodeText(") && js.contains("\nremoveNodeText("), "{js}");
    }

    #[test]
    fn youtube_frames_get_the_ad_fallback() {
        let e = engine("example.com##.advert\n");
        for yes in ["https://www.youtube.com/watch?v=x", "https://m.youtube.com/", "https://music.youtube.com/watch?v=x", "https://www.youtube-nocookie.com/embed/x", "https://youtube.com/"] {
            let f = frame_js(&e, yes).unwrap_or_else(|| panic!("{yes}"));
            assert!(f.js.contains("__ironYtAds") && f.scriptlets, "{yes}");
        }
        for no in ["https://example.com/", "https://notyoutube.com/watch", "https://youtube.com.evil.org/", "http://www.youtube.com/watch?v=x", "junk"] {
            assert!(frame_js(&e, no).is_none_or(|f| !f.js.contains("__ironYtAds")), "{no}");
        }
    }

    #[test]
    fn scriptlets_have_the_dom_bypass_fixes_of_14_12_26() {
        // uBO 12-13/12/26: trusted-prevent-dom-bypass also covers frames nested in the inserted
        // node (an element or a DocumentFragment), and walks each targetProp from the windows.
        let r: Vec<Resource> = serde_json::from_str(RESOURCES).unwrap();
        let f = r.iter().find(|x| x.name == "trusted-prevent-dom-bypass.js").unwrap();
        let src = String::from_utf8(base64_decode(&f.content)).unwrap();
        assert!(src.contains("DocumentFragment") && src.contains("iframe,frame,object"), "{src}");
    }

    fn base64_decode(s: &str) -> Vec<u8> {
        let val = |c: u8| match c { b'A'..=b'Z' => c - b'A', b'a'..=b'z' => c - b'a' + 26, b'0'..=b'9' => c - b'0' + 52, b'+' => 62, b'/' => 63, _ => 0 };
        let b: Vec<u8> = s.bytes().filter(|c| *c != b'=' && !c.is_ascii_whitespace()).collect();
        let mut out = vec![];
        for ch in b.chunks(4) {
            let n = ch.iter().enumerate().fold(0u32, |a, (i, c)| a | (u32::from(val(*c)) << (18 - 6 * i)));
            out.extend_from_slice(&n.to_be_bytes()[1..ch.len()]);
        }
        out
    }

    #[test]
    fn trusted_scriptlets_need_an_ubo_list() {
        let rule = "example.com##+js(trusted-set-constant, flag, true)\n";
        let trusted = build_engine(&[true], &[rule.into()], "").unwrap();
        let plain = build_engine(&[false], &[rule.into()], "").unwrap();
        assert!(frame_js(&trusted, "https://example.com/").is_some());
        assert!(frame_js(&plain, "https://example.com/").is_none());
        let custom = build_engine(&[], &[], rule).unwrap();
        assert!(frame_js(&custom, "https://example.com/").is_none());
    }
}
