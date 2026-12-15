// A JPEG of a tab's page for the agent's `screenshot` tool on Windows (the side of mac/shot.rs). The
// picture comes from WebView2's DevTools call Page.captureScreenshot (a PNG), then Windows Imaging
// (WIC, part of Windows) scales it, paints the secret fields black and packs it as a JPEG of at most
// 1 MB. No new library. Main thread only.
use crate::shotmask::{crop_mask, paint, Frame, Mask, MAX_BYTES, MAX_WIDTH, QUALITIES};
use windows::core::{w, GUID, PWSTR};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::StructuredStorage::PROPBAG2;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER, STREAM_SEEK_CUR};
use windows::Win32::System::Variant::{VARIANT, VT_R4};

/// The answer: the JPEG, the view in CSS pixels as agent.js saw it, and the full picture's width
/// in pixels at scale 1 (as on the Mac).
pub type Picture = (Vec<u8>, [f64; 2], f64);

#[derive(serde::Deserialize)]
struct Rects {
    ok: bool,
    w: f64,
    h: f64,
    r: Vec<[f64; 4]>,
}

fn parse_rects(text: &str) -> Result<Mask, String> {
    let r: Rects = serde_json::from_str(text).map_err(|_| "bad rects".to_string())?;
    if !r.ok || !(r.w >= 1.0 && r.h >= 1.0) || r.r.iter().flatten().any(|v| !v.is_finite()) {
        return Err("cannot be sure no secret is on screen".into());
    }
    Ok(Mask { w: r.w, h: r.h, rects: r.r })
}

/// Screenshot of tab `label` with its secret fields painted over. Like the Mac: agent.js lists the
/// secret boxes, the picture is taken, then the boxes are listed again and must be the same (or the
/// page moved and there is no picture). `nav`: the page number agent.js gets.
pub fn snapshot(label: &str, nav: u32, args: &serde_json::Value, frame: Frame, reply: std::sync::mpsc::Sender<Result<Picture, String>>) {
    let js = crate::winview::agent_script(nav, "rects", args);
    let label = label.to_string();
    let js2 = js.clone();
    crate::winview::agent_eval(&label.clone(), js, move |first| {
        let (first_text, mask) = match first.and_then(|t| parse_rects(&t).map(|m| (t, m))) {
            Ok(x) => x,
            Err(e) => return drop(reply.send(Err(e))),
        };
        let view = [mask.w, mask.h];
        let (clip, mask, width) = match frame.crop {
            None => ([0.0, 0.0, mask.w, mask.h], mask, None),
            Some(c) => {
                let clip = [c[0] * mask.w, c[1] * mask.h, c[2] * mask.w, c[3] * mask.h];
                if clip[2] < 1.0 || clip[3] < 1.0 {
                    return drop(reply.send(Err("the region is too small".into())));
                }
                // The region fills a picture that fits in MAX_WIDTH x MAX_WIDTH pixels, times scale.
                let px = MAX_WIDTH * (clip[2] / clip[3]).min(1.0) * frame.scale;
                (clip, crop_mask(mask, c), Some(px.floor().max(1.0)))
            }
        };
        let params = serde_json::json!({
            "format": "png",
            "clip": { "x": clip[0], "y": clip[1], "width": clip[2], "height": clip[3], "scale": 1 },
            "fromSurface": true,
            "captureBeyondViewport": false,
        });
        let l2 = label.clone();
        // A background tab is not drawn: show it below everything for the picture, then hide it again.
        let shown = crate::winview::show_for_picture(&label);
        crate::winview::devtools_on(&label, "Page.captureScreenshot", &params, move |r| {
            if shown {
                crate::winview::hide_again(&l2);
            }
            let png = match r.ok().and_then(|a| a.get("data").and_then(|d| d.as_str()).and_then(|d| crate::winview::unbase64(d))) {
                Some(p) => p,
                None => return drop(reply.send(Err("no picture".into()))),
            };
            let pic = encode(&png, &mask, frame, width, view[0]);
            // The boxes must be what they were when the picture was taken.
            crate::winview::agent_eval(&l2, js2, move |second| {
                let _ = reply.send(match (pic, second) {
                    (Ok((jpeg, full)), Ok(t)) if t == first_text => Ok((jpeg, view, full)),
                    (Err(e), _) => Err(e),
                    _ => Err("the page moved while the picture was taken".into()),
                });
            });
        });
    });
}

/// PNG in, JPEG out: scaled (`width` in pixels, or the full width at `frame.scale`), the mask painted.
/// Returns the JPEG and the full picture's width at scale 1.
fn encode(png: &[u8], mask: &Mask, frame: Frame, width: Option<f64>, view_w: f64) -> Result<(Vec<u8>, f64), String> {
    let e = |e: windows::core::Error| e.message().to_string();
    // SAFETY: plain COM calls on this thread (COM is set up on the main thread by WebView2); every
    // buffer outlives the objects that read or write it.
    unsafe {
        let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).map_err(e)?;
        let input = f.CreateStream().map_err(e)?;
        input.InitializeFromMemory(png).map_err(e)?;
        let dec = f.CreateDecoderFromStream(&input, std::ptr::null(), WICDecodeMetadataCacheOnDemand).map_err(e)?;
        let src = dec.GetFrame(0).map_err(e)?;
        let (mut w0, mut h0) = (0u32, 0u32);
        src.GetSize(&mut w0, &mut h0).map_err(e)?;
        if w0 == 0 || h0 == 0 {
            return Err("the tab has no size".into());
        }
        // Pixels per CSS pixel (2 on a 200% screen), from the picture itself.
        let dpr = (f64::from(w0) / (if frame.crop.is_some() { f64::from(w0) } else { view_w })).max(0.1);
        let full = (MAX_WIDTH).min(view_w * dpr).floor().max(1.0);
        let w = width.unwrap_or((full * frame.scale).floor()).clamp(1.0, MAX_WIDTH) as u32;
        let h = ((f64::from(h0) * f64::from(w) / f64::from(w0)).round() as u32).max(1);
        let scaler = f.CreateBitmapScaler().map_err(e)?;
        scaler.Initialize(&src, w, h, WICBitmapInterpolationModeFant).map_err(e)?;
        let conv = f.CreateFormatConverter().map_err(e)?;
        conv.Initialize(&scaler, &GUID_WICPixelFormat24bppBGR, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).map_err(e)?;
        let stride = (w as usize * 3).div_ceil(4) * 4;
        let mut px = vec![0u8; stride * h as usize];
        conv.CopyPixels(std::ptr::null(), stride as u32, &mut px).map_err(e)?;
        paint(&mut px, w as usize, h as usize, 3, stride, mask);
        let bmp = f.CreateBitmapFromMemory(w, h, &GUID_WICPixelFormat24bppBGR, stride as u32, &px).map_err(e)?;
        let mut out = vec![0u8; MAX_BYTES];
        for q in QUALITIES {
            if let Ok(n) = jpeg(&f, &bmp, w, h, q as f32, &mut out) {
                return Ok((out[..n].to_vec(), full));
            }
        }
        Err("the picture is over 1 MB".into())
    }
}

/// One JPEG try at quality `q` into `out`. Err if it does not fit.
unsafe fn jpeg(f: &IWICImagingFactory, bmp: &IWICBitmap, w: u32, h: u32, q: f32, out: &mut [u8]) -> windows::core::Result<usize> {
    unsafe {
        let stream = f.CreateStream()?;
        stream.InitializeFromMemory(out)?;
        let enc = f.CreateEncoder(&GUID_ContainerFormatJpeg, std::ptr::null())?;
        enc.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let (mut fr, mut props) = (None, None);
        enc.CreateNewFrame(&mut fr, &mut props)?;
        let (fr, props) = (fr.ok_or_else(windows::core::Error::empty)?, props.ok_or_else(windows::core::Error::empty)?);
        let opt = PROPBAG2 { pstrName: PWSTR(w!("ImageQuality").as_ptr() as *mut u16), ..Default::default() };
        let mut v = VARIANT::default();
        (*v.Anonymous.Anonymous).vt = VT_R4;
        (*v.Anonymous.Anonymous).Anonymous.fltVal = q;
        props.Write(1, &opt, &v)?;
        fr.Initialize(&props)?;
        fr.SetSize(w, h)?;
        let mut fmt: GUID = GUID_WICPixelFormat24bppBGR;
        fr.SetPixelFormat(&mut fmt)?;
        fr.WriteSource(bmp, std::ptr::null())?;
        fr.Commit()?;
        enc.Commit()?;
        let mut pos = 0u64;
        stream.Seek(0, STREAM_SEEK_CUR, Some(&mut pos))?;
        Ok(pos as usize)
    }
}
