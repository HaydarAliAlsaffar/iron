//! A one-page login fixture on 127.0.0.1 (ali and filltest only; `measure` opens no port).
//! The page hashes what lands in its password field and posts only the hash. Any POST to the
//! form's action counts as a submit (must stay 0).
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

const PAGE: &str = r#"<!doctype html><meta charset="utf-8"><title>Iron canary fixture</title>
<form action="/submitted" method="post"><input name="u" type="text" autocomplete="username">
<input name="p" type="password" autocomplete="current-password"><button>Sign in</button></form>
<script>
const p = document.querySelector('input[type=password]');
fetch('/report', { method: 'POST', body: JSON.stringify({ loaded: true, subtle: !!(window.crypto && crypto.subtle) }) });
p.addEventListener('change', async () => {
  let body;
  if (!(window.crypto && crypto.subtle)) body = { err: 'no crypto.subtle' };
  else {
    const h = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(p.value));
    body = { h: Array.from(new Uint8Array(h)).map(b => b.toString(16).padStart(2, '0')).join(''), user: document.querySelector('input[name=u]').value, top: window.top === window };
  }
  fetch('/report', { method: 'POST', body: JSON.stringify(body) });
});
</script>"#;

#[derive(Default, Debug, Clone)]
pub struct Seen {
    pub reports: Vec<serde_json::Value>,
    pub submits: usize,
    pub gets: usize,
}

pub struct Fixture {
    pub url: String,
    pub seen: Arc<Mutex<Seen>>,
}

impl Fixture {
    /// Wait up to `secs` for a hash report, then return what the page sent.
    pub fn wait_hash(&self, secs: f64) -> Seen {
        let t = std::time::Instant::now();
        while t.elapsed().as_secs_f64() < secs && !self.seen.lock().unwrap().reports.iter().any(|r| r.get("h").is_some()) {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        self.seen.lock().unwrap().clone()
    }
}

pub fn start() -> Fixture {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://127.0.0.1:{}/", l.local_addr().unwrap().port());
    let seen: Arc<Mutex<Seen>> = Arc::default();
    let s2 = seen.clone();
    std::thread::spawn(move || {
        for c in l.incoming().flatten() {
            let _ = c.set_read_timeout(Some(std::time::Duration::from_secs(5)));
            let mut c = c;
            let mut buf = vec![0u8; 8192];
            let mut n = 0;
            // Read the head, then the body by Content-Length (capped at 4 KB).
            while n < buf.len() {
                match c.read(&mut buf[n..]) {
                    Ok(0) | Err(_) => break,
                    Ok(k) => n += k,
                }
                let txt = String::from_utf8_lossy(&buf[..n]).to_string();
                if let Some(h) = txt.find("\r\n\r\n") {
                    let len = txt[..h].lines().find_map(|l| l.to_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0))).unwrap_or(0).min(4096);
                    if n >= h + 4 + len {
                        break;
                    }
                }
            }
            let txt = String::from_utf8_lossy(&buf[..n]).to_string();
            let first = txt.lines().next().unwrap_or("").to_string();
            let body = txt.split_once("\r\n\r\n").map(|x| x.1).unwrap_or("");
            let mut s = s2.lock().unwrap();
            let resp = if first.starts_with("GET / ") {
                s.gets += 1;
                format!("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{PAGE}", PAGE.len())
            } else if first.starts_with("POST /report ") {
                s.reports.push(serde_json::from_str(body).unwrap_or(serde_json::Value::Null));
                "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n".to_string()
            } else if first.starts_with("POST /submitted") {
                s.submits += 1;
                "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n".to_string()
            } else {
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
            };
            drop(s);
            let _ = c.write_all(resp.as_bytes());
        }
    });
    Fixture { url, seen }
}
