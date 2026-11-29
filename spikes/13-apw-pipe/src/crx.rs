//! CRX3 check for Apple's iCloud Passwords extension (check m).
//! Rules (same as Chromium's verifier for Web Store files): every proof must verify; one RSA
//! proof's key must hash to the crx_id in the signed header; that id must be Apple's; and the
//! Web Store publisher proof must be there. Anything odd fails closed.
use crate::sec::{self, Kind, TestKey};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::Duration;

pub const EXT_ID: &str = "pejdijmoenmkgeppbflobdenhhabjlaj";
/// SHA-256 of the Chrome Web Store publisher key (Chromium crx_verifier.cc kPublisherKeyHash).
/// Seen on 26/11/26 as the ECDSA proof of Apple's 3.4.0 CRX, so the remembered value and the file agree.
pub const PUBLISHER_KEY_SHA256: [u8; 32] = [
    0x61, 0xf7, 0xf2, 0xa6, 0xbf, 0xcf, 0x74, 0xcd, 0x0b, 0xc1, 0xfe, 0x24, 0x97, 0xcc, 0x9b, 0x04, 0x25, 0x4c, 0x65, 0x8f, 0x79, 0xf2, 0x14, 0x53, 0x92,
    0x86, 0x7e, 0xa8, 0x36, 0x63, 0x67, 0xcf,
];
pub const MAX_CRX: usize = 32 << 20;
const MAX_HEADER: usize = 1 << 18;
pub const URL: &str = "https://clients2.google.com/service/update2/crx?response=redirect&prodversion=9999.0.0.0&acceptformat=crx3&x=id%3Dpejdijmoenmkgeppbflobdenhhabjlaj%26uc";

#[derive(Debug)]
pub struct Verified {
    pub zip_start: usize,
    pub proofs: usize,
    pub sha256: String,
}

#[cfg(test)]
pub fn ext_id(spki: &[u8]) -> String {
    let h = Sha256::digest(spki);
    h[..16].iter().flat_map(|b| [(b'a' + (b >> 4)) as char, (b'a' + (b & 15)) as char]).collect()
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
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
fn fields(b: &[u8]) -> Result<Vec<(u64, u64, &[u8])>, String> {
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
            2 => varint(b, &mut i)? as usize,
            5 => 4,
            _ => return Err(format!("wire type {w}")),
        };
        let end = i.checked_add(len).filter(|&e| e <= b.len()).ok_or("truncated field")?;
        out.push((f, w, &b[i..end]));
        i = end;
    }
    Ok(out)
}

fn one<'a>(fs: &[(u64, u64, &'a [u8])], num: u64) -> Result<&'a [u8], String> {
    let m: Vec<_> = fs.iter().filter(|f| f.0 == num).collect();
    match m.as_slice() {
        [(_, 2, v)] => Ok(v),
        _ => Err(format!("field {num} missing, repeated or wrong type")),
    }
}

pub fn verify(crx: &[u8], want_id: &str) -> Result<Verified, String> {
    if crx.len() > MAX_CRX {
        return Err("too big".into());
    }
    if crx.len() < 12 || &crx[..4] != b"Cr24" {
        return Err("not a CRX".into());
    }
    if u32::from_le_bytes(crx[4..8].try_into().unwrap()) != 3 {
        return Err("not CRX3".into());
    }
    let hl = u32::from_le_bytes(crx[8..12].try_into().unwrap()) as usize;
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
    let mut msg = b"CRX3 SignedData\x00".to_vec();
    msg.extend((signed.len() as u32).to_le_bytes());
    msg.extend_from_slice(signed);
    msg.extend_from_slice(archive);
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
        let (pk, sig) = (one(&pf, 1)?, one(&pf, 2)?);
        let (kind, raw) = sec::parse_spki(pk).ok_or("unknown key format")?;
        if kind != want || !sec::verify(kind, raw, &msg, sig) {
            return Err(format!("proof {} does not verify", proofs + 1));
        }
        proofs += 1;
        let h = Sha256::digest(pk);
        dev |= kind == Kind::Rsa && h[..16] == *crx_id;
        publisher |= h[..] == PUBLISHER_KEY_SHA256;
    }
    if !dev {
        return Err("no proof by the key named in the header".into());
    }
    let id: String = crx_id.iter().flat_map(|b| [(b'a' + (b >> 4)) as char, (b'a' + (b & 15)) as char]).collect();
    if id != want_id {
        return Err(format!("wrong id {id}"));
    }
    if !publisher {
        return Err("no Web Store publisher proof".into());
    }
    Ok(Verified { zip_start: 12 + hl, proofs, sha256: hex(&Sha256::digest(crx)) })
}

pub fn fetch() -> Result<Vec<u8>, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder().https_only(true).max_redirects(5).timeout_global(Some(Duration::from_secs(30))).build().into();
    let mut r = agent.get(URL).call().map_err(|e| format!("download: {e}"))?;
    r.body_mut().with_config().limit(MAX_CRX as u64).read_to_vec().map_err(|e| format!("download body: {e}"))
}

/// Read the cached CRX and check it again before every use. The caller unpacks these same
/// bytes from memory, so the file cannot change between check and unpack.
pub fn load_cache(path: &Path) -> Result<(Vec<u8>, Verified), String> {
    let b = std::fs::read(path).map_err(|e| format!("cache: {e}"))?;
    let v = verify(&b, EXT_ID)?;
    Ok((b, v))
}

/// Store only a verified file: write a 0600 temp file next to it, then rename.
pub fn store_cache(path: &Path, b: &[u8]) -> Result<Verified, String> {
    let v = verify(b, EXT_ID)?;
    let tmp = path.with_extension(format!("tmp-{}-{}", std::process::id(), crate::sys::random_text(6)));
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp).map_err(|e| e.to_string())?;
    f.write_all(b).and_then(|_| f.sync_all()).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())?;
    Ok(v)
}

// ---------- refusal cases (cargo test and `measure` both run these) ----------

fn put_varint(v: &mut Vec<u8>, mut n: u64) {
    while n >= 0x80 {
        v.push((n as u8) | 0x80);
        n >>= 7;
    }
    v.push(n as u8);
}

fn put_bytes(v: &mut Vec<u8>, field: u64, b: &[u8]) {
    put_varint(v, field << 3 | 2);
    put_varint(v, b.len() as u64);
    v.extend_from_slice(b);
}

fn build(proofs: &[(u64, Vec<u8>, Vec<u8>)], signed: &[u8], archive: &[u8]) -> Vec<u8> {
    let mut h = vec![];
    for (f, pk, sig) in proofs {
        let mut p = vec![];
        put_bytes(&mut p, 1, pk);
        put_bytes(&mut p, 2, sig);
        put_bytes(&mut h, *f, &p);
    }
    put_bytes(&mut h, 10000, signed);
    let mut out = b"Cr24".to_vec();
    out.extend(3u32.to_le_bytes());
    out.extend((h.len() as u32).to_le_bytes());
    out.extend(h);
    out.extend_from_slice(archive);
    out
}

fn signed_msg(signed: &[u8], archive: &[u8]) -> Vec<u8> {
    let mut m = b"CRX3 SignedData\x00".to_vec();
    m.extend((signed.len() as u32).to_le_bytes());
    m.extend_from_slice(signed);
    m.extend_from_slice(archive);
    m
}

/// Each case is a damaged or forged copy of the real file; every one must be refused.
pub fn refusal_cases(good: &[u8]) -> Vec<(&'static str, Result<Verified, String>)> {
    let v = verify(good, EXT_ID).expect("refusal_cases needs a good CRX");
    let (hdr, archive) = (&good[12..v.zip_start], &good[v.zip_start..]);
    let hf = fields(hdr).unwrap();
    let signed = one(&hf, 10000).unwrap().to_vec();
    let real: Vec<(u64, Vec<u8>, Vec<u8>)> = hf
        .iter()
        .filter(|f| f.0 == 2 || f.0 == 3)
        .map(|(n, _, b)| {
            let pf = fields(b).unwrap();
            (*n, one(&pf, 1).unwrap().to_vec(), one(&pf, 2).unwrap().to_vec())
        })
        .collect();
    let mut out = vec![];
    let flip = |at: usize| {
        let mut b = good.to_vec();
        b[at] ^= 0x01;
        b
    };
    out.push(("one changed byte in a packed file (middle of the zip)", verify(&flip(v.zip_start + archive.len() / 2), EXT_ID)));
    out.push(("one changed byte in the zip's central directory", verify(&flip(good.len() - 30), EXT_ID)));
    out.push(("one changed byte in a proof signature", verify(&flip(v.zip_start - 40), EXT_ID)));
    out.push(("the right file checked against another id", verify(good, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")));
    let key = TestKey::new().expect("test key");
    let pk = key.spki();
    let own_id: Vec<u8> = Sha256::digest(&pk)[..16].to_vec();
    let mut sd_own = vec![];
    put_bytes(&mut sd_own, 1, &own_id);
    let forged_own = build(&[(2, pk.clone(), key.sign(&signed_msg(&sd_own, archive)))], &sd_own, archive);
    out.push(("Apple's zip signed with another key (its own id)", verify(&forged_own, EXT_ID)));
    let forged_claim = build(&[(2, pk.clone(), key.sign(&signed_msg(&signed, archive)))], &signed, archive);
    out.push(("Apple's zip signed with another key, header claims Apple's id", verify(&forged_claim, EXT_ID)));
    let mut changed = archive.to_vec();
    let mid = changed.len() / 2;
    changed[mid] ^= 1;
    let mut with_forged = real.clone();
    with_forged[0].2 = key.sign(&signed_msg(&signed, &changed));
    out.push(("changed zip, first proof re-signed with another key", verify(&build(&with_forged, &signed, &changed), EXT_ID)));
    let no_pub: Vec<_> = real.iter().filter(|p| Sha256::digest(&p.1)[..] != PUBLISHER_KEY_SHA256).cloned().collect();
    out.push(("Web Store publisher proof removed", verify(&build(&no_pub, &signed, archive), EXT_ID)));
    let no_dev: Vec<_> = real.iter().filter(|p| Sha256::digest(&p.1)[..16] != *one(&fields(&signed).unwrap(), 1).unwrap()).cloned().collect();
    out.push(("Apple's own developer proof removed", verify(&build(&no_dev, &signed, archive), EXT_ID)));
    for (name, n) in [
        ("truncated to 11 bytes", 11),
        ("truncated inside the header", 12 + (v.zip_start - 12) / 2),
        ("truncated right after the header", v.zip_start),
        ("truncated by one byte", good.len() - 1),
        ("truncated to half", good.len() / 2),
    ] {
        out.push((name, verify(&good[..n], EXT_ID)));
    }
    out.push(("empty file", verify(&[], EXT_ID)));
    let mut v2 = good.to_vec();
    v2[4] = 2;
    out.push(("version field says CRX2", verify(&v2, EXT_ID)));
    let mut big = good.to_vec();
    big[8..12].copy_from_slice(&(u32::MAX).to_le_bytes());
    out.push(("header size beyond the file", verify(&big, EXT_ID)));
    out
}

/// A tampered cache file must fail at load, before anything is unpacked.
pub fn tampered_cache_case(good: &[u8], dir: &Path) -> Result<(Vec<u8>, Verified), String> {
    let p = dir.join("tampered.crx");
    let mut b = good.to_vec();
    let at = b.len() / 3;
    b[at] ^= 0x80;
    std::fs::write(&p, &b).unwrap();
    let r = load_cache(&p);
    let _ = std::fs::remove_file(&p);
    r
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::path::PathBuf;

    /// Real Apple bytes: build/cache/apple.crx (written by `run.sh measure`), else download once.
    pub fn apple_crx() -> Vec<u8> {
        static ONCE: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
        ONCE.get_or_init(|| {
            let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("build/cache/apple.crx");
            if let Ok((b, _)) = load_cache(&p) {
                return b;
            }
            let b = fetch().expect("no cached CRX and the download failed (needs network once)");
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            store_cache(&p, &b).expect("downloaded CRX did not verify");
            b
        })
        .clone()
    }

    #[test]
    fn real_crx_verifies_and_key_maps_to_id() {
        let b = apple_crx();
        let v = verify(&b, EXT_ID).expect("real CRX");
        assert!(v.proofs >= 2, "proofs {}", v.proofs);
    }

    #[test]
    fn every_refusal_case_is_refused() {
        let b = apple_crx();
        for (name, r) in refusal_cases(&b) {
            assert!(r.is_err(), "accepted: {name}");
        }
    }

    #[test]
    fn every_cut_of_the_header_is_refused_without_panic() {
        let b = apple_crx();
        let v = verify(&b, EXT_ID).unwrap();
        for n in (0..v.zip_start + 64).chain([b.len() - 1]) {
            assert!(verify(&b[..n], EXT_ID).is_err(), "accepted a cut at {n}");
        }
    }

    #[test]
    fn tampered_cache_is_refused_and_nothing_is_unpacked() {
        let b = apple_crx();
        let d = crate::sys::tempdir("crxtest").unwrap();
        let out = d.join("ext");
        let r = tampered_cache_case(&b, &d).and_then(|(bytes, v)| crate::zip::unpack(&bytes[v.zip_start..], &out).map(|_| ()));
        assert!(r.is_err());
        assert!(!out.exists(), "something was unpacked");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn id_mapping_matches_chrome() {
        // The developer key in the real file hashes to Apple's id (the same mapping Chrome uses).
        let b = apple_crx();
        let v = verify(&b, EXT_ID).unwrap();
        let hf = fields(&b[12..v.zip_start]).unwrap();
        let ids: Vec<String> = hf.iter().filter(|f| f.0 == 2).map(|(_, _, p)| ext_id(one(&fields(p).unwrap(), 1).unwrap())).collect();
        assert!(ids.iter().any(|i| i == EXT_ID), "{ids:?}");
    }
}
