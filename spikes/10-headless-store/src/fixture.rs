// Local fixture server (GET only), thread per connection. One port, two origins: 127.0.0.1 ("A")
// and localhost ("B"). Every request is logged with Host, target, Cookie header and start/end
// time (ms since start), so the checks read what actually reached the network.
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct Hit {
    pub host: String,
    pub target: String,
    pub cookie: String,
    pub t0: u128,
    pub t1: u128,
}

pub struct Fixture {
    pub port: u16,
    epoch: Instant,
    pub hits: Mutex<Vec<Hit>>,
    /// (target, ms) when the client closed a /hang connection.
    pub closed: Mutex<Vec<(String, u128)>>,
}

impl Fixture {
    pub fn now(&self) -> u128 {
        self.epoch.elapsed().as_millis()
    }
    pub fn find(&self, f: impl Fn(&Hit) -> bool) -> Vec<Hit> {
        self.hits.lock().unwrap().iter().filter(|h| f(h)).cloned().collect()
    }
    pub fn wait_hit(&self, f: impl Fn(&Hit) -> bool, secs: u64) -> bool {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(secs) {
            if !self.find(&f).is_empty() {
                return true;
            }
            thread::sleep(Duration::from_millis(30));
        }
        false
    }
}

pub fn start() -> Arc<Fixture> {
    let l = TcpListener::bind("127.0.0.1:0").expect("bind fixture port");
    let fx = Arc::new(Fixture { port: l.local_addr().unwrap().port(), epoch: Instant::now(), hits: Mutex::default(), closed: Mutex::default() });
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

fn param(q: &str, key: &str) -> Option<String> {
    q.split('&').filter_map(|kv| kv.split_once('=')).find(|(k, _)| *k == key).map(|(_, v)| v.to_string()).filter(|v| v.len() < 64 && v.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)))
}

fn handle(mut s: TcpStream, fx: &Fixture) -> std::io::Result<()> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 2048];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = s.read(&mut chunk)?;
        if n == 0 || buf.len() > 16384 {
            return Ok(());
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let head = String::from_utf8_lossy(&buf).to_string();
    let target = head.lines().next().unwrap_or("").split(' ').nth(1).unwrap_or("/").to_string();
    let hdr = |name: &str| head.lines().find_map(|l| l.strip_prefix(name)).unwrap_or("").to_string();
    let idx = {
        let mut h = fx.hits.lock().unwrap();
        h.push(Hit { host: hdr("Host: "), target: target.clone(), cookie: hdr("Cookie: "), t0: fx.now(), t1: 0 });
        h.len() - 1
    };
    let (path, q) = target.split_once('?').unwrap_or((target.as_str(), ""));
    let port = fx.port;
    let mut cache = "no-store".to_string();
    let (status, ctype, mut extra, body) = match path {
        "/echo" => (200, "text/html", String::new(), format!("<!doctype html><meta charset=utf-8><title>echo</title><body>COOKIES[{}]<script>window.__ready=true</script>", hdr("Cookie: "))),
        "/setck" => {
            let (n, v) = (param(q, "n").unwrap_or_default(), param(q, "v").unwrap_or_default());
            let http = if param(q, "http").is_some() { "; HttpOnly" } else { "" };
            (200, "text/html", format!("Set-Cookie: {n}={v}; Path=/{http}\r\n"), "<!doctype html><title>set</title><script>window.__ready=true</script>".into())
        }
        "/slow" => {
            thread::sleep(Duration::from_millis(1000));
            (200, "text/html", String::new(), "<!doctype html><title>slow</title><script>window.__ready=true</script>".into())
        }
        "/hang" => {
            // Hold the connection open and note when the client closes it.
            s.set_read_timeout(Some(Duration::from_millis(100)))?;
            let t = Instant::now();
            while t.elapsed() < Duration::from_secs(30) {
                match s.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                    Err(_) => break,
                }
            }
            fx.closed.lock().unwrap().push((target.clone(), fx.now()));
            fx.hits.lock().unwrap()[idx].t1 = fx.now();
            return Ok(());
        }
        "/page" => (200, "text/html", String::new(), PAGE.to_string()),
        "/ok" | "/blockme" | "/hit" => (200, "text/plain", "Access-Control-Allow-Origin: *\r\n".into(), "ok".into()),
        "/s.js" => (200, "application/javascript", String::new(), "window.__sjs=1;".into()),
        "/frame" => (200, "text/html", String::new(), "<!doctype html><title>frame</title>frame".into()),
        "/input" => (200, "text/html", String::new(), INPUT.to_string()),
        "/fx" => (200, "text/html", String::new(), FX.to_string()),
        "/snap" => (200, "text/html", String::new(), SNAP.to_string()),
        "/j" => (200, "text/html", String::new(), J.replace("PORT", &port.to_string()).replace("TAG", &param(q, "k").unwrap_or_default())),
        "/m" => (200, "text/html", String::new(), M.replace("PORT", &port.to_string()).replace("TAG", &param(q, "k").unwrap_or_default())),
        "/cacheme" => {
            cache = "max-age=3600".into();
            (200, "text/plain", String::new(), format!("cached {}", param(q, "c").unwrap_or_default()))
        }
        "/ls" => {
            let c = param(q, "c").unwrap_or_default();
            (200, "text/html", format!("Set-Cookie: s10hdr={c}; Path=/; Max-Age=31536000\r\n"), LS.replace("CANARY", &c))
        }
        "/redir" | "/redirmain" => match param(q, "h").filter(|h| h == "127.0.0.1" || h == "localhost") {
            Some(h) => {
                let to = if path == "/redir" { "hit" } else { "echo" };
                (302, "text/plain", format!("Location: http://{h}:{port}/{to}?k={}\r\n", param(q, "k").unwrap_or_default()), String::new())
            }
            None => (400, "text/plain", String::new(), "bad".into()),
        },
        _ => (404, "text/plain", String::new(), "not found".into()),
    };
    extra.push_str("Access-Control-Allow-Origin: *\r\n");
    let head = format!("HTTP/1.1 {status} X\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: {cache}\r\nConnection: close\r\n{extra}\r\n", body.len());
    s.write_all(head.as_bytes())?;
    s.write_all(body.as_bytes())?;
    fx.hits.lock().unwrap()[idx].t1 = fx.now();
    Ok(())
}

// Check a: one allowed and one blocked fetch (the rule list blocks /blockme).
const PAGE: &str = r##"<!doctype html><meta charset="utf-8"><title>page</title>
<script>
const k = new URLSearchParams(location.search).get('k'), out = {};
Promise.allSettled([
  fetch('/ok?k=' + k).then(() => out.ok = 'ok', () => out.ok = 'err'),
  fetch('/blockme?k=' + k).then(() => out.blk = 'ok', () => out.blk = 'err'),
]).then(() => { window.__r = out; window.__ready = true; });
</script>"##;

const INPUT: &str = r##"<!doctype html><meta charset="utf-8"><title>input</title>
<body style="margin:0">
<button id="b" style="position:absolute;left:40px;top:40px;width:120px;height:40px">Go</button>
<input id="t" style="position:absolute;left:40px;top:120px;width:200px;height:30px">
<script>
window.__ev = [];
for (const t of ["mousedown","mouseup","click","keydown","keyup","input"]) {
  document.addEventListener(t, e => window.__ev.push({t, trusted: e.isTrusted, x: e.clientX, y: e.clientY, target: e.target.id || e.target.tagName}), true);
}
window.__ready = true;
</script>"##;

// Check f: 2 s of timers, animation frames and an IntersectionObserver.
const FX: &str = r##"<!doctype html><meta charset="utf-8"><title>fx</title>
<body><div id="d" style="width:200px;height:200px;background:#09f"></div>
<script>
const out = {vis: document.visibilityState, ticks: 0, to: 0, maxdrift: 0, raf: 0, io: false}, t0 = performance.now();
setInterval(() => out.ticks++, 50);
let last = performance.now();
(function tick() { const n = performance.now(); out.maxdrift = Math.max(out.maxdrift, n - last - 100); last = n; out.to++; if (n - t0 < 2000) setTimeout(tick, 100); })();
(function f() { out.raf++; if (performance.now() - t0 < 2000) requestAnimationFrame(f); })();
requestAnimationFrame(() => {});
new IntersectionObserver(es => { if (es.some(e => e.isIntersecting)) out.io = true; }).observe(document.getElementById('d'));
setTimeout(() => { window.__f = out; window.__ready = true; }, 2300);
</script>"##;

const SNAP: &str = r##"<!doctype html><meta charset="utf-8"><title>snap</title>
<body style="margin:0">
<div style="position:absolute;left:0;top:0;width:400px;height:250px;background:#d0021b"></div>
<div style="position:absolute;left:400px;top:0;width:400px;height:250px;background:#0044cc"></div>
<div style="position:absolute;left:0;top:250px;width:400px;height:250px;background:#000"></div>
<script>window.__ready = true;</script>"##;

// Check m: one subresource of each kind, from A to B (localhost).
const M: &str = r##"<!doctype html><meta charset="utf-8"><title>m</title>
<img src="http://localhost:PORT/hit?k=TAG-img">
<iframe src="http://localhost:PORT/frame?k=TAG-frame"></iframe>
<script src="http://localhost:PORT/s.js?k=TAG-script"></script>
<script>
fetch("http://localhost:PORT/hit?k=TAG-fetch", {mode: "no-cors"}).catch(() => {});
fetch("/redir?h=localhost&k=TAG-redir", {mode: "no-cors"}).catch(() => {});
setTimeout(() => { window.__ready = true; }, 800);
</script>"##;

// Check d: a local storage value, a cacheable response and (by header) a long-lived cookie, all with the canary.
const LS: &str = r##"<!doctype html><meta charset="utf-8"><title>ls</title>
<script>
localStorage.setItem("s10", "CANARY");
try { indexedDB.open("s10CANARY"); } catch (e) {}
fetch("/cacheme?c=CANARY").then(r => r.text()).then(() => setTimeout(() => { window.__ready = true; }, 500));
</script>"##;

// Check j: a frame, a redirect, an image, fetch, XHR, sendBeacon and a WebSocket, all to B (localhost).
const J: &str = r##"<!doctype html><meta charset="utf-8"><title>j</title>
<img src="http://localhost:PORT/hit?k=TAG-img">
<iframe src="http://localhost:PORT/frame?k=TAG-frame"></iframe>
<script src="http://localhost:PORT/s.js?k=TAG-script"></script>
<script>
const B = "http://localhost:PORT";
fetch(B + "/hit?k=TAG-fetch", {mode: "no-cors"}).catch(() => {});
fetch("/redir?h=localhost&k=TAG-redir", {mode: "no-cors"}).catch(() => {});
try { const x = new XMLHttpRequest(); x.open("GET", B + "/hit?k=TAG-xhr"); x.send(); } catch (e) {}
try { navigator.sendBeacon(B + "/hit?k=TAG-beacon", "x"); } catch (e) {}
try { new WebSocket("ws://localhost:PORT/hit?k=TAG-ws"); } catch (e) {}
setTimeout(() => { window.__ready = true; }, 1000);
</script>"##;
