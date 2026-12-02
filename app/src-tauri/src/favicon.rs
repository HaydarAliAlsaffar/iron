// Site icons on tabs. When a tab commits a page on a host Iron has no icon for, one thread fetches
// https://host/favicon.ico once, checks it and keeps it in table `favicons` in browser.db (one row per
// host). A known host is never fetched again for a week. Nothing runs while idle: no timer, no poll,
// no page script. The tab list carries only the host name (`Tab::fav`); the chrome asks for the
// picture once per host (`favicon` command).
//
// The bytes come from the network, so they are untrusted: at most 64 KB, and they must start with
// the magic bytes of a PNG, ICO, GIF, JPEG or WebP. The type we hand on comes from those bytes, never
// from the server's header. SVG is refused (it can hold script), and the chrome shows the picture
// only in an <img>, where no script runs.
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::net::IpAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender, TrySendError};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{DefaultConnector, NextTimeout};

use rusqlite::{params, Connection};
use tauri::{AppHandle, Manager, Url};

const MAX_BYTES: u64 = 64 * 1024;
const WEEK_MS: i64 = 7 * 24 * 3600 * 1000;
/// Rows older than this are dropped when a new icon is saved, so the table cannot grow for ever.
const KEEP_MS: i64 = 90 * 24 * 3600 * 1000;
const TIMEOUT: Duration = Duration::from_secs(5);
/// The table holds at most this many rows (empty "no icon" rows count) and this many bytes of pictures.
const MAX_ROWS: usize = 2000;
const MAX_TABLE_BYTES: i64 = 8 * 1024 * 1024;
/// A picture may be at most this many pixels wide or high (the decode budget).
const MAX_SIDE: u32 = 256;
/// Fetches waiting for the one worker thread. A commit that finds it full is dropped; the next commit tries again.
const QUEUE: usize = 32;

/// How many icon fetches started (the selftest checks a known host adds none).
pub static FETCHES: AtomicUsize = AtomicUsize::new(0);
/// Selftest: fetch from the fixture's plain http loopback address. Never set in the app.
#[cfg(feature = "selftest")]
pub static TEST_HTTP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A selftest negative control (IRON_QOLC_CONTROL=<name>). Always off in the app.
pub fn control(name: &str) -> bool {
    #[cfg(feature = "selftest")]
    return std::env::var("IRON_QOLC_CONTROL").is_ok_and(|v| v == name);
    #[cfg(not(feature = "selftest"))]
    {
        let _ = name;
        false
    }
}

/// host -> (when we last tried, whether an icon is stored). Read from the table once, then kept.
static KNOWN: Mutex<Option<HashMap<String, (i64, bool)>>> = Mutex::new(None);
/// Hosts being fetched now, so two tabs on one host start one fetch.
static BUSY: Mutex<Option<HashSet<String>>> = Mutex::new(None);

/// The host a page's icon is kept under: lower case, web pages only. Addresses that are not a public
/// looking name (an IP, localhost, .local) get none: Iron never makes a request to the user's own
/// network on a page's say-so.
pub fn host_of(url: &str) -> Option<String> {
    let u = Url::parse(url).ok().filter(|u| matches!(u.scheme(), "http" | "https"))?;
    let host = u.host_str()?.to_ascii_lowercase();
    // An address, not a name (IPv6 comes in brackets). The selftest's fixture is one.
    let is_ip = host.starts_with('[') || host.parse::<std::net::IpAddr>().is_ok();
    #[cfg(feature = "selftest")]
    let is_ip = is_ip && !(TEST_HTTP.load(Ordering::SeqCst) && host == "127.0.0.1");
    if is_ip {
        return None;
    }
    let local = host.ends_with(".localhost") || host.ends_with(".local") || host.ends_with(".internal");
        (host.len() <= 253 && !local && host.contains('.')).then_some(host)
}

/// Where the icon of a page is fetched from: https on the host, port 443.
fn icon_url(page: &str, host: &str) -> String {
    #[cfg(feature = "selftest")]
    if TEST_HTTP.load(Ordering::SeqCst) {
        if let Some(p) = Url::parse(page).ok().and_then(|u| u.port()) {
            return format!("http://{host}:{p}/favicon.ico");
        }
    }
    let _ = page;
    format!("https://{host}/favicon.ico")
}

/// The type of an image by its first bytes. SVG, HTML and everything else give None.
pub fn sniff(b: &[u8]) -> Option<&'static str> {
    if b.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some("image/png")
    } else if b.starts_with(&[0, 0, 1, 0]) && b.len() >= 6 {
        Some("image/x-icon")
    } else if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if b.len() > 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16) | (u32::from(*c.get(1).unwrap_or(&0)) << 8) | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            out.push(if i <= c.len() { T[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

/// Is this a public address? Loopback, private (10/8, 172.16/12, 192.168/16), link-local, CGNAT
/// (100.64/10), unique local (fc00::/7), multicast, unspecified, documentation and benchmark ranges,
/// and v4 hidden in a v6 address (v4-mapped, NAT64, 6to4) are not.
pub fn public_ip(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(a) => {
            let o = a.octets();
            !(a.is_loopback() || a.is_private() || a.is_link_local() || a.is_unspecified() || a.is_broadcast() || a.is_multicast()
                || o[0] == 0
                || (o[0] == 100 && (64..128).contains(&o[1]))
                || (o[0] == 192 && o[1] == 0 && o[2] == 0)
                || (o[0] == 192 && o[1] == 0 && o[2] == 2)
                || (o[0] == 198 && (o[1] == 18 || o[1] == 19))
                || (o[0] == 198 && o[1] == 51 && o[2] == 100)
                || (o[0] == 203 && o[1] == 0 && o[2] == 113)
                || o[0] >= 240)
        }
        IpAddr::V6(a) => {
            let s = a.segments();
            let seg = |i: usize| s[i];
            let embedded = |hi: u16, lo: u16| IpAddr::V4(std::net::Ipv4Addr::new((hi >> 8) as u8, hi as u8, (lo >> 8) as u8, lo as u8));
            if a.is_loopback() || a.is_unspecified() || a.is_multicast() || (seg(0) & 0xfe00) == 0xfc00 || (seg(0) & 0xffc0) == 0xfe80 || (seg(0) & 0xffc0) == 0xfec0 || (seg(0) == 0x2001 && seg(1) == 0x0db8) {
                return false;
            }
            // NAT64 (64:ff9b::/96) and 6to4 (2002::/16) carry a v4 address: it must be public too.
            if seg(0) == 0x0064 && seg(1) == 0xff9b && s[2..6] == [0, 0, 0, 0] {
                return public_ip(embedded(seg(6), seg(7)));
            }
            if seg(0) == 0x2002 {
                return public_ip(embedded(seg(1), seg(2)));
            }
            true
        }
    }
}

/// ureq's own lookup, with every address that is not public dropped. This runs at connect time, on the
/// addresses ureq will really use, so a name that answers with 127.0.0.1 (or changes its answer later)
/// is never connected to. The name stays the original one, so TLS still checks the right certificate.
#[derive(Debug)]
pub(crate) struct PublicOnly;

impl Resolver for PublicOnly {
    fn resolve(&self, uri: &ureq::http::Uri, config: &ureq::config::Config, timeout: NextTimeout) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let all = DefaultResolver::default().resolve(uri, config, timeout)?;
        // The selftest's fixture is on 127.0.0.1; the app never allows it.
        #[cfg(feature = "selftest")]
        let any = TEST_HTTP.load(Ordering::SeqCst) || control("nofilter");
        #[cfg(not(feature = "selftest"))]
        let any = false;
        let mut kept = self.empty();
        for a in all.iter().filter(|a| any || public_ip(a.ip())) {
            kept.push(*a);
        }
        if kept.is_empty() { Err(ureq::Error::HostNotFound) } else { Ok(kept) }
    }
}

fn le16(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from(u16::from_le_bytes([*b.get(i)?, *b.get(i + 1)?])))
}
fn be32(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_be_bytes([*b.get(i)?, *b.get(i + 1)?, *b.get(i + 2)?, *b.get(i + 3)?]))
}

/// The picture's size from its header (width, height), by the small parsers below. None if the header
/// is cut or odd. An ICO gives its largest directory entry (and the PNG inside an entry is read too).
pub fn dims(b: &[u8]) -> Option<(u32, u32)> {
    match sniff(b)? {
        "image/png" => if b.get(12..16)? == b"IHDR" { Some((be32(b, 16)?, be32(b, 20)?)) } else { None },
        "image/gif" => Some((le16(b, 6)?, le16(b, 8)?)),
        "image/jpeg" => {
            let mut i = 2;
            while i + 4 <= b.len() {
                if b[i] != 0xFF {
                    return None;
                }
                let m = b[i + 1];
                if m == 0xFF {
                    i += 1; // fill byte
                } else if m == 0x01 || (0xD0..=0xD9).contains(&m) {
                    i += 2; // no length
                } else if (0xC0..=0xCF).contains(&m) && ![0xC4, 0xC8, 0xCC].contains(&m) {
                    return Some((u32::from(u16::from_be_bytes([*b.get(i + 7)?, *b.get(i + 8)?])), u32::from(u16::from_be_bytes([*b.get(i + 5)?, *b.get(i + 6)?]))));
                } else {
                    i += 2 + usize::from(u16::from_be_bytes([b[i + 2], b[i + 3]]));
                }
            }
            None
        }
        "image/webp" => match b.get(12..16)? {
            b"VP8 " => if b.get(23..26)? == [0x9D, 0x01, 0x2A] { Some((le16(b, 26)? & 0x3FFF, le16(b, 28)? & 0x3FFF)) } else { None },
            b"VP8L" => {
                let v = u32::from_le_bytes([*b.get(21)?, *b.get(22)?, *b.get(23)?, *b.get(24)?]);
                Some(((v & 0x3FFF) + 1, ((v >> 14) & 0x3FFF) + 1))
            }
            b"VP8X" => {
                let le24 = |i: usize| Some(u32::from(*b.get(i)?) | u32::from(*b.get(i + 1)?) << 8 | u32::from(*b.get(i + 2)?) << 16);
                Some((le24(24)? + 1, le24(27)? + 1))
            }
            _ => None,
        },
        _ => {
            // ICO: a directory of 16-byte entries after 6 bytes. Width or height 0 means 256.
            let n = le16(b, 4)? as usize;
            if n == 0 || 6 + 16 * n > b.len() {
                return None;
            }
            let (mut w, mut h) = (0, 0);
            for e in 0..n {
                let at = 6 + 16 * e;
                let (ew, eh) = (if b[at] == 0 { 256 } else { u32::from(b[at]) }, if b[at + 1] == 0 { 256 } else { u32::from(b[at + 1]) });
                w = w.max(ew);
                h = h.max(eh);
                // A PNG inside the entry says its own size: use the larger.
                let off = u32::from_le_bytes([b[at + 12], b[at + 13], b[at + 14], b[at + 15]]) as usize;
                if let Some(inner) = b.get(off..).filter(|r| r.starts_with(&[0x89, b'P', b'N', b'G'])) {
                    let (iw, ih) = dims(inner)?;
                    w = w.max(iw);
                    h = h.max(ih);
                }
            }
            Some((w, h))
        }
    }
}

/// Within the decode budget: both sides 1 to 256 pixels.
pub fn small_enough(b: &[u8]) -> bool {
    dims(b).is_some_and(|(w, h)| (1..=MAX_SIDE).contains(&w) && (1..=MAX_SIDE).contains(&h))
}

/// What the network gave: an icon, "the host has none" (worth remembering for a week), or a failure
/// to reach it (remembered until the next start only, so being offline does not blank a week).
enum Got {
    Icon(Vec<u8>),
    None,
    Unreachable,
}

/// Selftest: what one fetch of `url` gives ("icon", "none" or "unreachable").
#[cfg(feature = "selftest")]
pub fn fetch_for_test(url: &str) -> &'static str {
    match fetch(url) {
        Got::Icon(_) => "icon",
        Got::None => "none",
        Got::Unreachable => "unreachable",
    }
}

fn fetch(url: &str) -> Got {
    FETCHES.fetch_add(1, Ordering::SeqCst);
    let https_only = !cfg!(feature = "selftest") || url.starts_with("https://");
    // No cookie jar (ureq keeps none), no sign-in, no redirects (a 3xx is "no icon"), and only public
    // addresses: `PublicOnly` drops the rest at the moment of connecting.
    let redirects = if control("redirect") { 2 } else { 0 };
    let config = ureq::config::Config::builder().timeout_global(Some(TIMEOUT)).max_redirects(redirects).http_status_as_error(false).https_only(https_only).build();
    let agent = ureq::Agent::with_parts(config, DefaultConnector::default(), PublicOnly);
    let Ok(resp) = agent.get(url).header("Accept", "image/*").call() else { return Got::Unreachable };
    if resp.status().as_u16() != 200 {
        return Got::None;
    }
    let mut bytes = Vec::new();
    if resp.into_body().into_reader().take(MAX_BYTES + 1).read_to_end(&mut bytes).is_err() {
        return Got::Unreachable;
    }
    if bytes.len() as u64 > MAX_BYTES || sniff(&bytes).is_none() && !control("nosniff") || !(small_enough(&bytes) || control("nodims") || control("nosniff") && sniff(&bytes).is_none()) { Got::None } else { Got::Icon(bytes) }
}

fn load_known(c: &Connection) -> rusqlite::Result<HashMap<String, (i64, bool)>> {
    let mut q = c.prepare(&format!("SELECT host, fetched_ms, length(data) > 0 FROM favicons ORDER BY fetched_ms DESC LIMIT {MAX_ROWS}"))?;
    let rows = q.query_map([], |r| Ok((r.get::<_, String>(0)?, (r.get::<_, i64>(1)?, r.get::<_, bool>(2)?))))?;
    Ok(rows.filter_map(Result::ok).collect())
}

fn put(c: &Connection, host: &str, data: &[u8], now: i64) -> rusqlite::Result<()> {
    put_capped(c, host, data, now, if control("nocap") { usize::MAX } else { MAX_ROWS }, MAX_TABLE_BYTES)
}

/// Save a row, then drop the old ones: past 90 days, then the oldest while there are more than
/// `max_rows` rows (empty rows count) or more than `max_bytes` of pictures.
fn put_capped(c: &Connection, host: &str, data: &[u8], now: i64, max_rows: usize, max_bytes: i64) -> rusqlite::Result<()> {
    c.execute("DELETE FROM favicons WHERE fetched_ms < ?1", [now - KEEP_MS])?;
    c.execute("INSERT OR REPLACE INTO favicons (host, data, fetched_ms) VALUES (?1, ?2, ?3)", params![host, data, now])?;
    loop {
        let (rows, bytes): (i64, i64) = c.query_row("SELECT count(*), coalesce(sum(length(data)), 0) FROM favicons", [], |r| Ok((r.get(0)?, r.get(1)?)))?;
        if (rows as usize <= max_rows && bytes <= max_bytes) || rows <= 1 {
            return Ok(());
        }
        c.execute("DELETE FROM favicons WHERE host IN (SELECT host FROM favicons WHERE host <> ?1 ORDER BY fetched_ms ASC LIMIT 1)", [host])?;
    }
}

fn with_known<T>(app: &AppHandle, f: impl FnOnce(&mut HashMap<String, (i64, bool)>) -> T) -> T {
    let mut g = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(|| app.state::<crate::db::Db>().run(load_known).unwrap_or_default()))
}

/// Does Iron hold an icon for this page's host? (Used by the tab list, for every tab, every update.)
pub fn has(app: &AppHandle, url: &str) -> Option<String> {
    let host = host_of(url)?;
    with_known(app, |m| m.get(&host).is_some_and(|e| e.1)).then_some(host)
}

/// A tab committed `url`. If the host has no fresh row, fetch its icon on a thread (never the caller's).
pub fn committed(app: &AppHandle, url: &str) {
    let Some(host) = host_of(url) else { return };
    let now = crate::db::now_ms();
    if with_known(app, |m| m.get(&host).is_some_and(|e| now - e.0 < WEEK_MS)) && !control("refetch") {
        return;
    }
    if !BUSY.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashSet::new).insert(host.clone()) {
        return;
    }
    let sent = sender().is_some_and(|tx| match tx.try_send(Job { app: app.clone(), host: host.clone(), page: url.to_string() }) {
        Ok(()) => true,
        Err(TrySendError::Full(_)) => false, // dropped: the next commit on this host asks again
        Err(TrySendError::Disconnected(_)) => false,
    });
    if !sent {
        BUSY.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashSet::new).remove(&host);
    }
}

struct Job {
    app: AppHandle,
    host: String,
    page: String,
}

/// The one worker thread and its queue of `QUEUE` jobs, started on first use. If the thread cannot start,
/// there is no sender, nothing is fetched and the globe stays (no panic).
fn sender() -> Option<&'static SyncSender<Job>> {
    static TX: OnceLock<Option<SyncSender<Job>>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = sync_channel::<Job>(QUEUE);
        match std::thread::Builder::new().name("favicon".into()).spawn(move || {
            for job in rx {
                work(job);
            }
        }) {
            Ok(_) => Some(tx),
            Err(e) => {
                eprintln!("favicon: worker did not start: {e}");
                None
            }
        }
    })
    .as_ref()
}

fn work(Job { app, host, page }: Job) {
    let (got, now) = (fetch(&icon_url(&page, &host)), crate::db::now_ms());
    let stored = match got {
        Got::Icon(b) => Some(b),
        Got::None => Some(Vec::new()),
        Got::Unreachable => None,
    };
    let has = stored.as_ref().is_some_and(|b| !b.is_empty());
    match stored {
        Some(b) => store(&app, &host, &b, now),
        None => remember(&app, &host, now, false),
    }
    BUSY.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashSet::new).remove(&host);
    if has {
        crate::tabs::changed(&app);
    }
}

/// Keep a fetch's answer: in the table, and in the map.
fn store(app: &AppHandle, host: &str, data: &[u8], now: i64) {
    // A row that fails to save is still remembered for this run, so it is not fetched again and again.
    let _ = app.state::<crate::db::Db>().run(|c| put(c, host, data, now));
    remember(app, host, now, !data.is_empty());
}

/// The map holds at most `MAX_ROWS` hosts: past that the oldest try goes.
fn remember(app: &AppHandle, host: &str, now: i64, has: bool) {
    with_known(app, |m| {
        m.insert(host.to_string(), (now, has));
        while m.len() > MAX_ROWS && !control("nocap") {
            if let Some(oldest) = m.iter().min_by_key(|e| e.1 .0).map(|e| e.0.clone()) {
                m.remove(&oldest);
            }
        }
    });
}

/// Selftest: save `n` fake hosts the way a fetch does; returns (rows in the table, hosts in the map).
#[cfg(feature = "selftest")]
pub fn fill_for_test(app: &AppHandle, n: usize) -> (i64, usize) {
    let now = crate::db::now_ms();
    for i in 0..n {
        store(app, &format!("cap{i}.test"), &[0x89, b'P', b'N', b'G', 0, 0, 0, 0], now + i as i64);
    }
    let rows = app.state::<crate::db::Db>().run(|c| c.query_row("SELECT count(*) FROM favicons", [], |r| r.get(0))).unwrap_or(-1);
    let known = with_known(app, |m| m.len());
    let _ = app.state::<crate::db::Db>().run(|c| c.execute("DELETE FROM favicons WHERE host LIKE 'cap%.test'", []));
    with_known(app, |m| m.retain(|h, _| !h.starts_with("cap")));
    (rows, known)
}

/// The stored icon of `host` as a data URL for an <img>, or None.
pub fn data_url(app: &AppHandle, host: &str) -> Option<String> {
    let bytes: Vec<u8> = app.state::<crate::db::Db>().run(|c| c.query_row("SELECT data FROM favicons WHERE host = ?1", [host], |r| r.get(0))).ok()?;
    // Checked again on the way out: a hand-edited file must not hand the chrome anything but an image.
    let mime = sniff(&bytes).filter(|_| bytes.len() as u64 <= MAX_BYTES && small_enough(&bytes))?;
    Some(format!("data:{mime};base64,{}", b64(&bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniff_accepts_images_only() {
        assert_eq!(sniff(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0]), Some("image/png"));
        assert_eq!(sniff(&[0, 0, 1, 0, 1, 0, 16, 16]), Some("image/x-icon"));
        assert_eq!(sniff(b"GIF89a.."), Some("image/gif"));
        assert_eq!(sniff(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("image/jpeg"));
        assert_eq!(sniff(b"RIFF\x10\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(sniff(b"<svg xmlns='http://www.w3.org/2000/svg'><script>alert(1)</script></svg>"), None);
        assert_eq!(sniff(b"<!doctype html><title>404</title>"), None);
        assert_eq!(sniff(b""), None);
        assert_eq!(sniff(&[0, 0, 1, 0]), None);
    }

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut b = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R'];
        b.extend(w.to_be_bytes());
        b.extend(h.to_be_bytes());
        b
    }

    #[test]
    fn public_addresses_only() {
        for bad in ["127.0.0.1", "10.1.2.3", "172.16.0.1", "192.168.1.1", "169.254.1.1", "100.64.0.1", "0.0.0.0", "224.0.0.1", "255.255.255.255", "::1", "::", "fe80::1", "fc00::1", "fd12::1", "ff02::1", "::ffff:127.0.0.1", "::ffff:10.0.0.1", "64:ff9b::7f00:1", "2002:7f00:1::1", "2001:db8::1", "198.18.0.1"] {
            assert!(!public_ip(bad.parse().unwrap()), "{bad}");
        }
        for good in ["8.8.8.8", "1.1.1.1", "93.184.216.34", "2606:4700:4700::1111", "::ffff:8.8.8.8", "64:ff9b::808:808"] {
            assert!(public_ip(good.parse().unwrap()), "{good}");
        }
    }

    #[test]
    fn header_sizes() {
        assert_eq!(dims(&png(16, 16)), Some((16, 16)));
        assert!(small_enough(&png(256, 256)) && !small_enough(&png(257, 16)) && !small_enough(&png(16384, 16384)) && !small_enough(&png(0, 5)));
        assert_eq!(dims(&png(1, 1)[..20]), None); // cut short
        assert_eq!(dims(b"GIF89a\x20\x00\x10\x00"), Some((32, 16)));
        // JPEG: SOI, an APP0 of length 4, then SOF0 (height 300, width 20)
        let jpg = [0xFF, 0xD8, 0xFF, 0xE0, 0, 4, 0, 0, 0xFF, 0xC0, 0, 11, 8, 1, 44, 0, 20, 1];
        assert_eq!(dims(&jpg), Some((20, 300)));
        // WebP lossless 10 x 20, extended 300 x 5, lossy 8 x 9
        let mut l = b"RIFF\0\0\0\0WEBPVP8L\0\0\0\0\x2f".to_vec();
        l.extend(((10u32 - 1) | (20 - 1) << 14).to_le_bytes());
        assert_eq!(dims(&l), Some((10, 20)));
        let mut x = b"RIFF\0\0\0\0WEBPVP8X\0\0\0\0\0\0\0\0".to_vec();
        x.extend([43, 1, 0, 4, 0, 0]);
        assert_eq!(dims(&x), Some((300, 5)));
        let mut v = b"RIFF\0\0\0\0WEBPVP8 \0\0\0\0\0\0\0\x9d\x01\x2a".to_vec();
        v.extend([8, 0, 9, 0]);
        assert_eq!(dims(&v), Some((8, 9)));
        // ICO: two entries (16 and 0 = 256), then one with a 16384 px PNG inside
        let ico = |entries: &[(u8, u8, u32)], tail: &[u8]| {
            let mut b = vec![0, 0, 1, 0, entries.len() as u8, 0];
            for e in entries {
                b.extend([e.0, e.1, 0, 0, 1, 0, 32, 0, 0, 0, 0, 0]);
                b.extend(e.2.to_le_bytes());
            }
            b.extend(tail);
            b
        };
        assert_eq!(dims(&ico(&[(16, 16, 0), (0, 0, 0)], &[])), Some((256, 256)));
        assert!(!small_enough(&ico(&[(0, 0, 22)], &png(16384, 16384))));
        assert_eq!(dims(&ico(&[(16, 16, 0)], &[])[..10]), None);
    }

    #[test]
    fn table_is_capped_by_rows_and_bytes() {
        let dir = std::env::temp_dir().join(format!("iron-favcap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let c = crate::db::open(dir.join("f.db")).unwrap();
        for i in 0..30 {
            put_capped(&c, &format!("h{i}.com"), if i % 2 == 0 { b"" } else { b"xx" }, 1_000 + i, 10, i64::MAX).unwrap();
        }
        let m = load_known(&c).unwrap();
        assert_eq!(m.len(), 10, "empty rows count too");
        assert!(m.contains_key("h29.com") && !m.contains_key("h0.com"), "the oldest go first");
        put_capped(&c, "big.com", &[1u8; 100], 5_000, 1000, 150).unwrap();
        let bytes: i64 = c.query_row("SELECT sum(length(data)) FROM favicons", [], |r| r.get(0)).unwrap();
        assert!(bytes <= 150 && load_known(&c).unwrap().contains_key("big.com"));
        drop(c);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn base64_matches_known_values() {
        assert_eq!(b64(b""), "");
        assert_eq!(b64(b"f"), "Zg==");
        assert_eq!(b64(b"fo"), "Zm8=");
        assert_eq!(b64(b"foo"), "Zm9v");
        assert_eq!(b64(b"foob"), "Zm9vYg==");
    }

    #[test]
    fn hosts_are_public_names_only() {
        assert_eq!(host_of("https://WWW.Example.com/a?b").as_deref(), Some("www.example.com"));
        assert_eq!(host_of("http://example.com/").as_deref(), Some("example.com"));
        for bad in ["http://127.0.0.1/", "https://192.168.1.1/", "https://[::1]/", "http://localhost:3000/", "https://nas.local/", "file:///a.html", "about:blank", "https://intranet/"] {
            assert_eq!(host_of(bad), None, "{bad}");
        }
    }

    #[test]
    fn table_round_trip_and_prune() {
        let dir = std::env::temp_dir().join(format!("iron-fav-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let c = crate::db::open(dir.join("f.db")).unwrap();
        let day = 24 * 3600 * 1000;
        put(&c, "old.com", b"x", 1000).unwrap();
        put(&c, "a.com", b"png", 200 * day).unwrap();
        put(&c, "none.com", b"", 200 * day).unwrap();
        let m = load_known(&c).unwrap();
        assert_eq!((m["a.com"], m["none.com"]), ((200 * day, true), (200 * day, false)));
        assert!(!m.contains_key("old.com"), "rows past 90 days go when a new one is saved");
        drop(c);
        let _ = std::fs::remove_dir_all(dir);
    }
}
