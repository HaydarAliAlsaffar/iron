// Windows: gif_creator's encoder (mac/gif.rs on the Mac). The recorded screenshots (JPEGs) become
// one animated GIF. WIC (part of Windows) decodes each frame, scales it down and picks its 256
// colors; the GIF file itself (header, loop block, delays, LZW data) is written here, by hand, so no
// crate is added. Any thread: COM is set up for the call.
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};

/// Longest side of a frame in the GIF, in pixels (as on the Mac).
pub const MAX_SIDE: u32 = 800;

/// One frame: its size, its 256-color palette (0xAARRGGBB) and one palette index per pixel.
struct Indexed {
    w: u32,
    h: u32,
    colors: Vec<u32>,
    px: Vec<u8>,
}

/// Frames (JPEG bytes, seconds shown) to one GIF that loops forever.
pub fn encode(frames: &[(&[u8], f64)]) -> Result<Vec<u8>, String> {
    // SAFETY: COM set up for this thread for the call, and taken down only if this call set it up.
    let inited = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    let out = (|| {
        let e = |e: windows::core::Error| e.message().to_string();
        // SAFETY: plain COM calls on this thread; every buffer outlives the calls that use it.
        let f: IWICImagingFactory = unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }.map_err(e)?;
        let mut done = Vec::with_capacity(frames.len());
        for (jpeg, _) in frames {
            done.push(index(&f, jpeg)?);
        }
        let (w, h) = done.iter().fold((1, 1), |a, x| (a.0.max(x.w), a.1.max(x.h)));
        Ok(write(&done, &frames.iter().map(|x| x.1).collect::<Vec<_>>(), w, h))
    })();
    if inited {
        // SAFETY: pairs the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    }
    out
}

/// One JPEG to a scaled, 256-color frame.
fn index(f: &IWICImagingFactory, jpeg: &[u8]) -> Result<Indexed, String> {
    let e = |e: windows::core::Error| e.message().to_string();
    // SAFETY: plain COM calls; `jpeg` and the output buffers live across them.
    unsafe {
        let input = f.CreateStream().map_err(e)?;
        input.InitializeFromMemory(jpeg).map_err(e)?;
        let dec = f.CreateDecoderFromStream(&input, std::ptr::null(), WICDecodeMetadataCacheOnDemand).map_err(e)?;
        let src = dec.GetFrame(0).map_err(e)?;
        let (mut w0, mut h0) = (0u32, 0u32);
        src.GetSize(&mut w0, &mut h0).map_err(e)?;
        if w0 == 0 || h0 == 0 {
            return Err("empty frame".into());
        }
        let k = (f64::from(MAX_SIDE) / f64::from(w0.max(h0))).min(1.0);
        let (w, h) = (((f64::from(w0) * k).round() as u32).max(1), ((f64::from(h0) * k).round() as u32).max(1));
        let scaler = f.CreateBitmapScaler().map_err(e)?;
        scaler.Initialize(&src, w, h, WICBitmapInterpolationModeFant).map_err(e)?;
        let rgb = f.CreateFormatConverter().map_err(e)?;
        rgb.Initialize(&scaler, &GUID_WICPixelFormat24bppBGR, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).map_err(e)?;
        // A bitmap in memory, so the palette and the indexing read the same pixels once.
        let bmp = f.CreateBitmapFromSource(&rgb, WICBitmapCacheOnLoad).map_err(e)?;
        let pal = f.CreatePalette().map_err(e)?;
        pal.InitializeFromBitmap(&bmp, 256, false).map_err(e)?;
        let conv = f.CreateFormatConverter().map_err(e)?;
        conv.Initialize(&bmp, &GUID_WICPixelFormat8bppIndexed, WICBitmapDitherTypeErrorDiffusion, &pal, 0.0, WICBitmapPaletteTypeCustom).map_err(e)?;
        let stride = (w as usize).div_ceil(4) * 4;
        let mut buf = vec![0u8; stride * h as usize];
        conv.CopyPixels(std::ptr::null(), stride as u32, &mut buf).map_err(e)?;
        let mut px = Vec::with_capacity(w as usize * h as usize);
        for row in buf.chunks(stride).take(h as usize) {
            px.extend_from_slice(&row[..w as usize]);
        }
        let n = pal.GetColorCount().map_err(e)?.clamp(1, 256);
        let mut colors = vec![0u32; n as usize];
        let mut got = 0u32;
        pal.GetColors(&mut colors, &mut got).map_err(e)?;
        colors.truncate(got.clamp(1, 256) as usize);
        Ok(Indexed { w, h, colors, px })
    }
}

/// The GIF file: header, loop block, then each frame with its delay and own color table.
fn write(frames: &[Indexed], secs: &[f64], w: u32, h: u32) -> Vec<u8> {
    let u16le = |v: u32| (v.min(65_535) as u16).to_le_bytes();
    let mut out = Vec::new();
    out.extend_from_slice(b"GIF89a");
    out.extend_from_slice(&u16le(w));
    out.extend_from_slice(&u16le(h));
    out.extend_from_slice(&[0, 0, 0]);
    // Loop forever (the NETSCAPE2.0 block, count 0).
    out.extend_from_slice(&[0x21, 0xFF, 0x0B]);
    out.extend_from_slice(b"NETSCAPE2.0");
    out.extend_from_slice(&[0x03, 0x01, 0x00, 0x00, 0x00]);
    for (fr, s) in frames.iter().zip(secs) {
        let cs = (s.clamp(0.1, 10.0) * 100.0).round() as u32;
        // Graphic control: keep the frame (disposal 1), its delay, no transparency.
        out.extend_from_slice(&[0x21, 0xF9, 0x04, 0x04]);
        out.extend_from_slice(&u16le(cs));
        out.extend_from_slice(&[0x00, 0x00]);
        // Image descriptor at 0,0 with a local table of 256 colors.
        out.push(0x2C);
        out.extend_from_slice(&[0, 0, 0, 0]);
        out.extend_from_slice(&u16le(fr.w));
        out.extend_from_slice(&u16le(fr.h));
        out.push(0x80 | 7);
        for i in 0..256 {
            let c = fr.colors.get(i).copied().unwrap_or(0);
            out.extend_from_slice(&[(c >> 16) as u8, (c >> 8) as u8, c as u8]);
        }
        out.push(8);
        for block in lzw(&fr.px).chunks(255) {
            out.push(block.len() as u8);
            out.extend_from_slice(block);
        }
        out.push(0);
    }
    out.push(0x3B);
    out
}

/// GIF's LZW for 8-bit indices (code sizes 9 to 12 bits, a clear code when the table is full),
/// the classic `compress` order, so every decoder reads it.
fn lzw(px: &[u8]) -> Vec<u8> {
    const CLEAR: u32 = 256;
    const EOI: u32 = 257;
    const MAX_CODE: u32 = 4096;
    struct W {
        out: Vec<u8>,
        acc: u64,
        n: u32,
        bits: u32,
        maxcode: u32,
        free: u32,
        clear: bool,
    }
    impl W {
        fn put(&mut self, code: u32) {
            self.acc |= u64::from(code) << self.n;
            self.n += self.bits;
            while self.n >= 8 {
                self.out.push(self.acc as u8);
                self.acc >>= 8;
                self.n -= 8;
            }
            if self.free > self.maxcode || self.clear {
                if self.clear {
                    self.bits = 9;
                    self.maxcode = 511;
                    self.clear = false;
                } else {
                    self.bits += 1;
                    self.maxcode = if self.bits == 12 { MAX_CODE } else { (1 << self.bits) - 1 };
                }
            }
        }
    }
    let mut w = W { out: Vec::new(), acc: 0, n: 0, bits: 9, maxcode: 511, free: EOI + 1, clear: false };
    let mut dict: std::collections::HashMap<(u32, u8), u32> = std::collections::HashMap::new();
    w.put(CLEAR);
    let Some((&first, rest)) = px.split_first() else {
        w.put(EOI);
        if w.n > 0 {
            w.out.push(w.acc as u8);
        }
        return w.out;
    };
    let mut ent = u32::from(first);
    for &c in rest {
        if let Some(&code) = dict.get(&(ent, c)) {
            ent = code;
            continue;
        }
        w.put(ent);
        if w.free < MAX_CODE {
            dict.insert((ent, c), w.free);
            w.free += 1;
        } else {
            // The table is full: start over.
            dict.clear();
            w.free = EOI + 1;
            w.clear = true;
            w.put(CLEAR);
        }
        ent = u32::from(c);
    }
    w.put(ent);
    w.put(EOI);
    if w.n > 0 {
        w.out.push(w.acc as u8);
    }
    w.out
}
