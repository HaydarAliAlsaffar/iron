//! gif_creator's encoder (CiC round 5): the recorded screenshots (JPEGs) become one animated GIF with
//! macOS's own ImageIO framework. No crate: ImageIO ships with the system, like WebKit. Each frame is
//! decoded and scaled down by ImageIO (a "thumbnail" at most `MAX_SIDE` pixels on its long side),
//! then added with its delay. Any thread; nothing here touches AppKit.
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_foundation::{NSData, NSDictionary, NSMutableData, NSNumber, NSString};
use std::ffi::c_void;

/// Longest side of a frame in the GIF, in pixels (screenshots are up to 1280 wide).
pub const MAX_SIDE: u32 = 800;

#[link(name = "ImageIO", kind = "framework")]
extern "C" {
    static kCGImagePropertyGIFDictionary: *const c_void;
    static kCGImagePropertyGIFDelayTime: *const c_void;
    static kCGImagePropertyGIFLoopCount: *const c_void;
    static kCGImageSourceCreateThumbnailFromImageAlways: *const c_void;
    static kCGImageSourceThumbnailMaxPixelSize: *const c_void;
    static kCGImageSourceCreateThumbnailWithTransform: *const c_void;
    fn CGImageSourceCreateWithData(data: *const c_void, options: *const c_void) -> *const c_void;
    fn CGImageSourceCreateThumbnailAtIndex(src: *const c_void, index: usize, options: *const c_void) -> *const c_void;
    fn CGImageDestinationCreateWithData(data: *const c_void, kind: *const c_void, count: usize, options: *const c_void) -> *const c_void;
    fn CGImageDestinationSetProperties(dest: *const c_void, props: *const c_void);
    fn CGImageDestinationAddImage(dest: *const c_void, image: *const c_void, props: *const c_void);
    fn CGImageDestinationFinalize(dest: *const c_void) -> bool;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(p: *const c_void);
}

/// A Core Foundation object we own (+1 from a Create call), released when dropped.
struct Owned(*const c_void);

impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` came from an ImageIO Create call (we hold its one reference).
            unsafe { CFRelease(self.0) };
        }
    }
}

/// An ImageIO key (a CFString constant) as an NSString: CFString and NSString are the same object.
fn key(k: *const c_void) -> &'static NSString {
    // SAFETY: ImageIO's key constants are immortal CFStrings, never null once the framework is linked.
    unsafe { &*k.cast::<NSString>() }
}

fn dict(keys: &[&NSString], values: &[&AnyObject]) -> Retained<NSDictionary<NSString, AnyObject>> {
    NSDictionary::from_slices(keys, values)
}

/// Make a looping GIF from `frames`: (JPEG bytes, seconds to show it). Errors name no path or data.
pub fn encode(frames: &[(&[u8], f64)]) -> Result<Vec<u8>, &'static str> {
    if frames.is_empty() {
        return Err("no frames");
    }
    let out = NSMutableData::new();
    let kind = NSString::from_str("com.compuserve.gif");
    // SAFETY: (all ImageIO calls below) live, toll-free bridged Foundation objects for every CF
    // argument; each Create result is checked for null and owned by an `Owned`.
    let dest = Owned(unsafe { CGImageDestinationCreateWithData((&*out as *const NSMutableData).cast(), (&*kind as *const NSString).cast(), frames.len(), std::ptr::null()) });
    if dest.0.is_null() {
        return Err("no GIF writer");
    }
    // SAFETY: as above; the key constants are ImageIO's own.
    let (gif_key, delay_key, loop_key, always, max_px, transform) = unsafe {
        (key(kCGImagePropertyGIFDictionary), key(kCGImagePropertyGIFDelayTime), key(kCGImagePropertyGIFLoopCount), key(kCGImageSourceCreateThumbnailFromImageAlways), key(kCGImageSourceThumbnailMaxPixelSize), key(kCGImageSourceCreateThumbnailWithTransform))
    };
    let forever = NSNumber::new_u32(0);
    let file_props = dict(&[gif_key], &[&*dict(&[loop_key], &[&*forever])]);
    // SAFETY: as above.
    unsafe { CGImageDestinationSetProperties(dest.0, (&*file_props as *const NSDictionary<NSString, AnyObject>).cast()) };
    let (yes, side) = (NSNumber::new_bool(true), NSNumber::new_u32(MAX_SIDE));
    let thumb = dict(&[always, max_px, transform], &[&*yes, &*side, &*yes]);
    for (jpeg, secs) in frames {
        let data = NSData::with_bytes(jpeg);
        // SAFETY: as above.
        let src = Owned(unsafe { CGImageSourceCreateWithData((&*data as *const NSData).cast(), std::ptr::null()) });
        if src.0.is_null() {
            return Err("a frame does not decode");
        }
        // SAFETY: as above; index 0 of a one-picture JPEG.
        let img = Owned(unsafe { CGImageSourceCreateThumbnailAtIndex(src.0, 0, (&*thumb as *const NSDictionary<NSString, AnyObject>).cast()) });
        if img.0.is_null() {
            return Err("a frame does not decode");
        }
        let delay = NSNumber::new_f64(secs.clamp(0.1, 10.0));
        let props = dict(&[gif_key], &[&*dict(&[delay_key], &[&*delay])]);
        // SAFETY: as above; the destination copies what it needs from the image.
        unsafe { CGImageDestinationAddImage(dest.0, img.0, (&*props as *const NSDictionary<NSString, AnyObject>).cast()) };
    }
    // SAFETY: as above; called once, after every frame.
    if !unsafe { CGImageDestinationFinalize(dest.0) } {
        return Err("the GIF could not be written");
    }
    Ok(out.to_vec())
}

/// The number of pictures in a GIF and the first one's size, by reading its blocks (selftest and
/// unit tests: the export is a real animation, not one frame).
#[cfg(any(test, feature = "selftest"))]
pub fn count_frames(gif: &[u8]) -> Option<(usize, u16, u16)> {
    if gif.len() < 13 || !(gif.starts_with(b"GIF89a") || gif.starts_with(b"GIF87a")) {
        return None;
    }
    let (w, h) = (u16::from_le_bytes([gif[6], gif[7]]), u16::from_le_bytes([gif[8], gif[9]]));
    let mut i = 13 + if gif[10] & 0x80 != 0 { 3 << ((gif[10] & 7) + 1) } else { 0 };
    let skip_blocks = |mut i: usize| -> Option<usize> {
        loop {
            let n = *gif.get(i)? as usize;
            i += 1 + n;
            if n == 0 {
                return Some(i);
            }
        }
    };
    let mut n = 0;
    loop {
        match *gif.get(i)? {
            0x3B => return Some((n, w, h)),
            0x21 => i = skip_blocks(i + 2)?,
            0x2C => {
                let flags = *gif.get(i + 9)?;
                i += 10 + if flags & 0x80 != 0 { 3 << ((flags & 7) + 1) } else { 0 };
                i = skip_blocks(i + 1)?; // the LZW minimum code size, then the data blocks
                n += 1;
            }
            _ => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: &[u8] = include_bytes!("../../tests-fixtures/gif/red.jpg");
    const BLUE: &[u8] = include_bytes!("../../tests-fixtures/gif/blue.jpg");

    #[test]
    fn two_jpegs_make_a_two_frame_looping_gif() {
        let gif = encode(&[(RED, 0.5), (BLUE, 1.0)]).unwrap();
        assert_eq!(count_frames(&gif), Some((2, 64, 40)));
        assert!(gif.windows(11).any(|w| w == b"NETSCAPE2.0"), "it loops");
    }

    #[test]
    fn bad_input_is_an_error_not_a_crash() {
        assert_eq!(encode(&[]), Err("no frames"));
        assert_eq!(encode(&[(b"not a picture", 1.0)]), Err("a frame does not decode"));
        assert_eq!(count_frames(b"GIF89a"), None);
        assert_eq!(count_frames(&[0u8; 40]), None);
    }
}
