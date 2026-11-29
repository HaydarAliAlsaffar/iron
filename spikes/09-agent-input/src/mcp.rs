// Checks a, b, j: the Unix socket + `nc` bridge, with the real `claude -p` and a stub MCP server.
// std only. Throwaway research code.
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::{self, sleep};
use std::time::{Duration, Instant};

pub type Res = (char, Result<String, String>);

const WAIT_SECS: u64 = 120;
const NC: &str = "/usr/bin/nc";

extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
    fn getpeereid(fd: i32, uid: *mut u32, gid: *mut u32) -> i32;
    fn getuid() -> u32;
    fn getsockopt(fd: i32, level: i32, name: i32, val: *mut i32, len: *mut u32) -> i32;
}

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { kill(pid, 0) == 0 }
}

fn peer_pid(s: &UnixStream) -> Option<i32> {
    let (mut pid, mut len) = (0i32, 4u32);
    // SOL_LOCAL = 0, LOCAL_PEERPID = 2 (sys/un.h).
    // SAFETY: valid fd, and pid/len are live locals of the right size.
    let r = unsafe { getsockopt(s.as_raw_fd(), 0, 2, &mut pid, &mut len) };
    (r == 0).then_some(pid)
}

fn peer_uid_is_me(s: &UnixStream) -> bool {
    let (mut u, mut g) = (u32::MAX, u32::MAX);
    // SAFETY: valid fd, live out values.
    unsafe { getpeereid(s.as_raw_fd(), &mut u, &mut g) == 0 && u == getuid() }
}

/// A new 0700 folder inside the user's private temp folder (NSTemporaryDirectory), like claude.rs does.
fn private_dir(name: &str) -> Result<PathBuf, String> {
    let base = PathBuf::from(objc2_foundation::NSTemporaryDirectory().to_string());
    let m = std::fs::metadata(&base).map_err(|e| e.to_string())?;
    // SAFETY: plain getter.
    if m.uid() != unsafe { getuid() } || m.mode() & 0o022 != 0 {
        return Err(format!("{} is shared", base.display()));
    }
    let dir = base.join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::DirBuilder::new().mode(0o700).create(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

fn bind_0600(path: &Path) -> Result<UnixListener, String> {
    let l = UnixListener::bind(path).map_err(|e| format!("bind {}: {e}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).map_err(|e| e.to_string())?;
    Ok(l)
}

// ---- the stub MCP server (newline JSON-RPC) ----

type Events = Arc<Mutex<Vec<String>>>;

fn ev(events: &Events, s: String) {
    events.lock().unwrap().push(s);
}

fn text_result(id: &Value, t: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":{"content":[{"type":"text","text":t}],"isError":false}})
}

fn send(w: &Arc<Mutex<UnixStream>>, v: &Value) {
    let mut line = v.to_string();
    line.push('\n');
    let _ = w.lock().unwrap().write_all(line.as_bytes());
}

fn serve_conn(conn: UnixStream, n: usize, events: Events) {
    ev(&events, format!("c{n} open peer_uid_is_me={} peer_pid={}", peer_uid_is_me(&conn), peer_pid(&conn).unwrap_or(-1)));
    let w = Arc::new(Mutex::new(conn.try_clone().unwrap()));
    for line in BufReader::new(conn).lines() {
        let Ok(line) = line else { break };
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        let (id, method) = (v["id"].clone(), v["method"].as_str().unwrap_or("").to_string());
        ev(&events, format!("c{n} m:{method}"));
        let schema = json!({"type":"object","properties":{},"additionalProperties":false});
        match method.as_str() {
            "initialize" => send(&w, &json!({"jsonrpc":"2.0","id":id,"result":{
                "protocolVersion": v["params"]["protocolVersion"], "capabilities":{"tools":{}}, "serverInfo":{"name":"iron-stub","version":"0"}}})),
            "ping" => send(&w, &json!({"jsonrpc":"2.0","id":id,"result":{}})),
            "tools/list" => send(&w, &json!({"jsonrpc":"2.0","id":id,"result":{"tools":[
                {"name":"ping","description":"Returns pong. Call it when asked to call the ping tool.","inputSchema":schema},
                {"name":"wait","description":"Waits two minutes, then returns. Call it when asked to call the wait tool.","inputSchema":schema},
                {"name":"hang","description":"Never returns. Call it when asked to call the hang tool.","inputSchema":schema}]}})),
            "tools/call" => {
                let name = v["params"]["name"].as_str().unwrap_or("").to_string();
                ev(&events, format!("c{n} call:{name}"));
                match name.as_str() {
                    "ping" => send(&w, &text_result(&id, "pong-7731")),
                    "wait" => {
                        let (w, events) = (w.clone(), events.clone());
                        thread::spawn(move || {
                            sleep(Duration::from_secs(WAIT_SECS));
                            send(&w, &text_result(&id, "waited-120s"));
                            ev(&events, format!("c{n} wait-answered"));
                        });
                    }
                    "hang" => {}
                    _ => send(&w, &json!({"jsonrpc":"2.0","id":id,"error":{"code":-32602,"message":"unknown tool"}})),
                }
            }
            _ if v.get("id").is_some() => send(&w, &json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"no such method"}})),
            _ => {}
        }
    }
    ev(&events, format!("c{n} eof"));
}

struct Stub {
    cfg: PathBuf,
    events: Events,
}

fn start_stub(dir: &Path) -> Result<Stub, String> {
    let sock = dir.join("agent.sock");
    let l = bind_0600(&sock)?;
    let events: Events = Arc::default();
    let e2 = events.clone();
    thread::spawn(move || {
        for (n, c) in l.incoming().flatten().enumerate() {
            let e = e2.clone();
            thread::spawn(move || serve_conn(c, n, e));
        }
    });
    let cfg = dir.join("mcp.json");
    let body = json!({"mcpServers":{"iron":{"command":NC,"args":["-U", sock.to_string_lossy()]}}});
    std::fs::write(&cfg, body.to_string()).map_err(|e| e.to_string())?;
    Ok(Stub { cfg, events })
}

fn wait_event(events: &Events, what: &str, secs: u64) -> bool {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        if events.lock().unwrap().iter().any(|e| e.contains(what)) {
            return true;
        }
        sleep(Duration::from_millis(50));
    }
    false
}

fn dump(events: &Events) -> String {
    events.lock().unwrap().join(" | ")
}

// ---- claude ----

fn claude_path() -> Option<PathBuf> {
    let home = std::env::var("HOME").ok()?;
    let mut dirs: Vec<PathBuf> = vec![PathBuf::from(&home).join(".local/bin")];
    dirs.extend(std::env::split_paths(&std::env::var_os("PATH")?));
    dirs.into_iter().map(|d| d.join("claude")).find(|p| p.is_file())
}

struct Run {
    child: Child,
    out: Arc<Mutex<Vec<u8>>>,
    err: Arc<Mutex<Vec<u8>>>,
    start: Instant,
}

fn pump(mut r: impl Read + Send + 'static) -> Arc<Mutex<Vec<u8>>> {
    let buf: Arc<Mutex<Vec<u8>>> = Arc::default();
    let b = buf.clone();
    thread::spawn(move || {
        let mut chunk = [0u8; 4096];
        while let Ok(n) = r.read(&mut chunk) {
            if n == 0 {
                break;
            }
            b.lock().unwrap().extend_from_slice(&chunk[..n]);
        }
    });
    buf
}

/// The sidebar's lean setup (claude.rs): cleared env, own process group, prompt on stdin, no tools,
/// only the stub MCP server.
fn spawn_claude(stub: &Stub, cwd: &Path, prompt: &str) -> Result<Run, String> {
    let bin = claude_path().ok_or("no claude binary found")?;
    let home = std::env::var("HOME").map_err(|e| e.to_string())?;
    let user = std::env::var("USER").unwrap_or_default();
    let mut c = Command::new(&bin);
    c.args(["-p", "--output-format", "json", "--tools", "", "--no-session-persistence", "--strict-mcp-config", "--disable-slash-commands"])
        .args(["--setting-sources", "project", "--model", "sonnet", "--mcp-config"])
        .arg(&stub.cfg)
        .args(["--allowedTools", "mcp__iron__ping", "mcp__iron__wait", "mcp__iron__hang"])
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", bin.parent().unwrap().display()))
        .env("HOME", home)
        .env("USER", user)
        .env("LANG", "en_US.UTF-8")
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut child = c.spawn().map_err(|e| e.to_string())?;
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(prompt.as_bytes()).map_err(|e| e.to_string())?;
    drop(stdin);
    let out = pump(child.stdout.take().unwrap());
    let err = pump(child.stderr.take().unwrap());
    Ok(Run { child, out, err, start: Instant::now() })
}

impl Run {
    fn kill_group(&mut self) {
        // SAFETY: negative pid = the whole process group we created with process_group(0).
        unsafe { kill(-(self.child.id() as i32), 9) };
        let _ = self.child.wait();
    }

    /// Wait for exit up to `secs`; on timeout kill the group. Returns (exited in time, stdout text).
    fn finish(&mut self, secs: u64) -> (bool, String) {
        let end = Instant::now() + Duration::from_secs(secs);
        let ok = loop {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                break true;
            }
            if Instant::now() > end {
                self.kill_group();
                break false;
            }
            sleep(Duration::from_millis(100));
        };
        sleep(Duration::from_millis(200)); // let the pump threads drain
        (ok, String::from_utf8_lossy(&self.out.lock().unwrap()).to_string())
    }

    fn stderr_tail(&self) -> String {
        let e = String::from_utf8_lossy(&self.err.lock().unwrap()).to_string();
        e.chars().take(300).collect()
    }
}

fn result_text(stdout: &str) -> String {
    serde_json::from_str::<Value>(stdout.trim()).ok().and_then(|v| v["result"].as_str().map(str::to_string)).unwrap_or_else(|| stdout.chars().take(200).collect())
}

// ---- nc on its own ----

fn nc_server_close() -> Result<String, String> {
    let dir = private_dir("iron-spike09-ncs")?;
    let l = bind_0600(&dir.join("s.sock"))?;
    let mut nc = Command::new(NC).arg("-U").arg(dir.join("s.sock")).stdin(Stdio::piped()).stdout(Stdio::null()).spawn().map_err(|e| e.to_string())?;
    let (mut c, _) = l.accept().map_err(|e| e.to_string())?;
    c.write_all(b"x\n").ok();
    drop(c); // the server closes
    let t = Instant::now();
    let ok = loop {
        if matches!(nc.try_wait(), Ok(Some(_))) {
            break true;
        }
        if t.elapsed() > Duration::from_secs(3) {
            let _ = nc.kill();
            let _ = nc.wait();
            break false;
        }
        sleep(Duration::from_millis(20));
    };
    let _ = std::fs::remove_dir_all(&dir);
    if ok { Ok(format!("nc exits {} ms after the server closes", t.elapsed().as_millis())) } else { Err("nc stayed up 3 s after the server closed".into()) }
}

// The client side closes (claude died, so nc's stdin hits EOF): does the server see EOF, and does nc go?
fn nc_client_close(flag: Option<&str>) -> Result<String, String> {
    let dir = private_dir("iron-spike09-ncc")?;
    let l = bind_0600(&dir.join("s.sock"))?;
    let mut cmd = Command::new(NC);
    if let Some(f) = flag {
        cmd.arg(f);
    }
    let mut nc = cmd.arg("-U").arg(dir.join("s.sock")).stdin(Stdio::piped()).stdout(Stdio::null()).spawn().map_err(|e| e.to_string())?;
    let (c, _) = l.accept().map_err(|e| e.to_string())?;
    c.set_read_timeout(Some(Duration::from_secs(3))).ok();
    drop(nc.stdin.take()); // EOF on nc's stdin
    let t = Instant::now();
    let mut byte = [0u8; 1];
    let eof = matches!((&c).read(&mut byte), Ok(0));
    let eof_ms = t.elapsed().as_millis();
    drop(c); // like the server does on EOF
    let t2 = Instant::now();
    let exited = loop {
        if matches!(nc.try_wait(), Ok(Some(_))) {
            break true;
        }
        if t2.elapsed() > Duration::from_secs(3) {
            let _ = nc.kill();
            let _ = nc.wait();
            break false;
        }
        sleep(Duration::from_millis(20));
    };
    let _ = std::fs::remove_dir_all(&dir);
    let msg = format!("server EOF={eof} after {eof_ms} ms, nc exited={exited} after the server closed");
    if eof && exited { Ok(msg) } else { Err(msg) }
}

// ---- the three public checks ----

/// j: path lengths, modes, peer checks, a path with a space.
pub fn check_j() -> Result<String, String> {
    let dir = private_dir("iron-claude-spike09")?;
    let mode = |p: &Path| std::fs::metadata(p).map(|m| m.mode() & 0o777).unwrap_or(0);
    let sock = dir.join("agent.sock");
    let l = bind_0600(&sock)?;
    let (dm, sm) = (mode(&dir), mode(&sock));
    // Longest path the OS takes: 103 bytes + NUL fits in sun_path (104); 104 does not.
    let base = dir.to_string_lossy().to_string();
    let pad = |n: usize| -> PathBuf { PathBuf::from(format!("{base}/{}", "p".repeat(n - base.len() - 1))) };
    let at103 = UnixListener::bind(pad(103)).map(|_| ()).map_err(|e| e.to_string());
    let at104 = UnixListener::bind(pad(104)).map(|_| ()).map_err(|e| e.to_string());
    // The real layout: the sidebar job socket, and the shipped socket under Application Support.
    let job = sock.to_string_lossy().len();
    let home = std::env::var("HOME").unwrap_or_default();
    let shipped = format!("{home}/Library/Application Support/app.iron.browser/agent.sock");
    // A path with a space works through nc (the shipped path has one).
    let sp = private_dir("iron spike09 sp")?;
    let spl = bind_0600(&sp.join("a b.sock"))?;
    let mut nc = Command::new(NC).arg("-U").arg(sp.join("a b.sock")).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
    let (mut c, _) = spl.accept().map_err(|e| e.to_string())?;
    let me = peer_uid_is_me(&c);
    c.write_all(b"hello\n").ok();
    let mut got = String::new();
    BufReader::new(nc.stdout.take().unwrap()).read_line(&mut got).ok();
    let _ = nc.kill();
    let _ = nc.wait();
    drop(l);
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&sp);
    let mut bad = vec![];
    if dm != 0o700 { bad.push(format!("folder mode {dm:o}")); }
    if sm != 0o600 { bad.push(format!("socket mode {sm:o}")); }
    if at103.is_err() { bad.push(format!("103-byte path refused: {at103:?}")); }
    if at104.is_ok() { bad.push("104-byte path was accepted (cap not 104)".into()); }
    if shipped.len() >= 104 { bad.push(format!("shipped path is {} bytes", shipped.len())); }
    if job >= 104 { bad.push(format!("job socket path is {job} bytes")); }
    if !me { bad.push("getpeereid did not report my uid".into()); }
    if got.trim() != "hello" { bad.push(format!("nc through a path with a space got {got:?}")); }
    let info = format!("folder 0700, socket 0600, 103 bytes binds and 104 fails, job path {job} bytes, shipped path {} bytes (this HOME), getpeereid ok, nc handles a space in the path", shipped.len());
    if bad.is_empty() { Ok(info) } else { Err(bad.join("; ")) }
}

/// a and b: the real claude through nc to the stub.
pub fn check_ab() -> Vec<Res> {
    let mut out: Vec<Res> = vec![];
    let setup = (|| -> Result<(PathBuf, Stub, PathBuf), String> {
        let dir = private_dir("iron-claude-spike09ab")?;
        let cwd = dir.join("cwd"); // an empty working folder, like the sidebar's
        std::fs::DirBuilder::new().mode(0o700).create(&cwd).map_err(|e| e.to_string())?;
        let stub = start_stub(&dir)?;
        Ok((dir, stub, cwd))
    })();
    let (dir, stub, cwd) = match setup {
        Ok(x) => x,
        Err(e) => return vec![('a', Err(e.clone())), ('b', Err(e))],
    };
    let mut a_parts: Vec<String> = vec![];
    let mut a_bad: Vec<String> = vec![];

    // a1: nc closes both ways on its own.
    match nc_server_close() { Ok(m) => a_parts.push(m), Err(e) => a_bad.push(e) }
    match nc_client_close(None) {
        Ok(m) => a_parts.push(m),
        Err(e) => {
            a_bad.push(format!("plain nc, stdin EOF: {e}"));
            a_parts.push(format!("with -N: {:?}", nc_client_close(Some("-N"))));
        }
    }

    // a2: list and call.
    eprintln!("INFO a: real claude run 1 (ping)");
    match spawn_claude(&stub, &cwd, "Call the ping tool once, then reply with only the text it returned.") {
        Err(e) => a_bad.push(format!("spawn: {e}")),
        Ok(mut r) => {
            let (done, so) = r.finish(150);
            let text = result_text(&so);
            let log = dump(&stub.events);
            let saw = ["m:initialize", "m:notifications/initialized", "m:tools/list", "call:ping"].iter().all(|m| log.contains(m));
            if done && saw && text.contains("pong-7731") {
                a_parts.push(format!("real claude listed and called the tool in {:.1} s, answer {:?}", r.start.elapsed().as_secs_f32(), text.trim()));
            } else {
                a_bad.push(format!("run 1 done={done} saw_all={saw} answer={text:?} events=[{log}] stderr={:?}", r.stderr_tail()));
            }
        }
    }

    // a3: cancel. A tool that never answers; kill claude's process group, as claude.rs does.
    eprintln!("INFO a: real claude run 2 (hang, then cancel)");
    match spawn_claude(&stub, &cwd, "Call the hang tool once, then reply with only the text it returned.") {
        Err(e) => a_bad.push(format!("spawn: {e}")),
        Ok(mut r) => {
            if wait_event(&stub.events, "call:hang", 150) {
                let log = dump(&stub.events);
                // The newest "open" line is the connection claude's nc made in this run.
                let nc_pid = log.rsplit("peer_pid=").next().and_then(|s| s.split(|c: char| !c.is_ascii_digit()).next()).and_then(|s| s.parse::<i32>().ok()).unwrap_or(-1);
                let eof_before = stub.events.lock().unwrap().iter().filter(|e| e.ends_with("eof")).count();
                let claude_pid = r.child.id() as i32;
                r.kill_group();
                let ok_eof = wait_event_count(&stub.events, "eof", eof_before + 1, 5);
                sleep(Duration::from_millis(500));
                let (c_alive, n_alive) = (alive(claude_pid), nc_pid > 0 && alive(nc_pid));
                if ok_eof && !c_alive && !n_alive {
                    a_parts.push(format!("cancel (kill the process group) ends claude and nc (pid {nc_pid}) and the socket sees EOF"));
                } else {
                    a_bad.push(format!("cancel: eof={ok_eof} claude_alive={c_alive} nc_alive={n_alive} nc_pid={nc_pid}"));
                    if n_alive {
                        // SAFETY: cleanup of our own stray test process.
                        unsafe { kill(nc_pid, 9) };
                    }
                }
            } else {
                r.kill_group();
                a_bad.push(format!("cancel: claude never called hang. events=[{}] stderr={:?}", dump(&stub.events), r.stderr_tail()));
            }
        }
    }
    out.push(('a', if a_bad.is_empty() { Ok(a_parts.join("; ")) } else { Err(format!("{}{}", a_bad.join("; "), if a_parts.is_empty() { String::new() } else { format!(" (passed: {})", a_parts.join("; ")) })) }));

    // b: a 120 s tool wait, no timeout setting.
    eprintln!("INFO b: real claude run 3 (120 s wait, default timeouts)");
    let b = match spawn_claude(&stub, &cwd, "Call the wait tool once, then reply with only the text it returned.") {
        Err(e) => Err(format!("spawn: {e}")),
        Ok(mut r) => {
            let (done, so) = r.finish(175);
            let text = result_text(&so);
            let t = r.start.elapsed().as_secs_f32();
            let log = dump(&stub.events);
            if done && text.contains("waited-120s") && log.contains("wait-answered") {
                Ok(format!("the 120 s wait finished in {t:.0} s with no timeout setting; answer {:?}. Claude Code 2.1.331 limits: MCP_TOOL_TIMEOUT (wall clock, default very large) and CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT (stdio default 1800000 ms)", text.trim()))
            } else {
                Err(format!("done={done} after {t:.0} s answer={text:?} wait-answered={} stderr={:?}. Settings: MCP_TOOL_TIMEOUT=<ms> env, a per-server \"timeout\" in mcp.json, CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT=<ms> (0 off)", log.contains("wait-answered"), r.stderr_tail()))
            }
        }
    };
    out.push(('b', b));
    let _ = std::fs::remove_dir_all(&dir);
    out
}

fn wait_event_count(events: &Events, what: &str, n: usize, secs: u64) -> bool {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        if events.lock().unwrap().iter().filter(|e| e.ends_with(what)).count() >= n {
            return true;
        }
        sleep(Duration::from_millis(50));
    }
    false
}
