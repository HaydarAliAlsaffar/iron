// Local fixture server. One port, reachable as 127.0.0.1 and as localhost.
// Those are two different origins, so they give us cross-origin iframes.
use serde_json::Value;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;

pub const HOST_A: &str = "127.0.0.1";
pub const HOST_B: &str = "localhost";

pub struct Fixture {
    pub port: u16,
    /// Pages POST what they saw here (navigator.sendBeacon).
    pub reports: Mutex<Vec<Value>>,
    /// Every request that reached the server for /ads/ (so it was not blocked).
    pub ad_hits: Mutex<Vec<String>>,
}

impl Fixture {
    pub fn url(&self, host: &str, path: &str) -> String {
        format!("http://{host}:{}{path}", self.port)
    }
}

pub fn start() -> Arc<Fixture> {
    let l = TcpListener::bind("127.0.0.1:0").expect("bind fixture port");
    let fx = Arc::new(Fixture {
        port: l.local_addr().unwrap().port(),
        reports: Mutex::default(),
        ad_hits: Mutex::default(),
    });
    let fx2 = fx.clone();
    thread::spawn(move || {
        for s in l.incoming().flatten() {
            let fx = fx2.clone();
            thread::spawn(move || {
                let _ = handle(s, &fx);
            });
        }
    });
    fx
}

// Read the request: head, then the body if Content-Length says so. Capped at 64 KB.
fn read_request(s: &mut TcpStream) -> std::io::Result<(String, String, String)> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        let n = s.read(&mut chunk)?;
        if n == 0 || buf.len() > 65536 {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let len = head
        .lines()
        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok()))
        .unwrap_or(0)
        .min(65536);
    while buf.len() < head_end + len {
        let n = s.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let body = String::from_utf8_lossy(&buf[head_end..]).to_string();
    let first = head.lines().next().unwrap_or("");
    let mut p = first.split(' ');
    Ok((p.next().unwrap_or("").to_string(), p.next().unwrap_or("").to_string(), body))
}

// Query values may only use [A-Za-z0-9._-]. Anything else is dropped. No decoding needed.
fn param(query: &str, key: &str) -> Option<String> {
    query
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .find(|(k, _)| *k == key)
        .map(|(_, v)| v.to_string())
        .filter(|v| !v.is_empty() && v.len() < 64 && v.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)))
}

fn handle(mut s: TcpStream, fx: &Fixture) -> std::io::Result<()> {
    let (method, target, body) = read_request(&mut s)?;
    let (path, query) = target.split_once('?').unwrap_or((target.as_str(), ""));
    let host_ok = |h: &str| h == HOST_A || h == HOST_B;
    let (status, ctype, extra, out) = match (method.as_str(), path) {
        ("GET", "/page") => (200, "text/html", String::new(), page(fx, query)),
        ("GET", "/redir") => match param(query, "h").filter(|h| host_ok(h)) {
            // 302 to the other host. n names the final page.
            Some(h) => {
                let n = param(query, "n").unwrap_or_else(|| "redir".into());
                (302, "text/plain", format!("Location: http://{h}:{}/page?n={n}\r\n", fx.port), String::new())
            }
            None => (400, "text/plain", String::new(), "bad host".into()),
        },
        ("GET", "/ads/banner.js") => {
            fx.ad_hits.lock().unwrap().push(target.clone());
            (200, "application/javascript", String::new(), "window.__adLoaded = true;".into())
        }
        ("POST", "/report") => {
            if let Ok(v) = serde_json::from_str::<Value>(&body) {
                fx.reports.lock().unwrap().push(v);
            }
            (204, "text/plain", String::new(), String::new())
        }
        _ => (404, "text/plain", String::new(), "not found".into()),
    };
    let head = format!(
        "HTTP/1.1 {status} X\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n{extra}\r\n",
        out.len()
    );
    s.write_all(head.as_bytes())?;
    s.write_all(out.as_bytes())
}

// A page records what it saw (tag from the scriptlet, page-world bridge visibility, ad result),
// then reports it. `n` names the navigation. `allow` goes to the ad URL.
// `frame=<host>` adds a cross-origin iframe that is the same page with n = "<n>-frame".
fn page(fx: &Fixture, query: &str) -> String {
    let n = param(query, "n").unwrap_or_else(|| "x".into());
    let allow = param(query, "allow").unwrap_or_else(|| "0".into());
    let frame = param(query, "frame")
        .filter(|h| h == HOST_A || h == HOST_B)
        .map(|h| format!(r#"<iframe src="http://{h}:{}/page?n={n}-frame&allow={allow}"></iframe>"#, fx.port))
        .unwrap_or_default();
    format!(
        r#"<!doctype html><meta charset="utf-8"><title>{n}</title>
<script>
window.__r = {{
  n: "{n}", host: location.hostname, path: location.pathname + location.search,
  top: window === window.top, tag: window.__tag || null,
  bridge: typeof (window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.bridge),
  tauri: typeof window.__TAURI_INTERNALS__, marker: window.__init_marker || null
}};
function fin() {{
  window.__r.ad = !!window.__adLoaded;
  window.__result = window.__r;
  window.__done = true;
  navigator.sendBeacon("/report", JSON.stringify(window.__r));
}}
</script>
<script src="/ads/banner.js?allow={allow}&n={n}" onload="fin()" onerror="fin()"></script>
{frame}"#
    )
}
