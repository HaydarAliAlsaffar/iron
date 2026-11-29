// Local fixture server (GET only). One port, reachable as 127.0.0.1 and as localhost (two origins).
// Every request is logged with its Host header, so a blocked request shows up as "never arrived".
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;

pub struct Fixture {
    pub port: u16,
    /// (Host header, request target) of every request.
    pub hits: Mutex<Vec<(String, String)>>,
}

pub fn start() -> Arc<Fixture> {
    let l = TcpListener::bind("127.0.0.1:0").expect("bind fixture port");
    let fx = Arc::new(Fixture { port: l.local_addr().unwrap().port(), hits: Mutex::default() });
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
    q.split('&').filter_map(|kv| kv.split_once('=')).find(|(k, _)| *k == key).map(|(_, v)| v.to_string()).filter(|v| v.len() < 40 && v.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)))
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
    let host = head.lines().find_map(|l| l.strip_prefix("Host: ")).unwrap_or("").to_string();
    fx.hits.lock().unwrap().push((host, target.clone()));
    let (path, q) = target.split_once('?').unwrap_or((target.as_str(), ""));
    let port = fx.port;
    let (status, ctype, extra, body) = match path {
        "/input" => (200, "text/html", String::new(), INPUT.to_string()),
        "/red" => (200, "text/html", String::new(), RED.to_string()),
        "/ids" => (200, "text/html", String::new(), IDS.to_string()),
        "/leak" => (200, "text/html", String::new(), LEAK.replace("PORT", &port.to_string())),
        "/hit" => (200, "text/plain", "Access-Control-Allow-Origin: *\r\n".to_string(), "ok".to_string()),
        "/redir" => match param(q, "h").filter(|h| h == "127.0.0.1" || h == "localhost") {
            Some(h) => (302, "text/plain", format!("Location: http://{h}:{port}/hit?k={}\r\n", param(q, "k").unwrap_or_default()), String::new()),
            None => (400, "text/plain", String::new(), "bad".into()),
        },
        _ => (404, "text/plain", String::new(), "not found".into()),
    };
    let head = format!("HTTP/1.1 {status} X\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n{extra}\r\n", body.len());
    s.write_all(head.as_bytes())?;
    s.write_all(body.as_bytes())
}

// A button and a text field. Every event is recorded with isTrusted and the user activation state.
const INPUT: &str = r##"<!doctype html><meta charset="utf-8"><title>input</title>
<body style="margin:0">
<button id="b" style="position:absolute;left:40px;top:40px;width:120px;height:40px">Go</button>
<input id="t" style="position:absolute;left:40px;top:120px;width:200px;height:30px">
<script>
window.__ev = [];
for (const t of ["pointerdown","mousedown","mouseup","click","keydown","keypress","keyup","input"]) {
  document.addEventListener(t, e => window.__ev.push({t, trusted: e.isTrusted, x: e.clientX, y: e.clientY, active: navigator.userActivation.isActive, been: navigator.userActivation.hasBeenActive, target: e.target.id || e.target.tagName}), true);
}
window.__ready = true;
</script>"##;

// Solid red page with a blue block, for the screenshot check.
const RED: &str = r##"<!doctype html><meta charset="utf-8"><title>red</title>
<body style="margin:0;background:#d0021b"><div style="position:absolute;left:100px;top:100px;width:300px;height:200px;background:#0044cc"></div>
<script>window.__ready = true;</script>"##;

// Elements for the id and checkVisibility checks.
const IDS: &str = r##"<!doctype html><meta charset="utf-8"><title>ids</title>
<body>
<button id="b1">One</button><button id="b2">Two</button><button id="b3">Three</button>
<div id="v">visible</div>
<div id="dn" style="display:none">display none</div>
<div id="vh" style="visibility:hidden">visibility hidden</div>
<div id="op" style="opacity:0">opacity zero</div>
<div style="display:none"><span id="inh">inside display none</span></div>
<script>window.__ready = true;</script>"##;

// A granted page (127.0.0.1) that talks to an ungranted host (localhost): fetch, image, and a redirect.
const LEAK: &str = r##"<!doctype html><meta charset="utf-8"><title>leak</title>
<script>
const L = "http://localhost:PORT", G = "http://127.0.0.1:PORT", out = {}, p = [];
p.push(fetch(L + "/hit?k=fetch", {mode: "no-cors"}).then(() => out.fetch = "ok", () => out.fetch = "err"));
p.push(new Promise(r => { const i = new Image(); i.onload = () => { out.img = "ok"; r(); }; i.onerror = () => { out.img = "err"; r(); }; i.src = L + "/hit?k=img"; }));
p.push(fetch(G + "/redir?h=localhost&k=redir", {mode: "no-cors"}).then(() => out.redir = "ok", () => out.redir = "err"));
p.push(fetch(G + "/hit?k=ctl").then(() => out.ctl = "ok", () => out.ctl = "err"));
Promise.allSettled(p).then(() => { window.__r = out; window.__ready = true; });
</script>"##;
