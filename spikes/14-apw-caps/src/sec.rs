//! Security.framework through plain FFI (no crate in the lock file wraps SecKey).
//! random(): SecRandomCopyBytes for the canary. verify(): one CRX proof. TestKey: an in-memory RSA key (never in the keychain) used only to
//! build "signed with another key" CRX files for the refusal cases.
use core_foundation::base::{CFRelease, CFType, CFTypeRef, TCFType};
use core_foundation::data::CFData;
use core_foundation::dictionary::CFDictionary;
use core_foundation::number::CFNumber;
use core_foundation::string::{CFString, CFStringRef};
use core_foundation_sys::data::CFDataRef;
use core_foundation_sys::dictionary::CFDictionaryRef;
use core_foundation_sys::error::CFErrorRef;
use std::ffi::c_void;
use std::ptr::null_mut;

type SecKeyRef = *const c_void;

#[link(name = "Security", kind = "framework")]
extern "C" {
    static kSecAttrKeyType: CFStringRef;
    static kSecAttrKeyTypeRSA: CFStringRef;
    static kSecAttrKeyTypeECSECPrimeRandom: CFStringRef;
    static kSecAttrKeyClass: CFStringRef;
    static kSecAttrKeyClassPublic: CFStringRef;
    static kSecAttrKeySizeInBits: CFStringRef;
    static kSecKeyAlgorithmRSASignatureMessagePKCS1v15SHA256: CFStringRef;
    static kSecKeyAlgorithmECDSASignatureMessageX962SHA256: CFStringRef;
    fn SecKeyCreateWithData(data: CFDataRef, attrs: CFDictionaryRef, err: *mut CFErrorRef) -> SecKeyRef;
    fn SecKeyVerifySignature(k: SecKeyRef, alg: CFStringRef, data: CFDataRef, sig: CFDataRef, err: *mut CFErrorRef) -> u8;
    fn SecKeyCreateRandomKey(params: CFDictionaryRef, err: *mut CFErrorRef) -> SecKeyRef;
    fn SecKeyCopyPublicKey(k: SecKeyRef) -> SecKeyRef;
    fn SecKeyCopyExternalRepresentation(k: SecKeyRef, err: *mut CFErrorRef) -> CFDataRef;
    fn SecKeyCreateSignature(k: SecKeyRef, alg: CFStringRef, data: CFDataRef, err: *mut CFErrorRef) -> CFDataRef;
    fn SecRandomCopyBytes(rnd: *const c_void, count: usize, bytes: *mut u8) -> i32;
}

/// `n` bytes from SecRandomCopyBytes (kSecRandomDefault is NULL). Any error fails closed.
pub fn random(n: usize) -> Result<Vec<u8>, String> {
    let mut v = vec![0u8; n];
    match unsafe { SecRandomCopyBytes(std::ptr::null(), n, v.as_mut_ptr()) } {
        0 => Ok(v),
        e => Err(format!("SecRandomCopyBytes failed ({e})")),
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Rsa,
    EcP256,
}

fn s(r: CFStringRef) -> CFType {
    unsafe { CFString::wrap_under_get_rule(r) }.as_CFType()
}

fn drop_err(e: CFErrorRef) {
    if !e.is_null() {
        unsafe { CFRelease(e as CFTypeRef) }
    }
}

/// `key` is what SecKeyCreateWithData wants: PKCS#1 RSAPublicKey DER, or the X9.63 point for EC.
pub fn verify(kind: Kind, key: &[u8], msg: &[u8], sig: &[u8]) -> bool {
    unsafe {
        let typ = if kind == Kind::Rsa { kSecAttrKeyTypeRSA } else { kSecAttrKeyTypeECSECPrimeRandom };
        let attrs = CFDictionary::from_CFType_pairs(&[(s(kSecAttrKeyType), s(typ)), (s(kSecAttrKeyClass), s(kSecAttrKeyClassPublic))]);
        let data = CFData::from_buffer(key);
        let mut err: CFErrorRef = null_mut();
        let k = SecKeyCreateWithData(data.as_concrete_TypeRef(), attrs.as_concrete_TypeRef(), &mut err);
        drop_err(err);
        if k.is_null() {
            return false;
        }
        let alg = if kind == Kind::Rsa {
            kSecKeyAlgorithmRSASignatureMessagePKCS1v15SHA256
        } else {
            kSecKeyAlgorithmECDSASignatureMessageX962SHA256
        };
        let (m, g) = (CFData::from_buffer(msg), CFData::from_buffer(sig));
        let mut err2: CFErrorRef = null_mut();
        let ok = SecKeyVerifySignature(k, alg, m.as_concrete_TypeRef(), g.as_concrete_TypeRef(), &mut err2) != 0;
        drop_err(err2);
        CFRelease(k);
        ok
    }
}

/// An RSA 2048 key made in memory. SecKeyCreateRandomKey without kSecAttrIsPermanent keeps it
/// out of the keychain (the default is not permanent), so no keychain prompt can appear.
pub struct TestKey(SecKeyRef);

impl TestKey {
    pub fn new() -> Option<TestKey> {
        unsafe {
            let bits = CFNumber::from(2048i32);
            let params = CFDictionary::from_CFType_pairs(&[(s(kSecAttrKeyType), s(kSecAttrKeyTypeRSA)), (s(kSecAttrKeySizeInBits), bits.as_CFType())]);
            let mut err: CFErrorRef = null_mut();
            let k = SecKeyCreateRandomKey(params.as_concrete_TypeRef(), &mut err);
            drop_err(err);
            (!k.is_null()).then_some(TestKey(k))
        }
    }
    /// SubjectPublicKeyInfo DER, the form a CRX carries.
    pub fn spki(&self) -> Vec<u8> {
        unsafe {
            let pubk = SecKeyCopyPublicKey(self.0);
            let mut err: CFErrorRef = null_mut();
            let d = SecKeyCopyExternalRepresentation(pubk, &mut err);
            drop_err(err);
            CFRelease(pubk);
            let pkcs1 = CFData::wrap_under_create_rule(d).bytes().to_vec();
            let alg = [0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01, 0x05, 0x00];
            let mut bit = vec![0u8];
            bit.extend_from_slice(&pkcs1);
            let mut body = alg.to_vec();
            body.extend(der_wrap(0x03, &bit));
            der_wrap(0x30, &body)
        }
    }
    pub fn sign(&self, msg: &[u8]) -> Vec<u8> {
        unsafe {
            let m = CFData::from_buffer(msg);
            let mut err: CFErrorRef = null_mut();
            let d = SecKeyCreateSignature(self.0, kSecKeyAlgorithmRSASignatureMessagePKCS1v15SHA256, m.as_concrete_TypeRef(), &mut err);
            drop_err(err);
            CFData::wrap_under_create_rule(d).bytes().to_vec()
        }
    }
}

impl Drop for TestKey {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) }
    }
}

fn der_wrap(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut v = vec![tag];
    let n = body.len();
    if n < 0x80 {
        v.push(n as u8);
    } else if n < 0x100 {
        v.extend([0x81, n as u8]);
    } else {
        v.extend([0x82, (n >> 8) as u8, n as u8]);
    }
    v.extend_from_slice(body);
    v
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_key_signs_and_verifies_and_spki_parses() {
        let k = TestKey::new().expect("key");
        let spki = k.spki();
        let (kind, raw) = parse_spki(&spki).expect("spki");
        assert_eq!(kind, Kind::Rsa);
        let sig = k.sign(b"hello");
        assert!(verify(Kind::Rsa, raw, b"hello", &sig));
        assert!(!verify(Kind::Rsa, raw, b"hellp", &sig));
        assert!(!verify(Kind::EcP256, raw, b"hello", &sig));
    }
    #[test]
    fn spki_parser_refuses_trailing_and_unknown() {
        let k = TestKey::new().unwrap();
        let mut spki = k.spki();
        spki.push(0);
        assert!(parse_spki(&spki).is_none());
        assert!(parse_spki(&[0x30, 0x80]).is_none());
        assert!(parse_spki(&[]).is_none());
    }
}
