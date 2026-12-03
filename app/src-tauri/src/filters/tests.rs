use super::*;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

static NEXT: AtomicUsize = AtomicUsize::new(0);

fn dir() -> PathBuf {
    let path = std::env::temp_dir().join(format!("iron-filter-test-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    fs::create_dir_all(path.join("lists")).unwrap();
    fs::write(path.join("lists/test.txt"), "||old.example^\n").unwrap();
    path
}

fn server(response: Vec<u8>, delay: Duration) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = [0; 4096];
        let _ = stream.read(&mut request);
        std::thread::sleep(delay);
        let _ = stream.write_all(&response);
    });
    format!("http://{addr}/list")
}

fn run_response(status: &str, body: &[u8], delay: Duration, timeout: Duration) -> (PathBuf, Result<String, String>) {
    let dir = dir();
    let mut response = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nETag: \"new\"\r\nConnection: close\r\n\r\n", body.len()).into_bytes();
    response.extend_from_slice(body);
    let url = server(response, delay);
    fs::write(dir.join("sources.json"), serde_json::to_vec(&json!([{"name":"test","url":url}])).unwrap()).unwrap();
    let result = update_with(&dir, HOUR, timeout, true).unwrap().remove(0).result;
    (dir, result)
}

#[test]
fn updates_and_failures_keep_last_good() {
    for (status, body, success, expected) in [
        ("304 Not Modified", "", true, "||old.example^\n"),
        ("200 OK", "||new.example^\n", true, "||new.example^\n"),
        ("500 Error", "", false, "||old.example^\n"),
        ("200 OK", "", false, "||old.example^\n"),
        ("200 OK", "! only comments\n", false, "||old.example^\n"),
        ("200 OK", "<html><body>example.com</body></html>", false, "||old.example^\n"),
        ("200 OK", "This is not a filter list.\nAnother sentence.\n||ads.example^\n", false, "||old.example^\n"),
    ] {
        let (dir, result) = run_response(status, body.as_bytes(), Duration::ZERO, Duration::from_secs(2));
        assert_eq!(result.is_ok(), success, "{result:?}");
        assert_eq!(fs::read_to_string(dir.join("lists/test.txt")).unwrap(), expected);
        fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn not_modified_sends_saved_etag_and_keeps_list() {
    let dir = dir();
    fs::write(dir.join("lists/test.meta.json"), r#"{"etag":"\"saved\"","fetched_ms":0}"#).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/list", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = Vec::new();
        let mut byte = [0; 1];
        while !request.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).unwrap();
            request.push(byte[0]);
        }
        stream.write_all(b"HTTP/1.1 304 Not Modified\r\nConnection: close\r\n\r\n").unwrap();
        String::from_utf8(request).unwrap()
    });
    fs::write(dir.join("sources.json"), serde_json::to_vec(&json!([{"name":"test","url":url}])).unwrap()).unwrap();
    assert!(update_with(&dir, HOUR, Duration::from_secs(2), true).unwrap()[0].result.is_ok());
    let request = server.join().unwrap().to_ascii_lowercase();
    assert!(request.lines().any(|line| line == "if-none-match: \"saved\""));
    assert_eq!(fs::read_to_string(dir.join("lists/test.txt")).unwrap(), "||old.example^\n");
    let meta: Meta = serde_json::from_str(&fs::read_to_string(dir.join("lists/test.meta.json")).unwrap()).unwrap();
    assert_eq!(meta.etag.as_deref(), Some("\"saved\""));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn staging_failure_keeps_existing_files() {
    let dir = dir();
    let first = dir.join("first");
    let second = dir.join("blocker/second");
    fs::write(&first, "old").unwrap();
    fs::write(dir.join("blocker"), "not a directory").unwrap();
    assert!(write_group(&[(&first, b"new"), (&second, b"new")]).is_err());
    assert_eq!(fs::read_to_string(first).unwrap(), "old");
    assert!(!fs::read_dir(&dir).unwrap().any(|e| e.unwrap().file_name().to_string_lossy().starts_with(".filters-")));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn oversized_and_slow_responses_keep_last_good() {
    let big = vec![b'x'; LIST_LIMIT as usize + 1];
    let (dir, result) = run_response("200 OK", &big, Duration::ZERO, Duration::from_secs(5));
    assert!(result.is_err());
    assert_eq!(fs::read_to_string(dir.join("lists/test.txt")).unwrap(), "||old.example^\n");
    fs::remove_dir_all(dir).unwrap();
    let start = Instant::now();
    let (dir, result) = run_response("200 OK", b"||new.example^", Duration::from_secs(3), Duration::from_millis(50));
    assert!(result.is_err());
    // The server answers at 3 s; finishing well before that proves the 50 ms timeout fired, with room for a busy machine.
    assert!(start.elapsed() < Duration::from_millis(1500));
    assert_eq!(fs::read_to_string(dir.join("lists/test.txt")).unwrap(), "||old.example^\n");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn refuses_http_and_updates_hourly() {
    let dir = dir();
    fs::write(dir.join("sources.json"), r#"[{"name":"test","url":"http://example.com/list"}]"#).unwrap();
    assert!(update_with(&dir, HOUR, Duration::from_secs(1), true).unwrap()[0].result.is_err());
    assert!(!should_update(&Meta { etag: None, fetched_ms: 100, last_attempt_ms: None }, HOUR));
    assert!(should_update(&Meta { etag: None, fetched_ms: 100, last_attempt_ms: None }, HOUR + 100));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn compiles_modes_and_preserves_outputs_on_failure() {
    let dir = dir();
    fs::write(dir.join("sources.json"), r#"[{"name":"test","url":"https://example.com/list"}]"#).unwrap();
    fs::write(dir.join("lists/test.txt"), include_str!("../../tests-fixtures/filters/rules.txt")).unwrap();
    fs::write(dir.join("sites.json"), r#"{"Off.Example.":"off","light.example":"light","BAD/path":"off"}"#).unwrap();
    let result = build(&dir).unwrap();
    assert_eq!(result.dropped_sites, vec!["BAD/path"]);
    let full = fs::read(dir.join("compiled/full.json")).unwrap();
    let light = fs::read(dir.join("compiled/light.json")).unwrap();
    let f: Vec<Value> = serde_json::from_slice(&full).unwrap();
    let l: Vec<Value> = serde_json::from_slice(&light).unwrap();
    assert!(f.iter().any(|r| r["action"]["type"] == "css-display-none"));
    assert!(!l.iter().any(|r| r["action"]["type"] == "css-display-none"));
    assert_eq!(f.iter().filter(|r| r["trigger"].get("if-top-url").is_some()).count(), 2 + ALWAYS_OFF.len());
    assert_eq!(l.iter().filter(|r| r["trigger"].get("if-top-url").is_some()).count(), 1 + ALWAYS_OFF.len());
    for r in f.iter().chain(l.iter()) {
        if let Some(urls) = r["trigger"]["if-top-url"].as_array() {
            assert_eq!(urls.len(), 2);
            for url in urls {
                let pattern = url.as_str().unwrap();
                assert!(!pattern.contains(['|', '{']));
                assert!(!pattern.contains("(?"));
                assert!(pattern.ends_with('/') || pattern.ends_with(':'));
            }
        }
    }
    assert!(String::from_utf8(full.clone()).unwrap().contains("off\\\\.example"));
    fs::write(dir.join("lists/test.txt"), "! no rules\n").unwrap();
    assert!(build(&dir).is_err());
    assert_eq!(fs::read(dir.join("compiled/full.json")).unwrap(), full);
    assert_eq!(fs::read(dir.join("compiled/light.json")).unwrap(), light);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn missing_lists_noop_and_output_directory() {
    let dir = dir();
    let out = dir.join("other-output");
    fs::write(dir.join("sources.json"), r#"[{"name":"test","url":"https://example.com"},{"name":"missing","url":"https://example.com"}]"#).unwrap();
    fs::write(dir.join("lists/test.txt"), "example.com##.ad\n").unwrap();
    let result = build_to(&dir, &out).unwrap();
    assert_eq!(result.lists.len(), 1);
    let light: Vec<Value> = serde_json::from_slice(&fs::read(out.join("light.json")).unwrap()).unwrap();
    // No cosmetic rules and no user sites: only the always-off Canvas rules are left.
    assert_eq!(light.len(), ALWAYS_OFF.len());
    fs::remove_file(dir.join("lists/test.txt")).unwrap();
    assert!(build_to(&dir, &out).is_err());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn names_and_retry_times_are_validated() {
    for name in ["CON", "nul", "Aux", "prn", "COM1", "com9", "Lpt3", "lpt9"] { assert!(!safe_name(name)); }
    for name in ["con1", "com0", "com10", "list"] { assert!(safe_name(name)); }
    let dir = dir();
    fs::write(dir.join("sources.json"), r#"[{"name":"Easy","url":"https://example.com"},{"name":"easy","url":"https://example.com"}]"#).unwrap();
    assert!(sources(&dir).is_err());
    let meta = Meta { etag: None, fetched_ms: 1, last_attempt_ms: Some(HOUR) };
    assert!(!should_update(&meta, HOUR + 1));
    assert!(should_update(&meta, HOUR * 2));
    assert!(should_update(&Meta { fetched_ms: HOUR * 3, last_attempt_ms: None, etag: None }, HOUR));
    assert!(!should_update(&Meta { fetched_ms: HOUR * 3, last_attempt_ms: Some(HOUR), etag: None }, HOUR + 1));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn stale_temps_are_removed() {
    let dir = dir();
    fs::create_dir_all(dir.join("compiled")).unwrap();
    fs::write(dir.join("sources.json"), "[]").unwrap();
    for sub in ["", "lists", "compiled"] { fs::write(dir.join(sub).join(".filters-stale.tmp"), "x").unwrap(); }
    update_with(&dir, HOUR, Duration::from_secs(1), false).unwrap();
    for sub in ["", "lists", "compiled"] { assert!(!dir.join(sub).join(".filters-stale.tmp").exists()); }
    fs::write(dir.join("compiled/.filters-stale.tmp"), "x").unwrap();
    assert!(build(&dir).is_err());
    assert!(!dir.join("compiled/.filters-stale.tmp").exists());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn missing_list_omits_etag_and_invalid_metadata_is_replaced() {
    for bad_meta in [false, true] {
        let dir = dir();
        fs::remove_file(dir.join("lists/test.txt")).unwrap();
        fs::write(dir.join("lists/test.meta.json"), if bad_meta { "{bad" } else { r#"{"etag":"\"saved\"","fetched_ms":0}"# }).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/list", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut bytes = Vec::new();
            let mut byte = [0; 1];
            while !bytes.ends_with(b"\r\n\r\n") { stream.read_exact(&mut byte).unwrap(); bytes.push(byte[0]); }
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 15\r\nConnection: close\r\n\r\n||new.example^\n").unwrap();
            String::from_utf8(bytes).unwrap()
        });
        fs::write(dir.join("sources.json"), serde_json::to_vec(&json!([{"name":"test","url":url}])).unwrap()).unwrap();
        assert!(update_with(&dir, HOUR, Duration::from_secs(2), true).unwrap()[0].result.is_ok());
        assert!(!server.join().unwrap().to_ascii_lowercase().contains("if-none-match"));
        fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn slow_drip_times_out_and_records_attempt() {
    let dir = dir();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/list", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = [0; 4096];
        let _ = stream.read(&mut request);
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 15\r\nConnection: close\r\n\r\n");
        for byte in b"||new.example^\n" {
            if stream.write_all(&[*byte]).is_err() { break; }
            std::thread::sleep(Duration::from_millis(100));
        }
    });
    fs::write(dir.join("sources.json"), serde_json::to_vec(&json!([{"name":"test","url":url}])).unwrap()).unwrap();
    let start = Instant::now();
    assert!(update_with(&dir, HOUR, Duration::from_millis(250), true).unwrap()[0].result.is_err());
    assert!(start.elapsed() < Duration::from_secs(1));
    assert_eq!(fs::read_to_string(dir.join("lists/test.txt")).unwrap(), "||old.example^\n");
    let meta: Meta = serde_json::from_str(&fs::read_to_string(dir.join("lists/test.meta.json")).unwrap()).unwrap();
    assert_eq!(meta.last_attempt_ms, Some(HOUR));
    assert!(!should_update(&meta, HOUR + 1));
    fs::remove_dir_all(dir).unwrap();
}

// Writes real compiled output for WebKit's compiler (run by hand: IRON_WEBKIT_OUT=dir cargo test -- --ignored webkit_export).
#[test]
#[ignore]
fn webkit_export() {
    let Ok(target) = std::env::var("IRON_WEBKIT_OUT") else { return };
    let target = PathBuf::from(target);
    for (i, (rules, sites)) in [
        (include_str!("../../tests-fixtures/filters/rules.txt"), r#"{"off.example":"off","light.example":"light"}"#),
        ("example.com##.ad\n", r#"{"off.example":"off"}"#),
    ]
    .iter()
    .enumerate()
    {
        let dir = dir();
        fs::write(dir.join("sources.json"), r#"[{"name":"test","url":"https://example.com/list"}]"#).unwrap();
        fs::write(dir.join("lists/test.txt"), rules).unwrap();
        fs::write(dir.join("sites.json"), sites).unwrap();
        let out = dir.join("out");
        build_to(&dir, &out).unwrap();
        for name in ["full", "light"] {
            fs::create_dir_all(&target).unwrap();
            fs::copy(out.join(format!("{name}.json")), target.join(format!("rules-{}.json", i * 2 + if name == "full" { 1 } else { 2 }))).unwrap();
        }
    }
}

#[test]
fn effective_mode_is_the_strictest_of_the_site_and_its_parents() {
    let modes: BTreeMap<String, String> = [("example.com", "light"), ("off.example.com", "off"), ("other.org", "full")].iter().map(|(h, m)| (h.to_string(), m.to_string())).collect();
    assert_eq!(effective_mode(&modes, "example.com"), "light");
    assert_eq!(effective_mode(&modes, "www.example.com"), "light");
    assert_eq!(effective_mode(&modes, "a.off.example.com"), "off");
    assert_eq!(effective_mode(&modes, "off.example.com"), "off");
    assert_eq!(effective_mode(&modes, "badexample.com"), "full");
    assert_eq!(effective_mode(&modes, "other.org"), "full");
    assert_eq!(effective_mode(&modes, "com"), "full");
    assert_eq!(effective_mode(&BTreeMap::new(), "127.0.0.1"), "full");
}

#[test]
fn canvas_hosts_are_always_off() {
    let none = BTreeMap::new();
    for h in ["instructure.com", "utsa.instructure.com", "quiz-lti-iad-prod.instructure.com", "canvaslms.com"] { assert_eq!(effective_mode(&none, h), "off", "{h}"); }
    for h in ["notinstructure.com", "instructure.com.evil.test", "xcanvaslms.com"] { assert_eq!(effective_mode(&none, h), "full", "{h}"); }
    let full: BTreeMap<String, String> = [("utsa.instructure.com".to_string(), "full".to_string())].into();
    assert_eq!(effective_mode(&full, "utsa.instructure.com"), "off");
}

#[test]
fn seed_set_site_and_host_checks() {
    let dir = std::env::temp_dir().join(format!("iron-filter-seed-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    seed(&dir).unwrap();
    let names: Vec<String> = sources(&dir).unwrap().into_iter().map(|s| s.name).collect();
    assert_eq!(names, ["easylist", "easyprivacy", "ubo-filters", "ubo-quick-fixes", "ubo-unbreak", "ubo-badware", "ubo-privacy", "peter-lowe"]);
    assert!(sources(&dir).unwrap().iter().all(|s| s.url.starts_with("https://")));
    assert_eq!(fs::read_to_string(dir.join("custom.txt")).unwrap(), "");
    // Seeding again never overwrites what the user changed.
    fs::write(dir.join("custom.txt"), "example.com##.x\n").unwrap();
    seed(&dir).unwrap();
    assert_eq!(fs::read_to_string(dir.join("custom.txt")).unwrap(), "example.com##.x\n");

    set_site(&dir, "Example.COM.", "light").unwrap();
    set_site(&dir, "off.example.com", "off").unwrap();
    assert_eq!(read_modes(&dir).unwrap().len(), 2 + ALWAYS_OFF.len());
    assert_eq!(effective_mode(&read_modes(&dir).unwrap(), "example.com"), "light");
    set_site(&dir, "example.com", "full").unwrap();
    assert!(read_modes(&dir).unwrap().contains_key("off.example.com") && !read_modes(&dir).unwrap().contains_key("example.com"));
    for bad in ["", "a/b", "exa mple.com", "-a.com", "a..com", "http://a.com", &"a".repeat(300), "a.com:80", "ex\u{e4}mple.com"] {
        assert!(set_site(&dir, bad, "off").is_err(), "{bad}");
    }
    set_site(&dir, "[::1]", "off").unwrap();
    assert!(String::from_utf8(fs::read(dir.join("sites.json")).unwrap()).unwrap().contains("[::1]"));
    for bad in ["[]", "[zz]", "[::1", "::1]", "[::1]x"] {
        assert!(set_site(&dir, bad, "off").is_err(), "{bad}");
    }
    set_site(&dir, "[::1]", "full").unwrap();
    assert!(set_site(&dir, "example.com", "FULL").is_err());
    assert!(set_site(&dir, "example.com", "").is_err());
    assert_eq!(read_modes(&dir).unwrap().len(), 1 + ALWAYS_OFF.len());
    // The compiled rule escapes the brackets.
    fs::write(dir.join("sources.json"), r#"[{"name":"test","url":"https://example.com/list"}]"#).unwrap();
    fs::write(dir.join("lists/test.txt"), "||ads.example^\n").unwrap();
    set_site(&dir, "[::1]", "off").unwrap();
    build(&dir).unwrap();
    assert!(fs::read_to_string(dir.join("compiled/full.json")).unwrap().contains(r"\\[::1\\]"));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn only_uassets_addresses_are_trusted() {
    for yes in ["https://ublockorigin.github.io/uAssets/filters/filters.txt", "https://raw.githubusercontent.com/uBlockOrigin/uAssets/master/filters/x.txt"] {
        assert!(trusted_source(yes), "{yes}");
    }
    for no in [
        "http://ublockorigin.github.io/uAssets/filters/filters.txt",
        "https://ublockorigin.github.io.evil.example/uAssets/x.txt",
        "https://evil.example/ublockorigin.github.io/uAssets/x.txt",
        "https://ublockorigin.github.io/other/x.txt",
        "https://easylist.to/easylist/easylist.txt",
        "",
    ] {
        assert!(!trusted_source(no), "{no}");
    }
}

#[test]
fn build_returns_the_modes_it_used_and_publish_copies_staged_files() {
    let dir = dir();
    fs::write(dir.join("sources.json"), r#"[{"name":"ubo-x","url":"https://example.com/list"},{"name":"b","url":"https://ublockorigin.github.io/uAssets/filters/b.txt"}]"#).unwrap();
    fs::write(dir.join("lists/ubo-x.txt"), "||a.example^\n").unwrap();
    fs::write(dir.join("lists/b.txt"), "||b.example^\n").unwrap();
    set_site(&dir, "off.example", "off").unwrap();
    let staged = dir.join("staged");
    let inputs = build_to(&dir, &staged).unwrap();
    assert_eq!(inputs.trusted, [false, true]); // the name "ubo-x" earns nothing
    assert_eq!(inputs.modes.get("off.example").map(String::as_str), Some("off"));
    assert!(!dir.join("compiled/full.json").exists());
    publish(&staged, &dir.join("compiled")).unwrap();
    assert_eq!(fs::read(staged.join("full.json")).unwrap(), fs::read(dir.join("compiled/full.json")).unwrap());
    assert_eq!(fs::read(staged.join("light.json")).unwrap(), fs::read(dir.join("compiled/light.json")).unwrap());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn cosmetic_exceptions_never_hide_everywhere() {
    let (mut normal, mut exceptions) = (Vec::new(), Vec::new());
    convert("redtube.com#@#svg\nexample.com#@#.ad\nexample.com##.box\n", &Default::default(), &mut normal, &mut exceptions).unwrap();
    let hides: Vec<_> = normal.iter().filter(|r| r["action"]["type"] == "css-display-none").collect();
    assert_eq!(hides.len(), 1, "{normal:?}");
    assert_eq!(hides[0]["action"]["selector"], ".box");
    let d = dir();
    assert!(compiled_is_stale(&d));
    std::fs::write(d.join("version"), CONVERT_VERSION).unwrap();
    assert!(!compiled_is_stale(&d));
}

#[test]
fn site_exceptions_spare_their_sites_from_a_generic_hide() {
    // EasyList hides `.video-ads` everywhere but not on YouTube; uBO unbreak may add sites from another list.
    // A commented-out exception (`!` line) spares nothing.
    let lists = ["##.video-ads\n##.box\n~skip.com##.other\nads.google.com,YouTube.com#@#.video-ads\nbad.*,~neg.com#@#.box\n!c.com,d.com#@#.video-ads\n! e.com#@#.box\n", "m.example.org#@#.video-ads\nexample.com#@#+js(set, a, b)\n"];
    let unhide = hide_exceptions(lists);
    let (mut n, mut e) = (Vec::new(), Vec::new());
    for l in lists {
        convert(l, &unhide, &mut n, &mut e).unwrap();
    }
    let hide = |sel: &str| n.iter().find(|r| r["action"]["selector"] == sel).unwrap_or_else(|| panic!("{sel}: {n:?}")).clone();
    assert_eq!(hide(".video-ads")["trigger"]["unless-domain"], serde_json::json!(["*ads.google.com", "*youtube.com", "*m.example.org"]));
    // Sites WebKit cannot name are left out; with none left the hide is as before.
    assert!(hide(".box")["trigger"].get("unless-domain").is_none(), "{:?}", hide(".box"));
    assert!(!unhide.contains_key("+js(set, a, b)"));
    // A `~site##sel` hide is adblock-rust's own (it writes the site without `*`), untouched.
    assert_eq!(hide(".other")["trigger"]["unless-domain"], serde_json::json!(["skip.com"]));
}

#[test]
fn separators_do_not_over_match() {
    let (mut n, mut e) = (Vec::new(), Vec::new());
    convert("||google.com/log^$domain=~accounts.google.com\n||ads.example.com^\n||x.com/a^b\n||z.com/p^|\n@@||y.com/ok^\n", &Default::default(), &mut n, &mut e).unwrap();
    let f: Vec<String> = n.iter().chain(e.iter()).map(|r| r["trigger"]["url-filter"].as_str().unwrap().to_string()).collect();
    let sep = "([^-A-Za-z0-9_.%].*)?$";
    assert_eq!(f[0], format!(r"^[^:]+:(//)?([^/]+\.)?google\.com/log{sep}"));
    assert_eq!(f[1], r"^[^:]+:(//)?([^/]+\.)?ads\.example\.com");
    assert_eq!(f[2], r"^[^:]+:(//)?([^/]+\.)?x\.com/a[^-A-Za-z0-9_.%]b");
    assert_eq!(f[3], r"^[^:]+:(//)?([^/]+\.)?z\.com/p$");
    assert_eq!(f[4], format!(r"^[^:]+:(//)?([^/]+\.)?y\.com/ok{sep}"));
}

#[test]
fn scriptlet_heavy_list_counts_as_a_list() {
    // uBO quick-fixes is mostly `##+js(...)` lines with spaces in the arguments; it was refused as "not a filter list".
    let text = "! Title: q\nwww.youtube.com##+js(set, ytInitialPlayerResponse.adSlots, undefined)\nwww.youtube.com##+js(json-prune, playerResponse.adPlacements, , propsToMatch, /player)\nexample.com##+js(nostif, ad, 1000)\n||ads.example^\n";
    assert!(super::looks_like_list(text));
    assert!(!super::looks_like_list("<html><body>hello world</body></html>"));
    assert!(!super::looks_like_list("Hello there, this is a page.\nNot a list at all.\n"));
}
