// What the site info panel says about a page's connection: WebKit's own hasOnlySecureContent and,
// from serverTrust, who issued the certificate. Public WebKit and Security calls only; no crate.
// The expiry date is not shown: reading it needs SecCertificateCopyValues, which is not cheap.
use objc2::encode::{Encode, Encoding};
use objc2::msg_send;
use objc2_foundation::NSString;
use objc2_web_kit::WKWebView;
use std::ffi::c_void;

type CFTypeRef = *const c_void;

/// WebKit's SecTrustRef, so the message check sees the real type name.
#[repr(transparent)]
#[derive(Clone, Copy)]
struct TrustRef(CFTypeRef);
// SAFETY: a SecTrustRef is a pointer to the opaque struct __SecTrust.
unsafe impl Encode for TrustRef {
    const ENCODING: Encoding = Encoding::Pointer(&Encoding::Struct("__SecTrust", &[]));
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(cf: CFTypeRef);
    fn CFArrayGetCount(a: CFTypeRef) -> isize;
    fn CFArrayGetValueAtIndex(a: CFTypeRef, i: isize) -> CFTypeRef;
}
#[link(name = "Security", kind = "framework")]
extern "C" {
    fn SecTrustCopyCertificateChain(t: CFTypeRef) -> CFTypeRef;
    fn SecCertificateCopySubjectSummary(c: CFTypeRef) -> CFTypeRef;
}

/// (every part of the page secure, WebKit has a server trust for the committed page, who issued the certificate). Main thread.
pub fn read(ptr: *mut c_void) -> Option<(bool, bool, Option<String>)> {
    // SAFETY: `ptr` is the WKWebView pointer Tauri passes to with_webview; plain property reads on the main thread.
    let wk = unsafe { ptr.cast::<WKWebView>().as_ref() }?;
    let secure = unsafe { wk.hasOnlySecureContent() };
    let trust: TrustRef = unsafe { msg_send![wk, serverTrust] };
    Some((secure, !trust.0.is_null(), if trust.0.is_null() { None } else { issuer(trust.0) }))
}

/// The summary name of the certificate that signed the leaf: the second in the chain, or the leaf itself when it signed itself.
fn issuer(trust: CFTypeRef) -> Option<String> {
    // SAFETY: the trust is WebKit's (not owned here); the chain and the summary are copies released below; the array index is checked.
    unsafe {
        let chain = SecTrustCopyCertificateChain(trust);
        if chain.is_null() {
            return None;
        }
        let n = CFArrayGetCount(chain);
        let mut name = None;
        if n > 0 {
            let s = SecCertificateCopySubjectSummary(CFArrayGetValueAtIndex(chain, if n > 1 { 1 } else { 0 }));
            if !s.is_null() {
                // A CFString is an NSString (toll-free bridged).
                name = Some((*(s as *const NSString)).to_string());
                CFRelease(s);
            }
        }
        CFRelease(chain);
        // The name is the certificate's text: no control characters, bounded.
        name.map(|s| s.chars().filter(|c| !c.is_control()).take(80).collect::<String>()).filter(|s| !s.is_empty())
    }
}
