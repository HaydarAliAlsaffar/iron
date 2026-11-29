//! A small zip reader for the verified CRX archive (check n). It checks every entry first and
//! writes nothing until all pass. Refused: absolute paths, `..`, backslashes, links and other
//! non-regular files, encryption, zip64, unknown methods, oversized or lying sizes, CRC
//! mismatch, duplicate names (APFS is case-insensitive). Output: a new 0700 folder, files 0600,
//! opened create_new + O_NOFOLLOW. Any error after writing starts removes the whole folder.
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs::{DirBuilder, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;

pub const MAX_ENTRY: u64 = 16 << 20;
pub const MAX_TOTAL: u64 = 64 << 20;
pub const MAX_ENTRIES: usize = 4000;

#[derive(Debug, Default)]
pub struct Stats {
    pub files: usize,
    pub dirs: usize,
    pub bytes: u64,
    /// Relative path -> SHA-256 of what was written, from the verified zip (for `recheck`).
    pub hashes: BTreeMap<String, [u8; 32]>,
    /// Every folder that should exist: explicit entries and the parents of files.
    pub folders: BTreeSet<String>,
}

struct Entry {
    name: String,
    method: u16,
    crc: u32,
    csize: u64,
    usize: u64,
    data: usize,
    dir: bool,
}

fn u16_at(b: &[u8], i: usize) -> Result<u16, String> {
    b.get(i..i + 2).map(|x| u16::from_le_bytes([x[0], x[1]])).ok_or_else(|| "truncated".into())
}
fn u32_at(b: &[u8], i: usize) -> Result<u32, String> {
    b.get(i..i + 4).map(|x| u32::from_le_bytes([x[0], x[1], x[2], x[3]])).ok_or_else(|| "truncated".into())
}

fn check_name(n: &str) -> Result<bool, String> {
    if n.is_empty() || n.len() > 1024 || n.starts_with('/') || n.contains('\\') || n.contains('\0') || n.contains(':') {
        return Err(format!("bad name {n:?}"));
    }
    let dir = n.ends_with('/');
    let body = n.strip_suffix('/').unwrap_or(n);
    for c in body.split('/') {
        if c.is_empty() || c == "." || c == ".." || c.len() > 255 || c.chars().any(|ch| ch.is_control()) {
            return Err(format!("bad name {n:?}"));
        }
    }
    Ok(dir)
}

fn entries(z: &[u8]) -> Result<Vec<Entry>, String> {
    if z.len() < 22 {
        return Err("too short for a zip".into());
    }
    // End of central directory: the last signature whose comment runs exactly to the end.
    let lo = z.len().saturating_sub(22 + 0xffff);
    let eocd = (lo..=z.len().saturating_sub(22))
        .rev()
        .find(|&i| z[i..i + 4] == [0x50, 0x4b, 0x05, 0x06] && i + 22 + u16_at(z, i + 20).unwrap_or(0xffff) as usize == z.len())
        .ok_or("no end of central directory")?;
    let (disk, cd_disk) = (u16_at(z, eocd + 4)?, u16_at(z, eocd + 6)?);
    let (n_disk, n) = (u16_at(z, eocd + 8)?, u16_at(z, eocd + 10)? as usize);
    let (cd_size, cd_off) = (u32_at(z, eocd + 12)? as usize, u32_at(z, eocd + 16)? as usize);
    if disk != 0 || cd_disk != 0 || n_disk as usize != n || n == 0xffff || cd_off == 0xffff_ffff {
        return Err("multi-disk or zip64".into());
    }
    if n > MAX_ENTRIES || cd_off.checked_add(cd_size).is_none_or(|e| e > eocd) {
        return Err("bad central directory".into());
    }
    let (mut out, mut seen, mut total, mut i) = (vec![], HashSet::new(), 0u64, cd_off);
    for _ in 0..n {
        if u32_at(z, i)? != 0x0201_4b50 {
            return Err("bad central entry".into());
        }
        let host = u16_at(z, i + 4)? >> 8;
        let (flags, method) = (u16_at(z, i + 8)?, u16_at(z, i + 10)?);
        let crc = u32_at(z, i + 16)?;
        let (csize, usize) = (u32_at(z, i + 20)? as u64, u32_at(z, i + 24)? as u64);
        let (nl, el, cl) = (u16_at(z, i + 28)? as usize, u16_at(z, i + 30)? as usize, u16_at(z, i + 32)? as usize);
        let ext = u32_at(z, i + 38)?;
        let loc = u32_at(z, i + 42)? as usize;
        let raw = z.get(i + 46..i + 46 + nl).ok_or("truncated name")?;
        let name = std::str::from_utf8(raw).map_err(|_| "name not UTF-8")?.to_string();
        i += 46 + nl + el + cl;
        if i > eocd {
            return Err("central directory overruns".into());
        }
        let dir = check_name(&name)?;
        if flags & 0x41 != 0 {
            return Err(format!("{name}: encrypted"));
        }
        if csize == 0xffff_ffff || usize == 0xffff_ffff {
            return Err(format!("{name}: zip64"));
        }
        if host == 3 {
            let kind = (ext >> 16) & 0o170000;
            if kind == 0o120000 {
                return Err(format!("{name}: link"));
            }
            if kind != 0 && kind != 0o100000 && kind != 0o040000 {
                return Err(format!("{name}: not a regular file"));
            }
            if (kind == 0o040000) != dir && kind != 0 {
                return Err(format!("{name}: file type and name disagree"));
            }
        }
        if usize > MAX_ENTRY {
            return Err(format!("{name}: entry over {MAX_ENTRY} bytes"));
        }
        total += usize;
        if total > MAX_TOTAL {
            return Err("archive over the total size cap".into());
        }
        match method {
            0 if csize == usize => {}
            8 => {}
            _ => return Err(format!("{name}: method {method} or stored size mismatch")),
        }
        if dir && usize != 0 {
            return Err(format!("{name}: directory with data"));
        }
        if !seen.insert(name.trim_end_matches('/').to_lowercase()) {
            return Err(format!("{name}: duplicate name"));
        }
        // The local header must agree on the name; its data must end before the central directory.
        if u32_at(z, loc)? != 0x0403_4b50 {
            return Err(format!("{name}: bad local header"));
        }
        let (lnl, lel) = (u16_at(z, loc + 26)? as usize, u16_at(z, loc + 28)? as usize);
        if z.get(loc + 30..loc + 30 + lnl) != Some(raw) {
            return Err(format!("{name}: local name differs"));
        }
        let data = loc + 30 + lnl + lel;
        if data as u64 + csize > cd_off as u64 {
            return Err(format!("{name}: data overlaps the central directory"));
        }
        out.push(Entry { name, method, crc, csize, usize, data, dir });
    }
    Ok(out)
}

pub fn unpack(z: &[u8], dest: &Path) -> Result<Stats, String> {
    let list = entries(z)?;
    DirBuilder::new().mode(0o700).create(dest).map_err(|e| format!("output folder: {e}"))?;
    let r = write_all(z, &list, dest);
    if r.is_err() {
        let _ = std::fs::remove_dir_all(dest);
    }
    r
}

fn write_all(z: &[u8], list: &[Entry], dest: &Path) -> Result<Stats, String> {
    let mut st = Stats::default();
    let mut dirs = DirBuilder::new();
    dirs.mode(0o700).recursive(true);
    for e in list {
        let path = dest.join(e.name.trim_end_matches('/'));
        let rel = e.name.trim_end_matches('/').to_string();
        let mut up = Path::new(&rel).parent();
        while let Some(p) = up.filter(|p| !p.as_os_str().is_empty()) {
            st.folders.insert(p.to_string_lossy().to_string());
            up = p.parent();
        }
        if e.dir {
            dirs.create(&path).map_err(|x| format!("{}: {x}", e.name))?;
            st.dirs += 1;
            st.folders.insert(rel);
            continue;
        }
        if let Some(p) = path.parent() {
            dirs.create(p).map_err(|x| format!("{}: {x}", e.name))?;
        }
        let raw = &z[e.data..e.data + e.csize as usize];
        let mut buf = Vec::with_capacity(e.usize as usize);
        if e.method == 8 {
            flate2::read::DeflateDecoder::new(raw).take(e.usize + 1).read_to_end(&mut buf).map_err(|x| format!("{}: {x}", e.name))?;
        } else {
            buf.extend_from_slice(raw);
        }
        if buf.len() as u64 != e.usize {
            return Err(format!("{}: size does not match", e.name));
        }
        if crc32fast::hash(&buf) != e.crc {
            return Err(format!("{}: CRC mismatch", e.name));
        }
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)
            .map_err(|x| format!("{}: {x}", e.name))?;
        f.write_all(&buf).map_err(|x| format!("{}: {x}", e.name))?;
        st.hashes.insert(rel, Sha256::digest(&buf).into());
        st.files += 1;
        st.bytes += buf.len() as u64;
    }
    Ok(st)
}

/// Right before the load: the folder must hold exactly what was unpacked. Same files, same
/// SHA-256, same folders, nothing extra, no links, the folder itself still ours and 0700.
/// This narrows the window between check and load; it cannot close it (Chrome reads some files
/// later, and a same-user program can write to the folder at any time; that is out of scope).
pub fn recheck(dest: &Path, st: &Stats) -> Result<(), String> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let m = std::fs::symlink_metadata(dest).map_err(|e| format!("folder: {e}"))?;
    if !m.file_type().is_dir() || m.permissions().mode() & 0o777 != 0o700 || m.uid() != unsafe { libc::getuid() } {
        return Err("folder replaced or opened up".into());
    }
    let (mut files, mut folders) = (0usize, 0usize);
    fn walk(root: &Path, dir: &Path, st: &Stats, files: &mut usize, folders: &mut usize) -> Result<(), String> {
        for e in std::fs::read_dir(dir).map_err(|e| e.to_string())? {
            let e = e.map_err(|e| e.to_string())?;
            let p = e.path();
            let rel = p.strip_prefix(root).unwrap().to_string_lossy().to_string();
            let t = e.file_type().map_err(|e| e.to_string())?; // does not follow links
            if t.is_dir() {
                if !st.folders.contains(&rel) {
                    return Err(format!("{rel}: folder not in the zip"));
                }
                *folders += 1;
                walk(root, &p, st, files, folders)?;
            } else if t.is_file() {
                let want = st.hashes.get(&rel).ok_or(format!("{rel}: file not in the zip"))?;
                let got: [u8; 32] = Sha256::digest(std::fs::read(&p).map_err(|e| format!("{rel}: {e}"))?).into();
                if got != *want {
                    return Err(format!("{rel}: changed since the check"));
                }
                *files += 1;
            } else {
                return Err(format!("{rel}: link or other non-file"));
            }
        }
        Ok(())
    }
    walk(dest, dest, st, &mut files, &mut folders)?;
    if files != st.hashes.len() || folders != st.folders.len() {
        return Err("files or folders missing".into());
    }
    Ok(())
}

// ---------- refusal cases (cargo test and `measure`) ----------

/// A test zip writer. Each entry: (name, data, unix mode, declared size override, crc override, method).
pub struct Spec<'a> {
    pub name: &'a str,
    pub data: &'a [u8],
    pub mode: u32,
    pub size: Option<u32>,
    pub crc: Option<u32>,
    pub deflate: bool,
    pub flags: u16,
}

impl<'a> Spec<'a> {
    pub fn file(name: &'a str, data: &'a [u8]) -> Self {
        Spec { name, data, mode: 0o100644, size: None, crc: None, deflate: false, flags: 0 }
    }
}

pub fn build(specs: &[Spec]) -> Vec<u8> {
    let (mut out, mut cd) = (vec![], vec![]);
    for s in specs {
        let comp = if s.deflate {
            let mut e = flate2::write::DeflateEncoder::new(vec![], flate2::Compression::default());
            e.write_all(s.data).unwrap();
            e.finish().unwrap()
        } else {
            s.data.to_vec()
        };
        let crc = s.crc.unwrap_or(crc32fast::hash(s.data));
        let usz = s.size.unwrap_or(s.data.len() as u32);
        let method: u16 = if s.deflate { 8 } else { 0 };
        let off = out.len() as u32;
        out.extend(0x0403_4b50u32.to_le_bytes());
        out.extend(20u16.to_le_bytes());
        out.extend(s.flags.to_le_bytes());
        out.extend(method.to_le_bytes());
        out.extend([0u8; 4]);
        out.extend(crc.to_le_bytes());
        out.extend((comp.len() as u32).to_le_bytes());
        out.extend(usz.to_le_bytes());
        out.extend((s.name.len() as u16).to_le_bytes());
        out.extend(0u16.to_le_bytes());
        out.extend(s.name.as_bytes());
        out.extend(&comp);
        cd.extend(0x0201_4b50u32.to_le_bytes());
        cd.extend((3u16 << 8 | 20).to_le_bytes());
        cd.extend(20u16.to_le_bytes());
        cd.extend(s.flags.to_le_bytes());
        cd.extend(method.to_le_bytes());
        cd.extend([0u8; 4]);
        cd.extend(crc.to_le_bytes());
        cd.extend((comp.len() as u32).to_le_bytes());
        cd.extend(usz.to_le_bytes());
        cd.extend((s.name.len() as u16).to_le_bytes());
        cd.extend([0u8; 8]);
        cd.extend((s.mode << 16).to_le_bytes());
        cd.extend(off.to_le_bytes());
        cd.extend(s.name.as_bytes());
    }
    let cd_off = out.len() as u32;
    out.extend(&cd);
    out.extend(0x0605_4b50u32.to_le_bytes());
    out.extend([0u8; 4]);
    out.extend((specs.len() as u16).to_le_bytes());
    out.extend((specs.len() as u16).to_le_bytes());
    out.extend((cd.len() as u32).to_le_bytes());
    out.extend(cd_off.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out
}

pub fn refusal_cases() -> Vec<(&'static str, Vec<u8>)> {
    let ok = Spec::file("manifest.json", b"{}");
    let big = vec![b'a'; (MAX_ENTRY + 1) as usize];
    let bomb = vec![0u8; 4 << 20];
    let mut cases: Vec<(&'static str, Vec<u8>)> = vec![
        ("`..` at the start", build(&[Spec::file("../evil.js", b"x")])),
        ("`..` in the middle", build(&[Spec::file("a/../../evil.js", b"x")])),
        ("absolute path", build(&[Spec::file("/tmp/evil.js", b"x")])),
        ("backslash path", build(&[Spec::file("a\\..\\evil.js", b"x")])),
        ("symbolic link entry", build(&[Spec { mode: 0o120777, ..Spec::file("link", b"/etc/passwd") }])),
        ("fifo entry", build(&[Spec { mode: 0o010644, ..Spec::file("fifo", b"") }])),
        ("entry over the size cap", build(&[Spec::file("big.bin", &big)])),
        ("declared size smaller than the real data (bomb)", build(&[Spec { deflate: true, size: Some(1000), ..Spec::file("bomb.bin", &bomb) }])),
        ("bad CRC", build(&[Spec { crc: Some(1), ..Spec::file("a.js", b"hello") }])),
        ("encrypted flag", build(&[Spec { flags: 1, ..Spec::file("a.js", b"hello") }])),
        ("duplicate name (case only)", build(&[Spec::file("a.js", b"1"), Spec::file("A.js", b"2")])),
        ("empty component", build(&[Spec::file("a//b.js", b"1")])),
    ];
    let good = build(&[ok, Spec::file("b.js", b"2")]);
    cases.push(("truncated archive", good[..good.len() - 5].to_vec()));
    cases.push(("not a zip", b"hello world, not a zip at all".to_vec()));
    cases
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn every_refusal_case_is_refused_and_writes_nothing() {
        let d = crate::sys::tempdir("ziptest").unwrap();
        for (i, (name, z)) in refusal_cases().into_iter().enumerate() {
            let out = d.join(format!("o{i}"));
            assert!(unpack(&z, &out).is_err(), "accepted: {name}");
            assert!(!out.exists(), "wrote something for: {name}");
        }
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 0, "nothing outside the output folders either");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn short_and_cut_inputs_fail_without_panic() {
        let d = crate::sys::tempdir("ziptest").unwrap();
        let good = build(&[Spec::file("a.js", b"hello"), Spec { deflate: true, ..Spec::file("b.js", b"world world") }]);
        for n in 0..good.len() {
            let out = d.join("o");
            assert!(unpack(&good[..n], &out).is_err(), "accepted a cut at {n}");
            assert!(!out.exists());
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn good_zip_unpacks_with_private_modes() {
        let d = crate::sys::tempdir("ziptest").unwrap();
        let z = build(&[
            Spec { mode: 0o040755, ..Spec::file("sub/", b"") },
            Spec { deflate: true, ..Spec::file("sub/x.js", b"hello hello hello") },
            Spec::file("m.json", b"{}"),
        ]);
        let out = d.join("ext");
        let st = unpack(&z, &out).unwrap();
        assert_eq!((st.files, st.dirs), (2, 1));
        assert_eq!(std::fs::read(out.join("sub/x.js")).unwrap(), b"hello hello hello");
        assert_eq!(std::fs::metadata(&out).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(std::fs::metadata(out.join("sub")).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(std::fs::metadata(out.join("m.json")).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(unpack(&z, &out).is_err(), "an existing folder is never reused");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn recheck_catches_a_changed_added_removed_or_linked_file() {
        use std::os::unix::fs::PermissionsExt;
        let d = crate::sys::tempdir("ziptest").unwrap();
        let z = build(&[Spec { deflate: true, ..Spec::file("sub/x.js", b"hello") }, Spec::file("m.json", b"{}")]);
        let fresh = |n: &str| {
            let out = d.join(n);
            let st = unpack(&z, &out).unwrap();
            (out, st)
        };
        let (o, st) = fresh("ok");
        recheck(&o, &st).expect("an untouched folder passes");
        let (o, st) = fresh("changed");
        std::fs::write(o.join("sub/x.js"), b"evil!").unwrap();
        assert!(recheck(&o, &st).is_err(), "changed file");
        let (o, st) = fresh("added");
        std::fs::write(o.join("extra.js"), b"x").unwrap();
        assert!(recheck(&o, &st).is_err(), "added file");
        let (o, st) = fresh("removed");
        std::fs::remove_file(o.join("m.json")).unwrap();
        assert!(recheck(&o, &st).is_err(), "removed file");
        let (o, st) = fresh("linked");
        std::fs::remove_file(o.join("m.json")).unwrap();
        std::os::unix::fs::symlink("/etc/hosts", o.join("m.json")).unwrap();
        assert!(recheck(&o, &st).is_err(), "file swapped for a link");
        let (o, st) = fresh("opened");
        std::fs::set_permissions(&o, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(recheck(&o, &st).is_err(), "folder opened up");
        let (o, st) = fresh("newdir");
        std::fs::create_dir(o.join("more")).unwrap();
        assert!(recheck(&o, &st).is_err(), "added folder");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn real_apple_archive_unpacks() {
        let b = crate::crx::tests::apple_crx();
        let v = crate::crx::verify(&b, crate::crx::EXT_ID).unwrap();
        let d = crate::sys::tempdir("ziptest").unwrap();
        let st = unpack(&b[v.zip_start..], &d.join("ext")).unwrap();
        recheck(&d.join("ext"), &st).expect("recheck of the real archive");
        assert!(st.files > 10 && d.join("ext/manifest.json").exists() && d.join("ext/background.js").exists());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
