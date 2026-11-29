//! Spike 11: can a plain Rust binary talk to Apple's password helper the way a browser does?
//!
//! `probe` starts the helper exactly like Chrome starts a native messaging host (path from
//! Apple's manifest, the extension origin as the only argument, stdin/stdout pipes) and sends
//! the extension's first message, `{"cmd":14}` (CmdHello, asks for capabilities). Hello needs
//! no pairing and shows no UI. Nothing is written to disk.

use std::io::{Read, Write};
use std::os::unix::process::ExitStatusExt;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const MANIFEST: &str = "/Library/Google/Chrome/NativeMessagingHosts/com.apple.passwordmanager.json";
const HELPER: &str = "/System/Cryptexes/App/System/Library/CoreServices/PasswordManagerBrowserExtensionHelper.app/Contents/MacOS/PasswordManagerBrowserExtensionHelper";
// Chrome passes the calling extension's origin as argv[1]. This is Apple's iCloud Passwords extension.
const ORIGIN: &str = "chrome-extension://pejdijmoenmkgeppbflobdenhhabjlaj/";
const MAX_REPLY: usize = 1 << 20; // Chrome's cap for host-to-browser messages

/// Native messaging frame: 4-byte length in native byte order, then UTF-8 JSON.
fn frame(json: &str) -> Vec<u8> {
    let mut v = (json.len() as u32).to_ne_bytes().to_vec();
    v.extend_from_slice(json.as_bytes());
    v
}

/// Reads one frame. Err on EOF, a short read, or an oversized length.
fn read_frame(r: &mut impl Read) -> Result<Vec<u8>, String> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len).map_err(|e| format!("no reply header ({e})"))?;
    let n = u32::from_ne_bytes(len) as usize;
    if n > MAX_REPLY {
        return Err(format!("reply length {n} over the 1 MiB cap"));
    }
    let mut body = vec![0u8; n];
    r.read_exact(&mut body).map_err(|e| format!("short reply body ({e})"))?;
    Ok(body)
}

fn probe() -> bool {
    println!("helper:   {HELPER}");
    println!("manifest: {MANIFEST}");
    let manifest = std::fs::read_to_string(MANIFEST).unwrap_or_default();
    // shortcut: a contains check, not a JSON parse; Iron would parse it if this route were open.
    println!("manifest names this helper: {}", manifest.contains(HELPER));
    println!("caller (this process): pid {} , unsigned / ad-hoc", std::process::id());

    let mut child = match Command::new(HELPER)
        .arg(ORIGIN)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            println!("PROBE FAIL: spawn refused: {e}");
            return false;
        }
    };
    println!("spawned helper pid {}", child.id());

    let mut stdout = child.stdout.take().expect("piped");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(read_frame(&mut stdout));
    });

    let wrote = child.stdin.as_mut().expect("piped").write_all(&frame(r#"{"cmd":14}"#));
    println!("sent CmdHello {{\"cmd\":14}}: {}", match &wrote {
        Ok(()) => "ok".to_string(),
        Err(e) => format!("write failed ({e})"),
    });

    let reply = rx.recv_timeout(Duration::from_secs(5));
    let passed = matches!(reply, Ok(Ok(_)));
    match reply {
        // Hello returns capabilities only (no secrets), so a short preview is safe to print.
        Ok(Ok(body)) => {
            let text = String::from_utf8_lossy(&body);
            println!("reply ({} bytes): {}", body.len(), text.chars().take(300).collect::<String>());
        }
        Ok(Err(e)) => println!("reply: none, {e}"),
        Err(_) => println!("reply: none within 5 s"),
    }

    // Close stdin (a browser closing the port), then collect the exit status.
    drop(child.stdin.take());
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                break child.wait().ok();
            }
        }
    };
    let mut err = String::new();
    if let Some(mut e) = child.stderr.take() {
        let _ = e.read_to_string(&mut err);
    }
    match status {
        Some(s) => match s.signal() {
            Some(sig) => println!("helper exit: killed by signal {sig}{}", if sig == 9 { " (SIGKILL)" } else { "" }),
            None => println!("helper exit: code {:?}", s.code()),
        },
        None => println!("helper exit: unknown"),
    }
    if !err.trim().is_empty() {
        println!("helper stderr: {}", err.trim().chars().take(300).collect::<String>());
    }

    if passed {
        println!("PROBE PASS: the helper answered a non-browser caller");
    } else {
        println!("PROBE FAIL: the helper did not answer a non-browser caller (see the why lines below)");
    }
    passed
}

fn main() {
    match std::env::args().nth(1).as_deref() {
        Some("probe") => std::process::exit(if probe() { 0 } else { 1 }),
        _ => {
            eprintln!("usage: apw-native-spike probe");
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_round_trip() {
        let f = frame(r#"{"cmd":14}"#);
        assert_eq!(&f[..4], &10u32.to_ne_bytes());
        assert_eq!(read_frame(&mut &f[..]).unwrap(), br#"{"cmd":14}"#);
    }

    #[test]
    fn frame_rejects_short_and_oversized() {
        assert!(read_frame(&mut &[1u8, 0][..]).is_err());
        let mut big = ((MAX_REPLY + 1) as u32).to_ne_bytes().to_vec();
        big.push(b'x');
        assert!(read_frame(&mut &big[..]).is_err());
        let mut short = 5u32.to_ne_bytes().to_vec();
        short.extend_from_slice(b"ab");
        assert!(read_frame(&mut &short[..]).is_err());
    }
}
