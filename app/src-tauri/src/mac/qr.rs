//! QR code for a page address (E11). CoreImage's CIQRCodeGenerator makes the modules; we draw them
//! as a crisp black-on-white PNG (whole pixels per module, 4 modules of white around), so Copy and
//! Save give a picture a phone can read. CoreImage classes are reached by name (no binding crate).
use objc2::msg_send;
use objc2::rc::{Allocated, Retained};
use objc2::AnyThread;
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep};
use objc2_foundation::{NSData, NSDictionary, NSString};

#[link(name = "CoreImage", kind = "framework")]
extern "C" {}

/// Longest address we encode (a QR code holds about 2300 bytes; a longer link is not worth scanning).
pub const MAX_URL: usize = 1000;
const QUIET: usize = 4;
const TARGET: usize = 280;

/// Only web addresses get a code. Anything else (Home, files, iron pages) is refused.
pub fn web_url(url: &str) -> Result<String, String> {
    let u = tauri::Url::parse(url).map_err(|_| "Only web pages can have a QR code.".to_string())?;
    if !matches!(u.scheme(), "http" | "https") || u.host_str().is_none() || url.len() > MAX_URL {
        return Err("Only web pages can have a QR code.".into());
    }
    Ok(u.to_string())
}

/// The dark modules of the code for `text`: (side, side*side flags, row by row).
fn modules(text: &str) -> Result<(usize, Vec<bool>), String> {
    let fail = || "Could not make the code.".to_string();
    // SAFETY: public CoreImage/AppKit calls with live objects; every nil result is an error.
    unsafe {
        let cls = AnyClass::get(c"CIFilter").ok_or_else(fail)?;
        let f: Retained<AnyObject> = msg_send![cls, filterWithName: &*NSString::from_str("CIQRCodeGenerator")];
        let data = NSData::with_bytes(text.as_bytes());
        let _: () = msg_send![&*f, setValue: &*data, forKey: &*NSString::from_str("inputMessage")];
        let _: () = msg_send![&*f, setValue: &*NSString::from_str("M"), forKey: &*NSString::from_str("inputCorrectionLevel")];
        let img: Option<Retained<AnyObject>> = msg_send![&*f, outputImage];
        let rep: Option<Retained<NSBitmapImageRep>> = msg_send![NSBitmapImageRep::alloc(), initWithCIImage: &*img.ok_or_else(fail)?];
        let rep = rep.ok_or_else(fail)?;
        // Samples may be ARGB (alpha first): the second sample is a color channel then, and the first one when gray.
        let (w, h, bpr, spp) = (rep.pixelsWide() as usize, rep.pixelsHigh() as usize, rep.bytesPerRow() as usize, rep.samplesPerPixel() as usize);
        let p = rep.bitmapData();
        if p.is_null() || w == 0 || w != h || w > 200 || spp < 1 || rep.isPlanar() || rep.bitsPerSample() != 8 || bpr < w * spp {
            return Err(fail());
        }
        let px = std::slice::from_raw_parts(p, bpr * h);
        let dark = (0..h).flat_map(|y| (0..w).map(move |x| (x, y))).map(|(x, y)| px[y * bpr + x * spp + usize::from(spp >= 3)] < 128).collect();
        Ok((w, dark))
    }
}

/// A PNG of the code for a web address. Errors for anything else.
pub fn png(url: &str) -> Result<Vec<u8>, String> {
    let text = web_url(url)?;
    let (n, dark) = modules(&text)?;
    let total = n + 2 * QUIET;
    let scale = (TARGET / total).max(1);
    let side = total * scale;
    let fail = || "Could not make the picture.".to_string();
    // SAFETY: a new 8-bit gray bitmap that we own; we write inside its `side` x `bpr` bytes only.
    unsafe {
        let rep: Option<Retained<NSBitmapImageRep>> = msg_send![
            NSBitmapImageRep::alloc(),
            initWithBitmapDataPlanes: std::ptr::null_mut::<*mut u8>(),
            pixelsWide: side as isize,
            pixelsHigh: side as isize,
            bitsPerSample: 8isize,
            samplesPerPixel: 1isize,
            hasAlpha: Bool::NO,
            isPlanar: Bool::NO,
            colorSpaceName: &*NSString::from_str("NSDeviceWhiteColorSpace"),
            bytesPerRow: 0isize,
            bitsPerPixel: 8isize
        ];
        let rep = rep.ok_or_else(fail)?;
        let (p, bpr) = (rep.bitmapData(), rep.bytesPerRow() as usize);
        if p.is_null() || bpr < side {
            return Err(fail());
        }
        let out = std::slice::from_raw_parts_mut(p, bpr * side);
        for y in 0..side {
            for x in 0..side {
                let (mx, my) = (x / scale, y / scale);
                let on = mx >= QUIET && my >= QUIET && mx < QUIET + n && my < QUIET + n && dark[(my - QUIET) * n + (mx - QUIET)];
                out[y * bpr + x] = if on { 0 } else { 255 };
            }
        }
        let props = NSDictionary::<NSString, AnyObject>::new();
        let data = rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &props).ok_or_else(fail)?;
        Ok(data.to_vec())
    }
}

/// Put the PNG on the general pasteboard as an image.
pub fn copy(png: &[u8]) -> Result<(), String> {
    // SAFETY: public NSPasteboard calls with live objects.
    unsafe {
        let cls = AnyClass::get(c"NSPasteboard").ok_or("no pasteboard")?;
        let pb: Retained<AnyObject> = msg_send![cls, generalPasteboard];
        let _: isize = msg_send![&*pb, clearContents];
        let ok: Bool = msg_send![&*pb, setData: &*NSData::with_bytes(png), forType: &*NSString::from_str("public.png")];
        if ok.as_bool() { Ok(()) } else { Err("Could not copy the picture.".into()) }
    }
}

/// Read a QR code back from a PNG with CIDetector (selftest and unit tests only).
#[cfg(any(test, feature = "selftest"))]
pub fn decode(png: &[u8]) -> Option<String> {
    // SAFETY: public CoreImage calls with live objects; nil results are None.
    unsafe {
        let rep: Retained<NSBitmapImageRep> = NSBitmapImageRep::imageRepWithData(&NSData::with_bytes(png))?.downcast().ok()?;
        let a: Allocated<AnyObject> = msg_send![AnyClass::get(c"CIImage")?, alloc];
        let ci: Retained<AnyObject> = msg_send![a, initWithBitmapImageRep: &*rep];
        let det: Option<Retained<AnyObject>> = msg_send![
            AnyClass::get(c"CIDetector")?,
            detectorOfType: &*NSString::from_str("CIDetectorTypeQRCode"),
            context: std::ptr::null::<AnyObject>(),
            options: std::ptr::null::<AnyObject>()
        ];
        let feats: Retained<AnyObject> = msg_send![&*det?, featuresInImage: &*ci];
        let first: Option<Retained<AnyObject>> = msg_send![&*feats, firstObject];
        let s: Option<Retained<NSString>> = msg_send![&*first?, messageString];
        s.map(|s| s.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_reads_back_and_non_web_is_refused() {
        for u in ["https://example.com/a?b=c&d=e#f", "http://localhost:8080/x"] {
            let p = png(u).unwrap();
            assert_eq!(decode(&p).as_deref(), Some(tauri::Url::parse(u).unwrap().as_str()));
        }
        for u in ["file:///etc/hosts", "iron://home", "javascript:alert(1)", "about:blank", "not a url", &format!("https://a.com/{}", "x".repeat(MAX_URL))] {
            assert!(png(u).is_err(), "{u}");
        }
    }
}
