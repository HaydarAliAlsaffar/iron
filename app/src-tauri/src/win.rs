//! Windows-only helpers: the agent's local socket (AF_UNIX through Winsock, Windows 10 1803 and
//! later), the peer checks that go with it, Claude's process tree (a job object), and the user name.
//!
//! Who can connect to the agent socket on Windows: the socket file lives in Iron's data folder under
//! %LOCALAPPDATA%, which only this user (and SYSTEM and Administrators) can open, and every
//! connection's peer process must run as this same user (its token's SID, read through the peer pid
//! that SIO_AF_UNIX_GETPEERPID gives). Web pages cannot reach an AF_UNIX socket at all.

use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE, STILL_ACTIVE};
use windows::Win32::Networking::WinSock as ws;
use windows::Win32::Security::{EqualSid, GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
use windows::Win32::System::JobObjects::{AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE};
use windows::Win32::System::Threading::{GetCurrentProcess, GetExitCodeProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA, PROCESS_TERMINATE};

// ---- the socket ----

fn startup() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let mut data = ws::WSADATA::default();
        // SAFETY: a valid out struct; version 2.2.
        let _ = unsafe { ws::WSAStartup(0x0202, &mut data) };
    });
}

fn last_err() -> io::Error {
    // SAFETY: a plain call that reads this thread's last Winsock error.
    io::Error::from_raw_os_error(unsafe { ws::WSAGetLastError() }.0)
}

/// One socket, closed when its last handle goes (as a Unix fd and its dups).
struct Sock(ws::SOCKET);

impl Drop for Sock {
    fn drop(&mut self) {
        // SAFETY: this handle owns the socket; nothing uses it after the last Arc goes.
        unsafe { ws::closesocket(self.0) };
    }
}

fn addr(path: &Path) -> io::Result<(ws::SOCKADDR_UN, i32)> {
    let s = path.to_str().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path is not UTF-8"))?;
    let mut a = ws::SOCKADDR_UN { sun_family: ws::ADDRESS_FAMILY(ws::AF_UNIX), sun_path: [0; 108] };
    if s.len() >= a.sun_path.len() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "path too long"));
    }
    for (d, b) in a.sun_path.iter_mut().zip(s.bytes()) {
        *d = b as i8;
    }
    Ok((a, std::mem::size_of::<ws::SOCKADDR_UN>() as i32))
}

fn new_sock() -> io::Result<Sock> {
    startup();
    // SAFETY: plain arguments; the result is checked.
    let s = unsafe { ws::socket(ws::AF_UNIX as i32, ws::SOCK_STREAM, 0) }.map_err(|_| last_err())?;
    Ok(Sock(s))
}

fn check(r: i32) -> io::Result<()> {
    if r == ws::SOCKET_ERROR {
        Err(last_err())
    } else {
        Ok(())
    }
}

fn set_nb(s: ws::SOCKET, on: bool) -> io::Result<()> {
    let mut v: u32 = on as u32;
    // SAFETY: a live socket and a valid argument.
    check(unsafe { ws::ioctlsocket(s, ws::FIONBIO, &mut v) })
}

/// A listening AF_UNIX socket.
pub struct UnixListener(Sock);

impl UnixListener {
    pub fn bind(path: &Path) -> io::Result<UnixListener> {
        let s = new_sock()?;
        let (a, len) = addr(path)?;
        // SAFETY: a live socket and a filled address of the given length.
        check(unsafe { ws::bind(s.0, (&a as *const ws::SOCKADDR_UN).cast(), len) })?;
        // SAFETY: a live, bound socket.
        check(unsafe { ws::listen(s.0, 8) })?;
        Ok(UnixListener(s))
    }

    pub fn accept(&self) -> io::Result<(UnixStream, ())> {
        // SAFETY: a live listening socket; no address is asked for.
        let s = unsafe { ws::accept(self.0 .0, None, None) }.map_err(|_| last_err())?;
        Ok((UnixStream(Arc::new(Sock(s))), ()))
    }

    pub fn set_nonblocking(&self, on: bool) -> io::Result<()> {
        set_nb(self.0 .0, on)
    }
}

/// A connected AF_UNIX socket. `try_clone` hands out another handle to the same socket.
#[derive(Clone)]
pub struct UnixStream(Arc<Sock>);

impl UnixStream {
    pub fn connect(path: &Path) -> io::Result<UnixStream> {
        let s = new_sock()?;
        let (a, len) = addr(path)?;
        // SAFETY: a live socket and a filled address of the given length.
        check(unsafe { ws::connect(s.0, (&a as *const ws::SOCKADDR_UN).cast(), len) })?;
        Ok(UnixStream(Arc::new(s)))
    }

    fn raw(&self) -> ws::SOCKET {
        self.0 .0
    }

    pub fn try_clone(&self) -> io::Result<UnixStream> {
        Ok(self.clone())
    }

    pub fn set_nonblocking(&self, on: bool) -> io::Result<()> {
        set_nb(self.raw(), on)
    }

    fn timeout(&self, opt: i32, t: Option<Duration>) -> io::Result<()> {
        let ms: u32 = t.map_or(0, |d| d.as_millis().clamp(1, u32::MAX as u128) as u32);
        // SAFETY: a live socket and a 4-byte DWORD value, as SO_RCVTIMEO and SO_SNDTIMEO take.
        check(unsafe { ws::setsockopt(self.raw(), ws::SOL_SOCKET, opt, Some(&ms.to_ne_bytes())) })
    }

    pub fn set_read_timeout(&self, t: Option<Duration>) -> io::Result<()> {
        self.timeout(ws::SO_RCVTIMEO, t)
    }

    pub fn set_write_timeout(&self, t: Option<Duration>) -> io::Result<()> {
        self.timeout(ws::SO_SNDTIMEO, t)
    }

    pub fn shutdown(&self, how: Shutdown) -> io::Result<()> {
        let h = match how {
            Shutdown::Read => ws::SD_RECEIVE,
            Shutdown::Write => ws::SD_SEND,
            Shutdown::Both => ws::SD_BOTH,
        };
        // SAFETY: a live socket.
        check(unsafe { ws::shutdown(self.raw(), h) })
    }

    /// The pid of the process at the other end.
    /// Why the peer check failed, for the log: the ioctl's answer and the user check.
    pub fn peer_debug(&self) -> String {
        let mut pid: u32 = 0;
        let mut got: u32 = 0;
        // SAFETY: as in peer_pid.
        let r = unsafe { ws::WSAIoctl(self.raw(), ws::SIO_AF_UNIX_GETPEERPID, None, 0, Some((&mut pid as *mut u32).cast()), 4, &mut got, None, None) };
        let e = if r != 0 { last_err().to_string() } else { String::new() };
        let opened = open(pid, PROCESS_QUERY_LIMITED_INFORMATION).is_some();
        format!("ioctl {r} {e} got {got} pid {pid} opened {opened} same {}", pid > 0 && same_user(pid))
    }

    pub fn peer_pid(&self) -> Option<u32> {
        let mut pid: u32 = 0;
        let mut got: u32 = 0;
        // SAFETY: a live socket; the out buffer is a u32, as SIO_AF_UNIX_GETPEERPID fills.
        let r = unsafe { ws::WSAIoctl(self.raw(), ws::SIO_AF_UNIX_GETPEERPID, None, 0, Some((&mut pid as *mut u32).cast()), 4, &mut got, None, None) };
        // Windows fills the pid but may leave the byte count at 0 (seen on Windows 11, 15/12/26).
        let _ = got;
        (r == 0 && pid > 0).then_some(pid)
    }

    /// Has the other end hung up? A readable socket whose peek reads 0 bytes is closed.
    pub fn hung_up(&self) -> bool {
        let mut p = ws::WSAPOLLFD { fd: self.raw(), events: ws::POLLRDNORM, revents: ws::WSAPOLL_EVENT_FLAGS(0) };
        // SAFETY: one valid pollfd; a zero timeout never blocks.
        let n = unsafe { ws::WSAPoll(&mut p, 1, 0) };
        if n < 0 {
            return true;
        }
        if n == 0 {
            return false;
        }
        if p.revents.0 & (ws::POLLHUP.0 | ws::POLLERR.0 | ws::POLLNVAL.0) != 0 {
            return true;
        }
        let mut b = [0u8; 1];
        // SAFETY: a live socket, a 1-byte buffer; MSG_PEEK leaves the byte in place.
        let r = unsafe { ws::recv(self.raw(), &mut b, ws::MSG_PEEK) };
        r == 0
    }
}

fn io_read(s: ws::SOCKET, buf: &mut [u8]) -> io::Result<usize> {
    let n = buf.len().min(i32::MAX as usize);
    // SAFETY: a live socket and a buffer of at least `n` bytes.
    let r = unsafe { ws::recv(s, &mut buf[..n], ws::SEND_RECV_FLAGS(0)) };
    if r < 0 {
        Err(last_err())
    } else {
        Ok(r as usize)
    }
}

fn io_write(s: ws::SOCKET, buf: &[u8]) -> io::Result<usize> {
    let n = buf.len().min(i32::MAX as usize);
    // SAFETY: a live socket and a buffer of at least `n` bytes.
    let r = unsafe { ws::send(s, &buf[..n], ws::SEND_RECV_FLAGS(0)) };
    if r < 0 {
        Err(last_err())
    } else {
        Ok(r as usize)
    }
}

impl Read for UnixStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        io_read(self.raw(), buf)
    }
}
impl Read for &UnixStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        io_read(self.raw(), buf)
    }
}
impl Write for UnixStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        io_write(self.raw(), buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl Write for &UnixStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        io_write(self.raw(), buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

// ---- processes and users ----

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: we own this handle.
        let _ = unsafe { CloseHandle(self.0) };
    }
}
// SAFETY: a kernel handle may be used and closed from any thread.
unsafe impl Send for Handle {}

fn open(pid: u32, access: windows::Win32::System::Threading::PROCESS_ACCESS_RIGHTS) -> Option<Handle> {
    // SAFETY: plain arguments; the handle is checked and closed by Handle.
    unsafe { OpenProcess(access, false, pid) }.ok().map(Handle)
}

/// The SID bytes of the user a process token runs as.
fn token_user(proc_: HANDLE) -> Option<Vec<u8>> {
    let mut tok = HANDLE::default();
    // SAFETY: a live process handle and an out handle.
    unsafe { OpenProcessToken(proc_, TOKEN_QUERY, &mut tok) }.ok()?;
    let tok = Handle(tok);
    let mut need = 0u32;
    // SAFETY: a size query (no buffer); it fails with the size we need.
    let _ = unsafe { GetTokenInformation(tok.0, TokenUser, None, 0, &mut need) };
    if need == 0 || need > 4096 {
        return None;
    }
    let mut buf = vec![0u8; need as usize];
    // SAFETY: a buffer of exactly the size asked for.
    unsafe { GetTokenInformation(tok.0, TokenUser, Some(buf.as_mut_ptr().cast()), need, &mut need) }.ok()?;
    Some(buf)
}

/// Does process `pid` run as the same user as Iron?
pub fn same_user(pid: u32) -> bool {
    let Some(p) = open(pid, PROCESS_QUERY_LIMITED_INFORMATION) else { return false };
    // SAFETY: the pseudo handle of our own process needs no closing.
    let (Some(a), Some(b)) = (token_user(p.0), token_user(unsafe { GetCurrentProcess() })) else { return false };
    // SAFETY: both buffers hold a TOKEN_USER written by GetTokenInformation; its Sid points inside them.
    unsafe {
        let ta = &*(a.as_ptr() as *const TOKEN_USER);
        let tb = &*(b.as_ptr() as *const TOKEN_USER);
        EqualSid(ta.User.Sid, tb.User.Sid).is_ok()
    }
}

/// Is process `pid` still running?
pub fn alive(pid: u32) -> bool {
    let Some(p) = open(pid, PROCESS_QUERY_LIMITED_INFORMATION) else { return false };
    let mut code = 0u32;
    // SAFETY: a live handle and an out value.
    unsafe { GetExitCodeProcess(p.0, &mut code) }.is_ok() && code == STILL_ACTIVE.0 as u32
}

/// This user's login name (GetUserNameW).
pub fn user_name() -> Option<String> {
    let mut buf = [0u16; 257];
    let mut len = buf.len() as u32;
    // SAFETY: a buffer and its length in characters.
    unsafe { windows::Win32::System::WindowsProgramming::GetUserNameW(Some(PWSTR(buf.as_mut_ptr())), &mut len) }.ok()?;
    let n = (len as usize).saturating_sub(1).min(buf.len());
    OsString::from_wide(&buf[..n]).into_string().ok()
}

/// Job objects of the children Iron started, by the child's pid. Every process the child starts
/// stays in its job, so one kill ends the whole tree (Windows has no process groups to kill).
static JOBS: Mutex<Vec<(u32, Handle)>> = Mutex::new(Vec::new());

/// Put child `pid` (just spawned) in a new job object that kills its whole tree when closed.
pub fn adopt(pid: u32) -> bool {
    // SAFETY: a new unnamed job; checked below.
    let Ok(job) = (unsafe { CreateJobObjectW(None, windows::core::PCWSTR::null()) }) else { return false };
    let job = Handle(job);
    let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: a live job and a struct of the size passed.
    let _ = unsafe { SetInformationJobObject(job.0, JobObjectExtendedLimitInformation, (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(), std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32) };
    let Some(p) = open(pid, PROCESS_SET_QUOTA | PROCESS_TERMINATE) else { return false };
    // SAFETY: two live handles.
    if unsafe { AssignProcessToJobObject(job.0, p.0) }.is_err() {
        return false;
    }
    JOBS.lock().unwrap_or_else(|e| e.into_inner()).push((pid, job));
    true
}

/// Kill child `pid` and everything it started (its job). Closing the job also kills it.
pub fn kill_tree(pid: u32) {
    let job = {
        let mut g = JOBS.lock().unwrap_or_else(|e| e.into_inner());
        g.iter().position(|(p, _)| *p == pid).map(|i| g.remove(i).1)
    };
    match job {
        // SAFETY: a live job handle we own.
        Some(j) => {
            let _ = unsafe { TerminateJobObject(j.0, 1) };
        }
        None => {
            if let Some(p) = open(pid, PROCESS_TERMINATE) {
                // SAFETY: a live process handle.
                let _ = unsafe { windows::Win32::System::Threading::TerminateProcess(p.0, 1) };
            }
        }
    }
}

/// Is process `pid` in the job of Iron's child `leader` (that is, started by it or under it)?
pub fn in_tree(leader: u32, pid: u32) -> bool {
    let g = JOBS.lock().unwrap_or_else(|e| e.into_inner());
    let Some((_, job)) = g.iter().find(|(p, _)| *p == leader) else { return false };
    let Some(p) = open(pid, PROCESS_QUERY_LIMITED_INFORMATION) else { return false };
    let mut r = windows::core::BOOL(0);
    // SAFETY: two live handles and an out value.
    unsafe { IsProcessInJob(p.0, Some(job.0), &mut r) }.is_ok() && r.as_bool()
}

/// A path as a NUL-terminated wide string.
pub fn wide(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

/// `iron.exe --mcp-bridge <socket>`: Claude Code's MCP stdio, piped to Iron's agent socket (the
/// Windows stand-in for macOS's `/usr/bin/nc -U <socket>`). Returns the exit code.
pub fn mcp_bridge(sock: &Path) -> i32 {
    let Ok(s) = UnixStream::connect(sock) else { return 1 };
    let Ok(mut up) = s.try_clone() else { return 1 };
    let t = std::thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        let _ = io::copy(&mut stdin, &mut up);
        let _ = up.shutdown(Shutdown::Write);
    });
    let mut down = s;
    let mut out = io::stdout().lock();
    let mut buf = [0u8; 16 * 1024];
    loop {
        match down.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if out.write_all(&buf[..n]).and_then(|()| out.flush()).is_err() {
                    break;
                }
            }
        }
    }
    drop(t);
    0
}

// ---- Downloads: file identity, Mark of the Web, open, reveal, Recycle Bin ----

/// The identity of an open file: (file index, volume serial). Same pair means the same file.
pub fn file_id(f: &std::fs::File) -> Option<(u64, u64)> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION};
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is open for the call.
    unsafe { GetFileInformationByHandle(HANDLE(f.as_raw_handle()), &mut info) }.ok()?;
    Some((((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64, info.dwVolumeSerialNumber as u64))
}

/// Open `path` itself for reading: a link or junction is opened as the link, never followed.
pub fn open_no_follow(path: &Path) -> io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT};
    std::fs::OpenOptions::new().read(true).custom_flags((FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS).0).open(path)
}

/// The identity of the file at `path` itself (links not followed).
pub fn path_id(path: &Path) -> Option<(u64, u64)> {
    open_no_follow(path).ok().and_then(|f| file_id(&f))
}

fn zone_stream(path: &Path) -> std::path::PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(":Zone.Identifier");
    s.into()
}

/// The file has a Mark of the Web (an internet zone note that Windows checks before it runs the file).
pub fn has_motw(path: &Path) -> bool {
    std::fs::read_to_string(zone_stream(path)).map(|t| t.lines().any(|l| l.trim().starts_with("ZoneId=") && l.trim() != "ZoneId=0")).unwrap_or(false)
}

/// Make sure the file has a Mark of the Web (zone 3, internet). Ok(true) if it was there already.
/// Fails on a drive without alternate streams (FAT); downloads then fail closed.
pub fn ensure_motw(path: &Path) -> Result<bool, String> {
    if has_motw(path) {
        return Ok(true);
    }
    std::fs::write(zone_stream(path), "[ZoneTransfer]\r\nZoneId=3\r\n").map_err(|e| format!("no Mark of the Web: {e}"))?;
    if has_motw(path) { Ok(false) } else { Err("the Mark of the Web did not stick".into()) }
}

/// `path` without the `\\?\` prefix that canonicalize adds: the shell calls refuse it.
fn plain(path: &Path) -> std::path::PathBuf {
    let s = path.to_string_lossy();
    match s.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}").into(),
        None => s.strip_prefix(r"\\?\").map(Into::into).unwrap_or_else(|| path.to_path_buf()),
    }
}

/// Open the file with its default app. Windows checks the Mark of the Web (SmartScreen) first.
pub fn shell_open(path: &Path) -> Result<(), String> {
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let p = wide(&plain(path));
    let verb = wide(Path::new("open"));
    // SAFETY: both strings end in a zero and live across the call.
    let r = unsafe { ShellExecuteW(None, PCWSTR(verb.as_ptr()), PCWSTR(p.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    if r.0 as isize > 32 { Ok(()) } else { Err("Windows could not open the file".into()) }
}

/// Show the file selected in a File Explorer window.
pub fn reveal(path: &Path) -> Result<(), String> {
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::{ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems};
    let p = wide(&plain(path));
    // SAFETY: the path ends in a zero; the item list is freed after use.
    unsafe {
        let item = ILCreateFromPathW(PCWSTR(p.as_ptr()));
        if item.is_null() {
            return Err("the file is gone or was moved".into());
        }
        let r = SHOpenFolderAndSelectItems(item, None, 0);
        ILFree(Some(item));
        r.map_err(|e| e.to_string())
    }
}

/// Move the file to the Recycle Bin (never a plain delete), with no Windows dialogs.
pub fn trash(path: &Path) -> Result<(), String> {
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::{SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FO_DELETE, SHFILEOPSTRUCTW};
    // The list of names ends in two zeros.
    let mut from = wide(&plain(path));
    from.push(0);
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI).0 as u16,
        ..Default::default()
    };
    // SAFETY: `from` lives across the call.
    let r = unsafe { SHFileOperationW(&mut op) };
    if r == 0 && !op.fAnyOperationsAborted.as_bool() && !path.exists() { Ok(()) } else { Err("the file could not go to the Recycle Bin".into()) }
}

/// A file's attributes and creation time, read by name without opening it (an AF_UNIX socket file
/// cannot be opened). Links are not followed.
pub fn attrs(path: &Path) -> io::Result<(u32, u64)> {
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{GetFileAttributesExW, GetFileExInfoStandard, WIN32_FILE_ATTRIBUTE_DATA};
    let p = wide(path);
    let mut d = WIN32_FILE_ATTRIBUTE_DATA::default();
    // SAFETY: the path ends in a zero; `d` is the right struct for GetFileExInfoStandard.
    unsafe { GetFileAttributesExW(PCWSTR(p.as_ptr()), GetFileExInfoStandard, &mut d as *mut _ as *mut _) }.map_err(io::Error::from)?;
    let created = (u64::from(d.ftCreationTime.dwHighDateTime) << 32) | u64::from(d.ftCreationTime.dwLowDateTime);
    Ok((d.dwFileAttributes, created))
}

/// Delete a file by name, without opening it first (works on an AF_UNIX socket file).
pub fn unlink(path: &Path) -> io::Result<()> {
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::DeleteFileW;
    let p = wide(path);
    // SAFETY: the path ends in a zero.
    unsafe { DeleteFileW(PCWSTR(p.as_ptr())) }.map_err(io::Error::from)
}

/// `%TEMP%\\Iron\\<16 hex>`: a socket folder for data folder `data` (its path hashed, so profiles and
/// copies do not meet). Made if missing. The user's Temp folder is private to the user.
pub fn sock_dir(data: &Path) -> std::path::PathBuf {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in data.to_string_lossy().to_lowercase().bytes() {
        h = (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3);
    }
    let d = std::env::temp_dir().join("Iron").join(format!("{h:016x}"));
    let _ = std::fs::create_dir_all(&d);
    d
}

/// This copy's agent socket, found without Tauri (the bridge runs before any app starts): the data
/// folder is %APPDATA%\<identifier>, and the identifier follows the exe's name ("Iron Dev" is the
/// test copy, app.iron.dev; anything else is daily Iron, app.iron.browser).
pub fn own_socket() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let id = if exe.file_stem()?.to_string_lossy().eq_ignore_ascii_case("Iron Dev") { "app.iron.dev" } else { "app.iron.browser" };
    let data = std::path::PathBuf::from(std::env::var_os("APPDATA")?).join(id);
    Some(sock_dir(&data).join("agent.sock"))
}

/// The peer check's details, for the log.
pub fn peer_why(s: &UnixStream) -> String {
    s.peer_debug()
}

// ---- Upload folders: real paths of open handles, the folder picker, a plain alert ----

/// The real path of an open file or folder, from its handle (links already resolved by Windows),
/// as a plain disk path when it is one (C:\...), else as Windows gives it.
pub fn final_path(f: &std::fs::File) -> Option<std::path::PathBuf> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Storage::FileSystem::{GetFinalPathNameByHandleW, FILE_NAME_NORMALIZED};
    let mut buf = vec![0u16; 1024];
    loop {
        // SAFETY: the handle is open for the call; the buffer is ours.
        let n = unsafe { GetFinalPathNameByHandleW(HANDLE(f.as_raw_handle()), &mut buf, FILE_NAME_NORMALIZED) } as usize;
        if n == 0 || n > 32_768 {
            return None;
        }
        if n < buf.len() {
            let s = OsString::from_wide(&buf[..n]);
            let s = s.to_string_lossy();
            let b = s.as_bytes();
            let plain = s.strip_prefix(r"\\?\").filter(|r| r.len() >= 3 && r.as_bytes()[1] == b':' && r.as_bytes()[2] == b'\\');
            return Some(std::path::PathBuf::from(plain.unwrap_or(if b.is_empty() { return None } else { &s })));
        }
        buf.resize(n + 1, 0);
    }
}

/// A disk path in the \\?\ form, so Windows takes every name as it is (no dropped trailing dots or
/// spaces, no CON or NUL device). Other paths are left as they are.
pub fn verbatim(p: &Path) -> std::path::PathBuf {
    let s = p.as_os_str().to_string_lossy();
    let b = s.as_bytes();
    if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\' {
        let mut v = OsString::from(r"\\?\");
        v.push(p.as_os_str());
        v.into()
    } else {
        p.to_path_buf()
    }
}

/// The Windows folder picker, opened at `at`, over `owner`. None if Ali cancels. Any thread: it
/// sets up COM for itself (single-threaded, as the picker needs).
pub fn choose_folder(owner: Option<isize>, at: &Path, title: &str) -> Option<std::path::PathBuf> {
    use windows::core::HSTRING;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
    use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, IShellItem, SHCreateItemFromParsingName, FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, SIGDN_FILESYSPATH};
    // SAFETY: COM calls on this thread after its own init; every string is owned for the call.
    unsafe {
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).is_ok();
        let r = (|| -> Option<std::path::PathBuf> {
            let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
            let o = d.GetOptions().ok()?;
            d.SetOptions(o | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST).ok()?;
            let _ = d.SetTitle(&HSTRING::from(title));
            if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(at.as_os_str()), None) {
                let _ = d.SetFolder(&item);
            }
            d.Show(owner.map(|h| HWND(h as *mut _))).ok()?;
            let item = d.GetResult().ok()?;
            let p = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let path = OsString::from_wide(p.as_wide());
            CoTaskMemFree(Some(p.0 as *const _));
            Some(path.into())
        })();
        if init {
            CoUninitialize();
        }
        r
    }
}

/// A plain alert with an OK button over `owner`. Waits for Ali.
pub fn alert(owner: Option<isize>, title: &str, text: &str) {
    use windows::core::HSTRING;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONWARNING, MB_OK};
    // SAFETY: owned strings for the call.
    unsafe { MessageBoxW(owner.map(|h| HWND(h as *mut _)), &HSTRING::from(text), &HSTRING::from(title), MB_OK | MB_ICONWARNING) };
}

// ---- Passwords (winpw.rs): DPAPI, Windows Hello, random bytes, clipboard, file picker ----

/// Seal `data` with DPAPI for this Windows user, with `entropy` (needed again to open it).
pub fn protect(data: &[u8], entropy: &[u8]) -> Option<Vec<u8>> {
    dpapi(data, entropy, true)
}

/// Open a DPAPI blob made by `protect` with the same entropy.
pub fn unprotect(blob: &[u8], entropy: &[u8]) -> Option<Vec<u8>> {
    dpapi(blob, entropy, false)
}

fn dpapi(data: &[u8], entropy: &[u8], seal: bool) -> Option<Vec<u8>> {
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB};
    let input = CRYPT_INTEGER_BLOB { cbData: u32::try_from(data.len()).ok()?, pbData: data.as_ptr() as *mut u8 };
    let ent = CRYPT_INTEGER_BLOB { cbData: u32::try_from(entropy.len()).ok()?, pbData: entropy.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB::default();
    // SAFETY: the input blobs point at live slices for the call; the output is freed with LocalFree.
    unsafe {
        let r = if seal {
            CryptProtectData(&input, windows::core::PCWSTR::null(), Some(&ent), None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        } else {
            CryptUnprotectData(&input, None, Some(&ent), None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        };
        r.ok()?;
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        std::ptr::write_bytes(out.pbData, 0, out.cbData as usize);
        let _ = LocalFree(Some(HLOCAL(out.pbData as *mut _)));
        Some(v)
    }
}

/// Fill `buf` from the system's random source.
pub fn random(buf: &mut [u8]) -> Option<()> {
    use windows::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};
    // SAFETY: the buffer is ours for the call.
    unsafe { BCryptGenRandom(None, buf, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }.ok().ok()
}

/// Windows Hello over `owner` with `text`. Ok(true) passed, Ok(false) cancelled or failed, Err(())
/// Hello is not set up or not available. Waits for Ali, so never on the main thread.
pub fn hello(owner: Option<isize>, text: &str) -> Result<bool, ()> {
    use windows::core::HSTRING;
    use windows::Security::Credentials::UI::{UserConsentVerificationResult, UserConsentVerifier, UserConsentVerifierAvailability};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
    use windows::Win32::System::WinRT::IUserConsentVerifierInterop;
    // SAFETY: COM set up for this thread first; the window handle is only passed on.
    unsafe {
        let init = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let r = (|| -> Result<bool, ()> {
            let avail = UserConsentVerifier::CheckAvailabilityAsync().map_err(|_| ())?.join().map_err(|_| ())?;
            if avail != UserConsentVerifierAvailability::Available {
                return Err(());
            }
            let interop = windows::core::factory::<UserConsentVerifier, IUserConsentVerifierInterop>().map_err(|_| ())?;
            // The async type comes from the WinRT call of the same name, so Iron need not name it.
            fn for_window<T: windows::core::Interface>(i: &IUserConsentVerifierInterop, h: HWND, m: &HSTRING, _: fn(&HSTRING) -> windows::core::Result<T>) -> windows::core::Result<T> {
                // SAFETY: a plain COM call; the window handle is only passed on.
                unsafe { i.RequestVerificationForWindowAsync::<T>(h, m) }
            }
            let op = for_window(&interop, HWND(owner.unwrap_or(0) as *mut _), &HSTRING::from(text), UserConsentVerifier::RequestVerificationAsync).map_err(|_| ())?;
            Ok(op.join().map_err(|_| ())? == UserConsentVerificationResult::Verified)
        })();
        if init {
            CoUninitialize();
        }
        r
    }
}

/// Put `text` on the clipboard, marked so Windows clipboard history and cloud sync skip it. Returns
/// the clipboard's change number after the copy.
pub fn clip_secret(text: &str) -> Option<u32> {
    use windows::core::w;
    use windows::Win32::Foundation::{HANDLE, HGLOBAL};
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, GetClipboardSequenceNumber, OpenClipboard, RegisterClipboardFormatW, SetClipboardData};
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    const CF_UNICODETEXT: u32 = 13;
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: the clipboard is opened and closed here; the memory handed to it belongs to it after.
    unsafe {
        OpenClipboard(None).ok()?;
        let r = (|| -> Option<()> {
            EmptyClipboard().ok()?;
            let put = |fmt: u32, bytes: &[u8]| -> Option<()> {
                let h: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1)).ok()?;
                let p = GlobalLock(h) as *mut u8;
                if p.is_null() {
                    return None;
                }
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
                let _ = GlobalUnlock(h);
                SetClipboardData(fmt, Some(HANDLE(h.0))).ok().map(|_| ())
            };
            let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
            put(CF_UNICODETEXT, bytes)?;
            // Documented markers: keep it out of clipboard history and cloud clipboard.
            let zero = 0u32.to_ne_bytes();
            for name in [w!("ExcludeClipboardContentFromMonitorProcessing"), w!("CanIncludeInClipboardHistory"), w!("CanUploadToCloudClipboard")] {
                let f = RegisterClipboardFormatW(name);
                if f != 0 {
                    let _ = put(f, &zero);
                }
            }
            Some(())
        })();
        let _ = CloseClipboard();
        let seq = GetClipboardSequenceNumber();
        let mut wide = wide;
        wide.iter_mut().for_each(|c| *c = 0);
        r.map(|()| seq)
    }
}

/// Empty the clipboard if nothing changed it since `seq` (the copy Iron made).
pub fn clip_clear_if(seq: u32) {
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, GetClipboardSequenceNumber, OpenClipboard};
    // SAFETY: plain clipboard calls.
    unsafe {
        if GetClipboardSequenceNumber() != seq || OpenClipboard(None).is_err() {
            return;
        }
        if GetClipboardSequenceNumber() == seq {
            let _ = EmptyClipboard();
        }
        let _ = CloseClipboard();
    }
}

/// The Windows file picker for one file of type `pattern` ("*.csv"), opened at `at`. None if cancelled.
pub fn choose_file(owner: Option<isize>, at: &Path, title: &str, kind: &str, pattern: &str) -> Option<std::path::PathBuf> {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, IShellItem, SHCreateItemFromParsingName, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, SIGDN_FILESYSPATH};
    // SAFETY: as choose_folder.
    unsafe {
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).is_ok();
        let r = (|| -> Option<std::path::PathBuf> {
            let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
            let o = d.GetOptions().ok()?;
            d.SetOptions(o | FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST).ok()?;
            let _ = d.SetTitle(&HSTRING::from(title));
            let (k, p) = (HSTRING::from(kind), HSTRING::from(pattern));
            let spec = [COMDLG_FILTERSPEC { pszName: PCWSTR(k.as_ptr()), pszSpec: PCWSTR(p.as_ptr()) }];
            let _ = d.SetFileTypes(&spec);
            if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(at.as_os_str()), None) {
                let _ = d.SetFolder(&item);
            }
            d.Show(owner.map(|h| HWND(h as *mut _))).ok()?;
            let item = d.GetResult().ok()?;
            let p = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let path = OsString::from_wide(p.as_wide());
            CoTaskMemFree(Some(p.0 as *const _));
            Some(path.into())
        })();
        if init {
            CoUninitialize();
        }
        r
    }
}
