//! Reading Apple's iCloud Passwords extension file (Phase 5 step 1): the CRX3 header with its
//! signature rules, and a small zip reader. No OS calls and no disk here: mac/crx.rs passes in
//! the signature check (Security.framework) and writes the files. Patterns from spike 13.
//! Every input is untrusted bytes from the network or the disk; anything odd is refused.
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::io::Read;

/// Apple's iCloud Passwords extension in the Chrome Web Store.
pub const EXT_ID: &str = "pejdijmoenmkgeppbflobdenhhabjlaj";
/// SHA-256 of the Chrome Web Store publisher key (Chromium crx_verifier.cc kPublisherKeyHash).
/// Seen on 26/11/26 as the ECDSA proof of Apple's 3.4.0 CRX (spike 13), so both sources agree.
pub const PUBLISHER_KEY_SHA256: [u8; 32] = [
    0x61, 0xf7, 0xf2, 0xa6, 0xbf, 0xcf, 0x74, 0xcd, 0x0b, 0xc1, 0xfe, 0x24, 0x97, 0xcc, 0x9b, 0x04, 0x25, 0x4c, 0x65, 0x8f, 0x79, 0xf2, 0x14, 0x53, 0x92,
    0x86, 0x7e, 0xa8, 0x36, 0x63, 0x67, 0xcf,
];
/// The real file is about 0.9 MB; anything past this is refused unread.
pub const MAX_CRX: usize = 32 << 20;
const MAX_HEADER: usize = 1 << 18;
/// One unpacked file, all unpacked files together, and the number of entries.
pub const MAX_ENTRY: u64 = 16 << 20;
pub const MAX_TOTAL: u64 = 64 << 20;
pub const MAX_ENTRIES: usize = 4000;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Rsa,
    EcP256,
}

/// A signature check: (kind, key bytes as SecKeyCreateWithData wants them, message, signature).
pub type SigCheck<'a> = &'a dyn Fn(Kind, &[u8], &[u8], &[u8]) -> bool;

/// Chrome's id form: the first 16 bytes of a hash, each nibble as a letter a to p.
pub fn id_text(b: &[u8]) -> String {
    b.iter().flat_map(|x| [(b'a' + (x >> 4)) as char, (b'a' + (x & 15)) as char]).collect()
}

fn varint(b: &[u8], i: &mut usize) -> Result<u64, String> {
    let mut v = 0u64;
    for n in 0..10 {
        let c = *b.get(*i).ok_or("truncated varint")?;
        *i += 1;
        v |= ((c & 0x7f) as u64) << (7 * n);
        if c < 0x80 {
            return Ok(v);
        }
    }
    Err("bad varint".into())
}

/// Protobuf fields as (number, wire type, bytes). Groups and anything truncated are refused.
pub(crate) fn fields(b: &[u8]) -> Result<Vec<(u64, u64, &[u8])>, String> {
    let (mut i, mut out) = (0, vec![]);
    while i < b.len() {
        let tag = varint(b, &mut i)?;
        let (f, w) = (tag >> 3, tag & 7);
        let len = match w {
            0 => {
                let s = i;
                varint(b, &mut i)?;
                out.push((f, w, &b[s..i]));
                continue;
            }
            1 => 8,
            2 => usize::try_from(varint(b, &mut i)?).map_err(|_| "field too long")?,
            5 => 4,
            _ => return Err(format!("wire type {w}")),
        };
        let end = i.checked_add(len).filter(|&e| e <= b.len()).ok_or("truncated field")?;
        out.push((f, w, &b[i..end]));
        i = end;
    }
    Ok(out)
}

/// The one length-delimited field `num`; missing, repeated or another wire type is refused.
pub(crate) fn one<'a>(fs: &[(u64, u64, &'a [u8])], num: u64) -> Result<&'a [u8], String> {
    let m: Vec<_> = fs.iter().filter(|f| f.0 == num).collect();
    match m.as_slice() {
        [(_, 2, v)] => Ok(v),
        _ => Err(format!("field {num} missing, repeated or wrong type")),
    }
}

/// SHA-256 of Apple's developer key (the SubjectPublicKeyInfo in its RSA proof), taken from the
/// 3.4.0 file on 26/11/26. Its first 16 bytes are EXT_ID.
pub const APPLE_KEY_SHA256: [u8; 32] = [
    0xf4, 0x93, 0x89, 0xce, 0x4d, 0xca, 0x64, 0xff, 0x15, 0xbe, 0x13, 0x4d, 0x77, 0x01, 0x9b, 0x09, 0x7a, 0xbe, 0x62, 0x4f, 0xa7, 0x91, 0x72, 0x62, 0x52,
    0x9c, 0xc7, 0x90, 0x3e, 0x86, 0x34, 0x56,
];

/// Check a whole CRX3 file and return where its zip starts. The signed header must name
/// Apple's id before any crypto runs. Only two pinned keys count: Apple's developer key (RSA)
/// and the Web Store publisher key (P-256), each by its full SHA-256. Proofs by any other key
/// are skipped unparsed, so only those two keys ever reach Security.framework. Both must be
/// present and each of their proofs must verify (Chromium's Web Store rule, pinned).
pub fn verify(crx: &[u8], sig: SigCheck) -> Result<usize, String> {
    if crx.len() > MAX_CRX {
        return Err("too big".into());
    }
    if crx.len() < 12 || &crx[..4] != b"Cr24" {
        return Err("not a CRX".into());
    }
    if u32::from_le_bytes([crx[4], crx[5], crx[6], crx[7]]) != 3 {
        return Err("not CRX3".into());
    }
    let hl = u32::from_le_bytes([crx[8], crx[9], crx[10], crx[11]]) as usize;
    if hl > MAX_HEADER || 12 + hl >= crx.len() {
        return Err("bad header size".into());
    }
    let (header, archive) = (&crx[12..12 + hl], &crx[12 + hl..]);
    let hf = fields(header)?;
    let signed = one(&hf, 10000)?;
    let crx_id = one(&fields(signed)?, 1)?;
    if crx_id.len() != 16 {
        return Err("bad crx_id".into());
    }
    let id = id_text(crx_id);
    if id != EXT_ID {
        return Err(format!("wrong id {id}"));
    }
    let msg = signed_message(signed, archive);
    let (mut proofs, mut dev, mut publisher) = (0, false, false);
    for (num, w, v) in &hf {
        let want = match num {
            2 => Kind::Rsa,
            3 => Kind::EcP256,
            _ => continue,
        };
        if *w != 2 {
            return Err("bad proof".into());
        }
        let pf = fields(v)?;
        let (pk, s) = (one(&pf, 1)?, one(&pf, 2)?);
        let h: [u8; 32] = Sha256::digest(pk).into();
        if h != APPLE_KEY_SHA256 && h != PUBLISHER_KEY_SHA256 {
            continue; // not a pinned key: never parsed, never checked, counts for nothing
        }
        let (kind, raw) = parse_spki(pk).ok_or("unknown key format")?;
        if kind != want || !sig(kind, raw, &msg, s) {
            return Err(format!("proof {} does not verify", proofs + 1));
        }
        proofs += 1;
        dev |= kind == Kind::Rsa && h == APPLE_KEY_SHA256;
        publisher |= kind == Kind::EcP256 && h == PUBLISHER_KEY_SHA256;
    }
    if !dev {
        return Err("no proof by Apple's key".into());
    }
    if !publisher {
        return Err("no Web Store publisher proof".into());
    }
    Ok(12 + hl)
}

/// What each CRX3 proof signs: a fixed prefix, the signed header (with its length) and the zip.
pub(crate) fn signed_message(signed: &[u8], archive: &[u8]) -> Vec<u8> {
    let mut m = b"CRX3 SignedData\x00".to_vec();
    m.extend((signed.len() as u32).to_le_bytes());
    m.extend_from_slice(signed);
    m.extend_from_slice(archive);
    m
}

/// One DER element: (tag, content, rest). Definite lengths up to 0xffff only; anything else is refused.
fn der(b: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, b) = b.split_first()?;
    let (&l0, mut b) = b.split_first()?;
    let len = match l0 {
        0..=0x7f => l0 as usize,
        0x81 => {
            let (&x, r) = b.split_first()?;
            b = r;
            x as usize
        }
        0x82 => {
            let x = b.get(..2)?;
            b = &b[2..];
            (x[0] as usize) << 8 | x[1] as usize
        }
        _ => return None,
    };
    let content = b.get(..len)?;
    Some((tag, content, &b[len..]))
}

const OID_RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
const OID_EC: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
const OID_P256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];

/// SubjectPublicKeyInfo -> (kind, key bytes for SecKeyCreateWithData). Strict: no trailing bytes,
/// only rsaEncryption (NULL params) or id-ecPublicKey on P-256 with an uncompressed point.
pub fn parse_spki(spki: &[u8]) -> Option<(Kind, &[u8])> {
    let (t, seq, rest) = der(spki)?;
    if t != 0x30 || !rest.is_empty() {
        return None;
    }
    let (t, alg, rest) = der(seq)?;
    if t != 0x30 {
        return None;
    }
    let (t, bits, rest) = der(rest)?;
    if t != 0x03 || !rest.is_empty() || bits.first() != Some(&0) {
        return None;
    }
    let key = &bits[1..];
    let (t, oid, params) = der(alg)?;
    if t != 0x06 {
        return None;
    }
    if oid == OID_RSA {
        (params == [0x05, 0x00] && key.first() == Some(&0x30)).then_some((Kind::Rsa, key))
    } else if oid == OID_EC {
        let (t, curve, r) = der(params)?;
        (t == 0x06 && curve == OID_P256 && r.is_empty() && key.len() == 65 && key[0] == 4).then_some((Kind::EcP256, key))
    } else {
        None
    }
}

// ---------- zip ----------

/// One checked zip entry. `data` is where its packed bytes start in the zip.
pub struct Entry {
    pub name: String,
    pub dir: bool,
    method: u16,
    crc: u32,
    csize: u64,
    pub usize: u64,
    data: usize,
}

fn u16_at(b: &[u8], i: usize) -> Result<u16, String> {
    b.get(i..i + 2).map(|x| u16::from_le_bytes([x[0], x[1]])).ok_or_else(|| "truncated".into())
}
fn u32_at(b: &[u8], i: usize) -> Result<u32, String> {
    b.get(i..i + 4).map(|x| u32::from_le_bytes([x[0], x[1], x[2], x[3]])).ok_or_else(|| "truncated".into())
}

/// Ok(true) for a folder entry. Only printable ASCII: APFS treats composed and decomposed
/// Unicode (and upper and lower case) as one name, so anything else could collide. Refused too:
/// empty, absolute, backslash, colon, empty, `.` or `..` parts.
fn check_name(n: &str) -> Result<bool, String> {
    if n.is_empty() || n.len() > 1024 || !n.bytes().all(|b| (0x20..=0x7e).contains(&b)) || n.starts_with('/') || n.contains('\\') || n.contains(':') {
        return Err(format!("bad name {n:?}"));
    }
    let dir = n.ends_with('/');
    let body = n.strip_suffix('/').unwrap_or(n);
    for c in body.split('/') {
        if c.is_empty() || c == "." || c == ".." || c.len() > 255 {
            return Err(format!("bad name {n:?}"));
        }
    }
    Ok(dir)
}

/// Read and check every entry of the central directory before anything is written. Refused:
/// bad names, links and other non-regular files, encryption, zip64 and multi-disk, methods other
/// than stored and deflate, an entry or the total over its cap, duplicate names (APFS is
/// case-insensitive, so names are compared lowercased), a local header that disagrees on the
/// name, and data that runs into the central directory.
pub fn entries(z: &[u8]) -> Result<Vec<Entry>, String> {
    if z.len() < 22 {
        return Err("too short for a zip".into());
    }
    // End of central directory: the last signature whose comment runs exactly to the end.
    let lo = z.len().saturating_sub(22 + 0xffff);
    let eocd = (lo..=z.len() - 22)
        .rev()
        .find(|&i| z[i..i + 4] == [0x50, 0x4b, 0x05, 0x06] && i + 22 + u16_at(z, i + 20).unwrap_or(0xffff) as usize == z.len())
        .ok_or("no end of central directory")?;
    let (disk, cd_disk) = (u16_at(z, eocd + 4)?, u16_at(z, eocd + 6)?);
    let (n_disk, n) = (u16_at(z, eocd + 8)?, u16_at(z, eocd + 10)? as usize);
    let (cd_size, cd_off) = (u32_at(z, eocd + 12)? as usize, u32_at(z, eocd + 16)? as usize);
    if disk != 0 || cd_disk != 0 || n_disk as usize != n || n == 0xffff || cd_off == 0xffff_ffff {
        return Err("multi-disk or zip64".into());
    }
    if n == 0 || n > MAX_ENTRIES || cd_off.checked_add(cd_size).is_none_or(|e| e > eocd) {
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
            return Err(format!("{name:?}: encrypted"));
        }
        if csize == 0xffff_ffff || usize == 0xffff_ffff {
            return Err(format!("{name:?}: zip64"));
        }
        if host == 3 {
            let kind = (ext >> 16) & 0o170000;
            if kind == 0o120000 {
                return Err(format!("{name:?}: link"));
            }
            if kind != 0 && kind != 0o100000 && kind != 0o040000 {
                return Err(format!("{name:?}: not a regular file"));
            }
            if kind != 0 && (kind == 0o040000) != dir {
                return Err(format!("{name:?}: file type and name disagree"));
            }
        }
        if usize > MAX_ENTRY {
            return Err(format!("{name:?}: entry over {MAX_ENTRY} bytes"));
        }
        total += usize;
        if total > MAX_TOTAL {
            return Err("archive over the total size cap".into());
        }
        match method {
            0 if csize == usize => {}
            8 => {}
            _ => return Err(format!("{name:?}: method {method} or stored size mismatch")),
        }
        if dir && usize != 0 {
            return Err(format!("{name:?}: folder with data"));
        }
        if !seen.insert(name.trim_end_matches('/').to_lowercase()) {
            return Err(format!("{name:?}: duplicate name"));
        }
        if u32_at(z, loc)? != 0x0403_4b50 {
            return Err(format!("{name:?}: bad local header"));
        }
        let (lnl, lel) = (u16_at(z, loc + 26)? as usize, u16_at(z, loc + 28)? as usize);
        if z.get(loc + 30..loc + 30 + lnl) != Some(raw) {
            return Err(format!("{name:?}: local name differs"));
        }
        let data = loc + 30 + lnl + lel;
        if data as u64 + csize > cd_off as u64 {
            return Err(format!("{name:?}: data overlaps the central directory"));
        }
        out.push(Entry { name, dir, method, crc, csize, usize, data });
    }
    Ok(out)
}

/// The bytes of one checked file entry. Its real size must be the declared size (never more
/// is read: a lying size cannot balloon) and its CRC must match.
pub fn inflate(z: &[u8], e: &Entry) -> Result<Vec<u8>, String> {
    let raw = z.get(e.data..e.data + e.csize as usize).ok_or("entry past the end")?;
    let mut buf = Vec::with_capacity(e.usize as usize);
    if e.method == 8 {
        flate2::read::DeflateDecoder::new(raw).take(e.usize + 1).read_to_end(&mut buf).map_err(|x| format!("{:?}: {x}", e.name))?;
    } else {
        buf.extend_from_slice(raw);
    }
    if buf.len() as u64 != e.usize {
        return Err(format!("{:?}: size does not match", e.name));
    }
    let mut crc = flate2::Crc::new();
    crc.update(&buf);
    if crc.sum() != e.crc {
        return Err(format!("{:?}: CRC mismatch", e.name));
    }
    Ok(buf)
}

/// The oldest version Iron accepts: Apple's 3.4.0, seen on 26/11/26 (spike 13 and the fixture).
/// No rollback below it, whatever a cache or a server holds. Raise it when Iron moves on.
pub const MIN_VERSION: [u32; 4] = [3, 4, 0, 0];

/// Chrome's manifest version: 1 to 4 dot-separated whole numbers, each 0 to 65535. Padded to 4
/// parts with zeros, so "3.4" and "3.4.0" compare equal and arrays compare in the right order.
pub fn parse_version(s: &str) -> Option<[u32; 4]> {
    let parts: Vec<&str> = s.split('.').collect();
    if parts.len() > 4 {
        return None;
    }
    let mut v = [0u32; 4];
    for (i, p) in parts.iter().enumerate() {
        if p.is_empty() || p.len() > 5 || !p.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        v[i] = p.parse().ok().filter(|&n| n <= 65535)?;
    }
    Some(v)
}

pub fn version_text(v: &[u32; 4]) -> String {
    v.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(".")
}

/// The version in the zip's manifest.json, refused below MIN_VERSION. Run on a zip whose
/// signature already passed.
pub fn checked_version(zip: &[u8]) -> Result<[u32; 4], String> {
    let list = entries(zip)?;
    let e = list.iter().find(|e| e.name == "manifest.json").ok_or("no manifest.json")?;
    let m: serde_json::Value = serde_json::from_slice(&inflate(zip, e)?).map_err(|_| "manifest.json is not JSON")?;
    let v = m.get("version").and_then(|v| v.as_str()).and_then(parse_version).ok_or("bad manifest version")?;
    if v < MIN_VERSION {
        return Err(format!("version {} is below the floor {}", version_text(&v), version_text(&MIN_VERSION)));
    }
    Ok(v)
}

/// Test zip writer: name, data, unix mode, a declared size or CRC that lies, deflate, flags.
#[cfg(test)]
pub mod testzip {
    use std::io::Write;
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
            let crc = s.crc.unwrap_or_else(|| {
                let mut c = flate2::Crc::new();
                c.update(s.data);
                c.sum()
            });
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
}

#[cfg(test)]
mod tests {
    use super::testzip::{build, Spec};
    use super::*;

    #[test]
    fn names_are_checked() {
        for bad in ["", "/a", "a\\b", "../a", "a/../b", "a/./b", "a//b", "a:b", "a\u{7}b", "./a", "e\u{301}.js", "\u{e9}.js", "a\u{202e}b", "a\tb"] {
            assert!(check_name(bad).is_err(), "accepted {bad:?}");
        }
        assert_eq!(check_name("a/b.js"), Ok(false));
        assert_eq!(check_name("a/b/"), Ok(true));
    }

    #[test]
    fn every_cut_of_a_zip_fails_without_panic() {
        let good = build(&[Spec::file("a.js", b"hello"), Spec { deflate: true, ..Spec::file("b.js", b"world world") }]);
        assert!(entries(&good).is_ok());
        for n in 0..good.len() {
            assert!(entries(&good[..n]).is_err(), "accepted a cut at {n}");
        }
    }

    #[test]
    fn spki_parser_refuses_odd_input() {
        assert!(parse_spki(&[]).is_none());
        assert!(parse_spki(&[0x30, 0x80]).is_none());
        assert!(parse_spki(&[0x30, 0x00]).is_none());
    }

    #[test]
    fn versions_parse_strictly_and_pad() {
        assert_eq!(parse_version("3.4"), Some([3, 4, 0, 0]));
        assert_eq!(parse_version("3.4.0.1"), Some([3, 4, 0, 1]));
        assert_eq!(parse_version("65535"), Some([65535, 0, 0, 0]));
        for bad in ["", ".", "3.", ".3", "3..4", "3.4.x", "+3.4", "-1", " 3.4", "1.2.3.4.5", "70000", "123456"] {
            assert_eq!(parse_version(bad), None, "accepted {bad:?}");
        }
        assert!(parse_version("3.10").unwrap() > parse_version("3.9.9").unwrap());
        assert_eq!(parse_version("3.4"), parse_version("3.4.0.0"));
    }

    #[test]
    fn the_version_floor_refuses_older_manifests() {
        let m = |v: &str| build(&[Spec::file("manifest.json", format!("{{\"version\":\"{v}\"}}").as_bytes())]);
        for ok in ["3.4.0", "3.4", "3.4.0.1", "3.10.0", "4"] {
            assert!(checked_version(&m(ok)).is_ok(), "refused {ok}");
        }
        for old in ["3.3.9", "3.3.99.99", "2.99", "0"] {
            assert!(checked_version(&m(old)).unwrap_err().contains("below the floor"), "accepted {old}");
        }
        assert!(checked_version(&build(&[Spec::file("other.json", b"{}")])).is_err(), "no manifest");
        assert!(checked_version(&build(&[Spec::file("manifest.json", b"{nope")])).is_err(), "not JSON");
        assert!(checked_version(&build(&[Spec::file("manifest.json", br#"{"version":3.4}"#)])).is_err(), "not a string");
    }

    #[test]
    fn the_pinned_apple_key_is_the_id() {
        assert_eq!(id_text(&APPLE_KEY_SHA256[..16]), EXT_ID);
    }

    #[test]
    fn caps_and_odd_zips_are_refused() {
        let mut big = b"Cr24".to_vec();
        big.resize(MAX_CRX + 1, 0);
        assert_eq!(verify(&big, &|_, _, _, _| true).unwrap_err(), "too big");
        // Method 12 (bzip2): patch the method in the local and the central header.
        let mut z = build(&[Spec::file("a.js", b"hello")]);
        let cd = u32_at(&z, z.len() - 22 + 16).unwrap() as usize;
        z[8] = 12;
        z[cd + 10] = 12;
        assert!(entries(&z).err().unwrap().contains("method 12"));
        // Stored, but the stated size is not the packed size.
        assert!(entries(&build(&[Spec { size: Some(9), ..Spec::file("a.js", b"hello") }])).is_err());
        // A name that is not UTF-8 (same length, patched in both headers).
        let z = build(&[Spec::file("aXjs", b"1")]);
        let mut bad = z.clone();
        for i in 0..bad.len() - 3 {
            if &bad[i..i + 4] == b"aXjs" {
                bad[i + 1] = 0xff;
            }
        }
        assert_eq!(entries(&bad).err().as_deref(), Some("name not UTF-8"));
        // More entries than MAX_ENTRIES.
        let names: Vec<String> = (0..=MAX_ENTRIES).map(|i| format!("f{i}")).collect();
        let specs: Vec<Spec> = names.iter().map(|n| Spec::file(n, b"")).collect();
        assert_eq!(entries(&build(&specs)).err().as_deref(), Some("bad central directory"));
    }

    #[test]
    fn id_text_matches_chrome_form() {
        assert_eq!(id_text(&[0x00, 0xff, 0x1a]), "aappbk");
    }
}
