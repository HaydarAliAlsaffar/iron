// Spike 17: a plain iCloud Drive folder as Iron's sync transport (docs/SYNC-SPEC.md section 11).
// Runs inside a small ad hoc signed .app started with `open`, so macOS judges this app, not the
// terminal. Prints one "key value" line per fact. Never prints the names of Ali's own files.
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::time::Instant;

use objc2::rc::Retained;
use objc2::AnyThread;
use objc2_foundation::{NSError, NSFileCoordinator, NSFileCoordinatorReadingOptions, NSFileCoordinatorWritingOptions, NSNumber, NSString, NSURL};
use sha2::{Digest, Sha256};

fn url(p: &Path) -> Retained<NSURL> {
    NSURL::fileURLWithPath(&NSString::from_str(&p.to_string_lossy()))
}

fn url_path(u: NonNull<NSURL>) -> PathBuf {
    // SAFETY: the coordinator passes a valid NSURL for the life of the block.
    let u = unsafe { u.as_ref() };
    PathBuf::from(u.path().map(|s| s.to_string()).unwrap_or_default())
}

fn err_text(e: &Option<Retained<NSError>>) -> String {
    e.as_ref().map_or("none".into(), |e| format!("{} {}", e.domain(), e.code()))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn rand8() -> String {
    let mut b = [0u8; 4];
    // SAFETY: the buffer is valid for 4 bytes.
    unsafe { libc::arc4random_buf(b.as_mut_ptr().cast(), 4) };
    hex(&b)
}

fn cloud() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap()).join("Library/Mobile Documents/com~apple~CloudDocs")
}

/// A coordinated read of the whole file: (bytes or error, ms).
fn coord_read(p: &Path) -> (Result<Vec<u8>, String>, f64) {
    let c = NSFileCoordinator::initWithFilePresenter(NSFileCoordinator::alloc(), None);
    let mut err: Option<Retained<NSError>> = None;
    let out = std::cell::RefCell::new(Err("accessor never ran".to_string()));
    let t = Instant::now();
    let block = block2::RcBlock::new(|u: NonNull<NSURL>| {
        *out.borrow_mut() = std::fs::read(url_path(u)).map_err(|e| format!("read: {e}"));
    });
    c.coordinateReadingItemAtURL_options_error_byAccessor(&url(p), NSFileCoordinatorReadingOptions::empty(), Some(&mut err), &block);
    let ms = t.elapsed().as_secs_f64() * 1000.0;
    drop(block);
    if err.is_some() {
        return (Err(format!("coordinator error {}", err_text(&err))), ms);
    }
    (out.into_inner(), ms)
}

/// A coordinated move of `from` to `to` (never over an existing name).
fn coord_move(from: &Path, to: &Path) -> Result<f64, String> {
    let c = NSFileCoordinator::initWithFilePresenter(NSFileCoordinator::alloc(), None);
    let mut err: Option<Retained<NSError>> = None;
    let out = std::cell::RefCell::new(Err("accessor never ran".to_string()));
    let t = Instant::now();
    let block = block2::RcBlock::new(|a: NonNull<NSURL>, b: NonNull<NSURL>| {
        let (a, b) = (url_path(a), url_path(b));
        let (ca, cb) = (CString::new(a.as_os_str().as_bytes()).unwrap(), CString::new(b.as_os_str().as_bytes()).unwrap());
        // SAFETY: two valid C strings.
        let r = unsafe { libc::renamex_np(ca.as_ptr(), cb.as_ptr(), libc::RENAME_EXCL) };
        *out.borrow_mut() = if r == 0 { Ok(()) } else { Err(format!("rename: {}", std::io::Error::last_os_error())) };
    });
    c.coordinateWritingItemAtURL_options_writingItemAtURL_options_error_byAccessor(
        &url(from),
        NSFileCoordinatorWritingOptions::ForMoving,
        &url(to),
        NSFileCoordinatorWritingOptions::ForReplacing,
        Some(&mut err),
        &block,
    );
    drop(block);
    if err.is_some() {
        return Err(format!("coordinator error {}", err_text(&err)));
    }
    out.into_inner().map(|_| t.elapsed().as_secs_f64() * 1000.0)
}

const SF_DATALESS: u32 = 0x4000_0000;

fn flags(p: &Path) -> String {
    let c = CString::new(p.as_os_str().as_bytes()).unwrap();
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: valid path and buffer.
    if unsafe { libc::lstat(c.as_ptr(), &mut st) } != 0 {
        return format!("lstat error {}", std::io::Error::last_os_error());
    }
    format!("size={} dataless={} flags=0x{:x}", st.st_size, st.st_flags & SF_DATALESS != 0, st.st_flags)
}

fn uploaded(p: &Path) -> Option<bool> {
    let u = url(p);
    let mut v: Option<Retained<objc2::runtime::AnyObject>> = None;
    // SAFETY: a valid key and an out pointer for the value.
    let ok = unsafe { u.getResourceValue_forKey_error(&mut v, objc2_foundation::NSURLUbiquitousItemIsUploadedKey) };
    if ok.is_err() {
        return None;
    }
    v.and_then(|o| o.downcast::<NSNumber>().ok()).map(|n| n.boolValue())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mode = args.get(1).map(String::as_str).unwrap_or("");
    // A build marker, so a "rebuild" has new code and a new code hash.
    println!("mark {}", option_env!("SPIKE17_MARK").unwrap_or("none"));
    let arg = |i: usize| PathBuf::from(args.get(i).cloned().unwrap_or_default());
    match mode {
        // Item 1: can this app see and write in iCloud Drive at all? Counts only, no names.
        "tcc" => {
            let t = Instant::now();
            match std::fs::read_dir(cloud()) {
                Ok(d) => println!("list_root ok entries={} ms={:.1}", d.count(), t.elapsed().as_secs_f64() * 1000.0),
                Err(e) => println!("list_root error {e} (raw {:?})", e.raw_os_error()),
            }
            let dir = arg(2);
            match std::fs::create_dir_all(&dir) {
                Ok(()) => println!("mkdir ok"),
                Err(e) => println!("mkdir error {e} (raw {:?})", e.raw_os_error()),
            }
            let f = dir.join(format!("tcc-{}.json", rand8()));
            match std::fs::write(&f, b"{\"spike\":17}") {
                Ok(()) => println!("write ok"),
                Err(e) => println!("write error {e} (raw {:?})", e.raw_os_error()),
            }
            match std::fs::read(&f) {
                Ok(b) => println!("read ok bytes={}", b.len()),
                Err(e) => println!("read error {e} (raw {:?})", e.raw_os_error()),
            }
        }
        // Item 2: coordinated move from Application Support into the folder, then a coordinated read.
        "coord" => {
            let (stage, dir) = (arg(2), arg(3));
            std::fs::create_dir_all(&stage).unwrap();
            let mut body = vec![0u8; 256 * 1024];
            // SAFETY: valid buffer.
            unsafe { libc::arc4random_buf(body.as_mut_ptr().cast(), body.len()) };
            let want = hex(&Sha256::digest(&body));
            let name = format!("coord-{}.json", rand8());
            let tmp = stage.join(&name);
            {
                use std::io::Write;
                let mut f = std::fs::File::create(&tmp).unwrap();
                f.write_all(&body).unwrap();
                f.sync_all().unwrap();
            }
            match coord_move(&tmp, &dir.join(&name)) {
                Ok(ms) => println!("coord_move ok ms={ms:.1} source_gone={}", !tmp.exists()),
                Err(e) => println!("coord_move error {e}"),
            }
            let (r, ms) = coord_read(&dir.join(&name));
            match r {
                Ok(b) => println!("coord_read ok ms={ms:.1} whole={}", hex(&Sha256::digest(&b)) == want),
                Err(e) => println!("coord_read error {e} ms={ms:.1}"),
            }
            // A second move onto the same name must refuse (names are never rewritten).
            std::fs::write(&tmp, b"x").unwrap();
            match coord_move(&tmp, &dir.join(&name)) {
                Ok(_) => println!("coord_move_existing moved (bad)"),
                Err(e) => println!("coord_move_existing refused {e}"),
            }
            let _ = std::fs::remove_file(&tmp);
            println!("name {name}");
        }
        // Item 3: read a file (maybe evicted) through the coordinator, with its flags before and after.
        "read" => {
            let p = arg(2);
            println!("before {}", flags(&p));
            let (r, ms) = coord_read(&p);
            match r {
                Ok(b) => println!("coord_read ok bytes={} ms={ms:.1}", b.len()),
                Err(e) => println!("coord_read error {e} ms={ms:.1}"),
            }
            println!("after {}", flags(&p));
        }
        // Item 3, plain read without the coordinator (what a stray read does on a dataless file).
        "plainread" => {
            let p = arg(2);
            println!("before {}", flags(&p));
            let t = Instant::now();
            match std::fs::read(&p) {
                Ok(b) => println!("plain_read ok bytes={} ms={:.1}", b.len(), t.elapsed().as_secs_f64() * 1000.0),
                Err(e) => println!("plain_read error {e} (raw {:?}) ms={:.1}", e.raw_os_error(), t.elapsed().as_secs_f64() * 1000.0),
            }
            println!("after {}", flags(&p));
        }
        "flags" => println!("{}", flags(&arg(2))),
        // Item 1 again, without listing the iCloud Drive root: make, write, read and list one subfolder.
        "sub" => {
            let dir = arg(2);
            let t = Instant::now();
            println!("mkdir {:?}", std::fs::create_dir_all(&dir).map_err(|e| e.to_string()));
            let f = dir.join(format!("sub-{}.json", rand8()));
            println!("write {:?}", std::fs::write(&f, b"{}").map_err(|e| e.to_string()));
            println!("read {:?}", std::fs::read(&f).map(|b| b.len()).map_err(|e| e.to_string()));
            println!("list {:?} ms={:.1}", std::fs::read_dir(&dir).map(|d| d.count()).map_err(|e| e.to_string()), t.elapsed().as_secs_f64() * 1000.0);
        }
        // Item 4: make n small files, then time a listing (names and sizes, as the worker does).
        "make" => {
            let (dir, n) = (arg(2), args.get(3).and_then(|s| s.parse::<usize>().ok()).unwrap_or(0));
            std::fs::create_dir_all(&dir).unwrap();
            let t = Instant::now();
            for i in 0..n {
                std::fs::write(dir.join(format!("r.{i}.{}.json", rand8())), format!("{{\"n\":{i}}}")).unwrap();
            }
            println!("make n={n} ms={:.0}", t.elapsed().as_secs_f64() * 1000.0);
        }
        "list" => {
            let dir = arg(2);
            for round in 0..3 {
                let t = Instant::now();
                let mut n = 0;
                let mut bytes = 0u64;
                for e in std::fs::read_dir(&dir).unwrap().flatten() {
                    if let Ok(m) = e.metadata() {
                        bytes += m.len();
                        n += 1;
                    }
                }
                println!("list round={round} n={n} bytes={bytes} ms={:.1}", t.elapsed().as_secs_f64() * 1000.0);
            }
        }
        "uploaded" => {
            let dir = arg(2);
            let (mut yes, mut no, mut unknown) = (0, 0, 0);
            for e in std::fs::read_dir(&dir).unwrap().flatten() {
                match uploaded(&e.path()) {
                    Some(true) => yes += 1,
                    Some(false) => no += 1,
                    None => unknown += 1,
                }
            }
            println!("uploaded yes={yes} no={no} unknown={unknown}");
        }
        // Item 5: the identity facts of a file: gethostuuid (hash prefix only), device, inode, birth time.
        "ident" => {
            let p = arg(2);
            let mut id = [0u8; 16];
            let ts = libc::timespec { tv_sec: 5, tv_nsec: 0 };
            // SAFETY: a 16-byte buffer and a valid timespec.
            let r = unsafe { libc::gethostuuid(id.as_mut_ptr(), &ts) };
            let host = if r == 0 { hex(&Sha256::digest(id))[..12].to_string() } else { format!("error {}", std::io::Error::last_os_error()) };
            let c = CString::new(p.as_os_str().as_bytes()).unwrap();
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            // SAFETY: valid path and buffer.
            unsafe { libc::stat(c.as_ptr(), &mut st) };
            println!("ident host={host} dev={} ino={} birth={}.{:09}", st.st_dev, st.st_ino, st.st_birthtime, st.st_birthtime_nsec);
        }
        _ => println!("usage: spike17 tcc|coord|read|plainread|flags|make|list|uploaded|ident ..."),
    }
}
