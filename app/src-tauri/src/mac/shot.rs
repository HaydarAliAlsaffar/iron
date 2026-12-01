// A JPEG of a tab's page for the `screenshot` tool (Phase 3 step 4). WebKit draws the page into an
// image on its own (it works for hidden tabs too, spike 09 f). Main thread only. The image is scaled
// to at most 1280 pixels wide and packed as a JPEG of at most 1 MB, at a lower quality if needed.
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep, NSImage, NSImageCompressionFactor};
use objc2_foundation::{NSDictionary, NSError, NSNumber, NSPoint, NSRect, NSSize};
use objc2_web_kit::{WKSnapshotConfiguration, WKWebView};

/// Widest picture, in pixels.
pub const MAX_WIDTH: f64 = 1280.0;
/// Biggest JPEG, in bytes.
pub const MAX_BYTES: usize = 1 << 20;
/// JPEG qualities tried in turn until one fits.
const QUALITIES: [f64; 4] = [0.7, 0.5, 0.3, 0.15];

/// The viewport as agent.js saw it (CSS pixels) and the boxes to paint over: [x, y, width, height].
pub struct Mask {
    pub w: f64,
    pub h: f64,
    pub rects: Vec<[f64; 4]>,
}

/// Paint the mask's boxes black in a bitmap of `w` x `h` pixels, `bpp` bytes per pixel (not samples:
/// a 3-sample pixel may take 4 bytes) and `bpr` bytes per row. A box is grown by 2 CSS pixels each side and cut to the picture.
pub fn paint(px: &mut [u8], w: usize, h: usize, bpp: usize, bpr: usize, mask: &Mask) {
    let (sx, sy) = (w as f64 / mask.w, h as f64 / mask.h);
    for [x, y, bw, bh] in &mask.rects {
        let x0 = (((x - 2.0) * sx).floor().max(0.0) as usize).min(w);
        let x1 = (((x + bw + 2.0) * sx).ceil().max(0.0) as usize).min(w);
        let y0 = (((y - 2.0) * sy).floor().max(0.0) as usize).min(h);
        let y1 = (((y + bh + 2.0) * sy).ceil().max(0.0) as usize).min(h);
        for row in y0..y1 {
            for col in x0..x1 {
                let o = row * bpr + col * bpp;
                px[o..o + 3].fill(0);
            }
        }
    }
}

/// Which part of the view, and how big (CiC round 3). `crop`: a zoom's region as parts of the view,
/// [x, y, width, height] from 0 to 1 (None: all of it). `scale` (0.1 to 1) makes the picture smaller.
#[derive(Clone, Copy, Debug)]
pub struct Frame {
    pub crop: Option<[f64; 4]>,
    pub scale: f64,
}

/// The mask for a zoom: the boxes moved into the region, which becomes the whole picture.
pub fn crop_mask(mask: Mask, [fx, fy, fw, fh]: [f64; 4]) -> Mask {
    let (x0, y0) = (fx * mask.w, fy * mask.h);
    Mask { w: fw * mask.w, h: fh * mask.h, rects: mask.rects.iter().map(|[x, y, w, h]| [x - x0, y - y0, *w, *h]).collect() }
}

/// Take the snapshot with the mask painted over. `done` runs once, later, on the main thread (or at
/// once on an early failure), with the JPEG and the width in pixels of the full picture at scale 1
/// (computer's coordinates are pixels in that one).
pub fn take(view: &WKWebView, mask: Mask, frame: Frame, done: impl Fn(Result<(Vec<u8>, f64), String>) + 'static) {
    let Some(mtm) = MainThreadMarker::new() else { return done(Err("not on the main thread".into())) };
    // Pixels per point: 2 on a Retina screen. The width is asked in points.
    let backing = view.window().map_or(1.0, |w| w.backingScaleFactor()).max(1.0);
    let size = view.frame().size;
    let points = (MAX_WIDTH / backing).floor().min(size.width.floor());
    if points < 1.0 {
        return done(Err("the tab has no size".into()));
    }
    let full = points * backing;
    // SAFETY: main thread; plain object creation.
    let cfg = unsafe { WKSnapshotConfiguration::new(mtm) };
    let (width, mask) = match frame.crop {
        None => ((points * frame.scale).floor().max(1.0), mask),
        Some(c) => {
            let rect = NSRect::new(NSPoint::new(c[0] * size.width, c[1] * size.height), NSSize::new(c[2] * size.width, c[3] * size.height));
            if rect.size.width < 1.0 || rect.size.height < 1.0 {
                return done(Err("the region is too small".into()));
            }
            // SAFETY: main thread; `rect` is WKSnapshotConfiguration's CGRect property (view points).
            // objc2-web-kit offers the typed setter only with a feature Iron does not turn on.
            let () = unsafe { objc2::msg_send![&*cfg, setRect: rect] };
            // The region fills a picture that fits in MAX_WIDTH x MAX_WIDTH pixels, times scale.
            let px = MAX_WIDTH * (rect.size.width / rect.size.height).min(1.0) * frame.scale;
            ((px / backing).floor().max(1.0), crop_mask(mask, c))
        }
    };
    // SAFETY: main thread; a property set with a valid number.
    unsafe { cfg.setSnapshotWidth(Some(&NSNumber::new_f64(width))) };
    let block = RcBlock::new(move |img: *mut NSImage, _err: *mut NSError| {
        // SAFETY: WebKit passes a live image or null, on the main thread. The error text is not used.
        let r = match unsafe { img.as_ref() } {
            Some(i) => encode(i, mtm, &mask).map(|j| (j, full)),
            None => Err("no picture".into()),
        };
        done(r);
    });
    // SAFETY: main thread; WebKit copies the block.
    unsafe { view.takeSnapshotWithConfiguration_completionHandler(Some(&cfg), &block) };
}

fn encode(img: &NSImage, mtm: MainThreadMarker, mask: &Mask) -> Result<Vec<u8>, String> {
    let tiff = img.TIFFRepresentation().ok_or("no picture data")?;
    let rep = NSBitmapImageRep::initWithData(mtm.alloc::<NSBitmapImageRep>(), &tiff).ok_or("no bitmap")?;
    if rep.pixelsWide() as f64 > MAX_WIDTH {
        return Err("the picture is wider than 1280 pixels".into());
    }
    let (w, h, bpp, bpr) = (rep.pixelsWide() as usize, rep.pixelsHigh() as usize, rep.bitsPerPixel() as usize / 8, rep.bytesPerRow() as usize);
    let p = rep.bitmapData();
    if p.is_null() || rep.samplesPerPixel() < 3 || bpp < 3 || rep.isPlanar() || rep.bitsPerSample() != 8 || w == 0 || h == 0 || bpr < w * bpp {
        return Err("an odd bitmap, so the secret fields cannot be painted over".into());
    }
    // SAFETY: the rep owns bpr * h bytes at `bitmapData`, alive while `rep` is, and nothing else touches them.
    paint(unsafe { std::slice::from_raw_parts_mut(p, bpr * h) }, w, h, bpp, bpr, mask);
    for q in QUALITIES {
        let num: Retained<NSNumber> = NSNumber::new_f64(q);
        let value: &AnyObject = &num;
        // SAFETY: NSImageCompressionFactor is AppKit's own key; its value is a number.
        let props = NSDictionary::<_, AnyObject>::from_slices(&[unsafe { NSImageCompressionFactor }], &[value]);
        // SAFETY: the properties are a dictionary of the right kind for JPEG.
        let jpeg = unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::JPEG, &props) }.map(|d| d.to_vec()).unwrap_or_default();
        if !jpeg.is_empty() && jpeg.len() <= MAX_BYTES {
            return Ok(jpeg);
        }
    }
    Err("the picture is over 1 MB".into())
}

/// What `analyse` counted: size, red and blue pixels, green pixels in the left and right half, and
/// dark pixels in the left half of the bottom fifth, and dark pixels anywhere.
#[cfg(feature = "selftest")]
pub struct Seen {
    pub w: usize,
    pub h: usize,
    pub red: usize,
    pub blue: usize,
    pub green_left: usize,
    pub green_right: usize,
    pub dark_left_bottom: usize,
    pub dark: usize,
}

/// Selftest: decode a JPEG and count colours (the fixture draws a red and a blue block and two
/// green fields), so "not blank" and "painted over" are facts. Main thread.
#[cfg(feature = "selftest")]
pub fn analyse(jpeg: &[u8]) -> Result<Seen, String> {
    let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
    let data = objc2_foundation::NSData::with_bytes(jpeg);
    let rep = NSBitmapImageRep::initWithData(mtm.alloc::<NSBitmapImageRep>(), &data).ok_or("the JPEG does not decode")?;
    let (w, h, spp, bpr) = (rep.pixelsWide() as usize, rep.pixelsHigh() as usize, rep.bitsPerPixel() as usize / 8, rep.bytesPerRow() as usize);
    let p = rep.bitmapData();
    if p.is_null() || spp < 3 || rep.isPlanar() || rep.bitsPerSample() != 8 {
        return Err(format!("odd bitmap: {spp} bytes per pixel, {} bits", rep.bitsPerSample()));
    }
    // SAFETY: the rep owns bpr * h bytes at `bitmapData`, alive while `rep` is.
    let px = unsafe { std::slice::from_raw_parts(p, bpr * h) };
    let (mut red, mut blue, mut gl, mut gr, mut dark, mut all_dark) = (0, 0, 0, 0, 0, 0);
    for y in 0..h {
        for x in 0..w {
            let o = y * bpr + x * spp;
            let (r, g, b) = (i32::from(px[o]), i32::from(px[o + 1]), i32::from(px[o + 2]));
            all_dark += usize::from(r < 50 && g < 50 && b < 50);
            if r > 170 && g < 60 && b < 70 {
                red += 1;
            } else if b > 150 && r < 50 && g < 110 {
                blue += 1;
            } else if g > 150 && r < 100 && b < 100 {
                if x < w / 2 {
                    gl += 1;
                } else {
                    gr += 1;
                }
            }
            if r < 50 && g < 50 && b < 50 && x < w / 2 && y > h * 4 / 5 {
                dark += 1;
            }
        }
    }
    Ok(Seen { w, h, red, blue, green_left: gl, green_right: gr, dark_left_bottom: dark, dark: all_dark })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_boxes_are_painted_black_and_nothing_else() {
        // A 20 x 10 pixel picture (2 pixels per CSS pixel), 4 samples per pixel, all white.
        let (w, h, spp, bpr) = (20, 10, 4, 80);
        let mut px = vec![255u8; bpr * h];
        paint(&mut px, w, h, spp, bpr, &Mask { w: 10.0, h: 5.0, rects: vec![[4.0, 1.0, 2.0, 2.0]] });
        let at = |x: usize, y: usize| px[y * bpr + x * spp..y * bpr + x * spp + 4].to_vec();
        // The box (x 4..6, y 1..3 CSS) grows by 2 CSS px each side: x 2..8 CSS, y 0..5 CSS, so 4..16 and 0..10 pixels.
        assert_eq!(at(4, 0), vec![0, 0, 0, 255], "the colour goes, the alpha stays");
        assert_eq!(at(15, 9), vec![0, 0, 0, 255]);
        assert_eq!(at(3, 5), vec![255; 4]);
        assert_eq!(at(16, 5), vec![255; 4]);
        // Boxes off the picture, and on its far edge, never write outside it.
        let mut px2 = vec![255u8; bpr * h];
        paint(&mut px2, w, h, spp, bpr, &Mask { w: 10.0, h: 5.0, rects: vec![[-50.0, -50.0, 10.0, 10.0], [9.0, 4.0, 500.0, 500.0], [f64::MAX, 0.0, 1.0, 1.0]] });
        assert_eq!(px2[bpr * 9 + 19 * spp], 0);
        assert_eq!(px2[0], 255);
    }

    #[test]
    fn a_zoom_moves_the_boxes_into_its_region() {
        // A 1000 x 800 CSS view; the zoom is its right half, lower quarter.
        let m = crop_mask(Mask { w: 1000.0, h: 800.0, rects: vec![[600.0, 700.0, 50.0, 20.0], [10.0, 10.0, 5.0, 5.0]] }, [0.5, 0.75, 0.5, 0.25]);
        assert_eq!((m.w, m.h), (500.0, 200.0));
        assert_eq!(m.rects[0], [100.0, 100.0, 50.0, 20.0], "inside the region: moved");
        // Outside: moved off the picture, so `paint` cuts it away.
        let (w, h, spp, bpr) = (50, 20, 4, 200);
        let mut px = vec![255u8; bpr * h];
        paint(&mut px, w, h, spp, bpr, &Mask { rects: vec![m.rects[1]], ..m });
        assert!(px.iter().all(|b| *b == 255), "the far box paints nothing");
    }
}
