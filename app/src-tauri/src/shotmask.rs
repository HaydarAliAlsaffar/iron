// The parts of a page screenshot that are the same on every system (mac/shot.rs, winshot.rs): the
// size limits, the boxes of secret fields to paint over, and a zoom's region.

/// Widest picture, in pixels.
pub const MAX_WIDTH: f64 = 1280.0;
/// Biggest JPEG, in bytes.
pub const MAX_BYTES: usize = 1 << 20;
/// JPEG qualities tried in turn until one fits.
pub const QUALITIES: [f64; 4] = [0.7, 0.5, 0.3, 0.15];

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

