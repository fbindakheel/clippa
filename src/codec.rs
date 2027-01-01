//! Encoding and decoding. PNG and WebP are pure Rust; JPEG and decoding use the WIC codecs
//! that ship with Windows.
use crate::image::Image;
use crate::win;
use std::path::Path;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::StructuredStorage::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Variant::VARIANT;
use windows::core::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Png,
    Jpeg,
    Webp,
    Bmp,
}
impl Format {
    pub const ALL: [Format; 4] = [Format::Png, Format::Jpeg, Format::Webp, Format::Bmp];
    pub fn ext(self) -> &'static str {
        match self {
            Format::Png => "png",
            Format::Jpeg => "jpg",
            Format::Webp => "webp",
            Format::Bmp => "bmp",
        }
    }
    pub fn from_ext(s: &str) -> Option<Format> {
        match s.to_ascii_lowercase().as_str() {
            "png" => Some(Format::Png),
            "jpg" | "jpeg" => Some(Format::Jpeg),
            "webp" => Some(Format::Webp),
            "bmp" => Some(Format::Bmp),
            _ => None,
        }
    }
}

fn fail(e: impl std::fmt::Display) -> Error {
    Error::new(E_FAIL, e.to_string())
}

pub fn encode(img: &Image, f: Format, quality: u32) -> Result<Vec<u8>> {
    match f {
        Format::Png => encode_png(img, false),
        Format::Jpeg => encode_jpeg(img, quality),
        Format::Webp => encode_webp(img),
        Format::Bmp => Ok(encode_bmp(img)),
    }
}

/// RGB when opaque, RGBA otherwise.
fn packed(img: &Image) -> (Vec<u8>, bool) {
    if img.is_opaque() {
        let mut v = vec![0; img.px.len() / 4 * 3];
        for (d, s) in v.chunks_exact_mut(3).zip(img.px.chunks_exact(4)) {
            d.copy_from_slice(&[s[2], s[1], s[0]]);
        }
        (v, false)
    } else {
        let mut v = img.px.clone();
        v.chunks_exact_mut(4).for_each(|p| p.swap(0, 2));
        (v, true)
    }
}

/// `fast` favours latency (clipboard); otherwise size (files).
pub fn encode_png(img: &Image, fast: bool) -> Result<Vec<u8>> {
    let (data, alpha) = packed(img);
    let mut out = Vec::with_capacity(data.len() / 8 + 1024);
    let mut e = png::Encoder::new(&mut out, img.w, img.h);
    e.set_color(if alpha { png::ColorType::Rgba } else { png::ColorType::Rgb });
    e.set_depth(png::BitDepth::Eight);
    e.set_compression(if fast { png::Compression::Fastest } else { png::Compression::Balanced });
    let mut w = e.write_header().map_err(fail)?;
    w.write_image_data(&data).map_err(fail)?;
    w.finish().map_err(fail)?;
    Ok(out)
}

fn encode_webp(img: &Image) -> Result<Vec<u8>> {
    let (data, alpha) = packed(img);
    let mut out = Vec::new();
    let c = if alpha { image_webp::ColorType::Rgba8 } else { image_webp::ColorType::Rgb8 };
    image_webp::WebPEncoder::new(&mut out).encode(&data, img.w, img.h, c).map_err(fail)?;
    Ok(out)
}

/// JPEG and BMP have no alpha: composite over white.
fn rgb_over_white(img: &Image) -> (Vec<u8>, usize) {
    let stride = (img.w as usize * 3).next_multiple_of(4);
    let mut v = vec![0; stride * img.h as usize];
    for (d, s) in v.chunks_exact_mut(stride).zip(img.px.chunks_exact(img.stride())) {
        for (d, s) in d.chunks_exact_mut(3).zip(s.chunks_exact(4)) {
            let a = s[3] as u32;
            for k in 0..3 {
                d[k] = ((s[k] as u32 * a + 255 * (255 - a) + 127) / 255) as u8;
            }
        }
    }
    (v, stride)
}

fn encode_bmp(img: &Image) -> Vec<u8> {
    let (px, stride) = rgb_over_white(img);
    let mut o = Vec::with_capacity(54 + px.len());
    o.extend_from_slice(b"BM");
    for v in [54 + px.len() as u32, 0, 54, 40, img.w, img.h, 1 | (24 << 16), 0, px.len() as u32, 3780, 3780, 0, 0] {
        o.extend_from_slice(&v.to_le_bytes());
    }
    for r in px.chunks_exact(stride).rev() {
        o.extend_from_slice(r);
    }
    o
}

pub fn com_init() {
    // SAFETY: repeat initialisation on a thread is harmless and the role processes never uninitialise.
    unsafe { _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
}

pub fn wic() -> Result<IWICImagingFactory> {
    com_init();
    // SAFETY: COM is initialised above.
    unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
}

fn encode_jpeg(img: &Image, quality: u32) -> Result<Vec<u8>> {
    let (px, stride) = rgb_over_white(img);
    let wic = wic()?;
    // SAFETY: plain COM calls; the HGLOBAL is owned by the stream and only read while locked.
    unsafe {
        let stream = CreateStreamOnHGlobal(HGLOBAL::default(), true)?;
        let enc = wic.CreateEncoder(&GUID_ContainerFormatJpeg, std::ptr::null())?;
        enc.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let (mut frame, mut bag) = (None, None);
        enc.CreateNewFrame(&mut frame, &mut bag)?;
        let frame = frame.ok_or(E_FAIL)?;
        if let Some(bag) = &bag {
            let mut name = win::wide("ImageQuality");
            let p = PROPBAG2 { pstrName: PWSTR(name.as_mut_ptr()), ..Default::default() };
            bag.Write(1, &p, &VARIANT::from(quality.clamp(1, 100) as f32 / 100.0))?;
        }
        frame.Initialize(bag.as_ref())?;
        frame.SetSize(img.w, img.h)?;
        let mut f = GUID_WICPixelFormat24bppBGR;
        frame.SetPixelFormat(&mut f)?;
        frame.WritePixels(img.h, stride as u32, &px)?;
        frame.Commit()?;
        enc.Commit()?;
        let mut st = STATSTG::default();
        stream.Stat(&mut st, STATFLAG_NONAME)?;
        let mut out = vec![0u8; st.cbSize as usize];
        stream.Seek(0, STREAM_SEEK_SET, None)?;
        let mut n = 0;
        stream.Read(out.as_mut_ptr() as *mut _, out.len() as u32, Some(&mut n)).ok()?;
        out.truncate(n as usize);
        Ok(out)
    }
}

/// Decodes any image WIC understands. `max` bounds the longest side, for thumbnails.
pub fn load(path: &Path, max: Option<u32>) -> Result<Image> {
    let wic = wic()?;
    let p = win::wide(path);
    // SAFETY: the buffer passed to CopyPixels matches the stride and height given.
    unsafe {
        let dec = wic.CreateDecoderFromFilename(
            PCWSTR(p.as_ptr()),
            None,
            GENERIC_READ,
            WICDecodeMetadataCacheOnDemand,
        )?;
        let frame = dec.GetFrame(0)?;
        let (mut w, mut h) = (0, 0);
        frame.GetSize(&mut w, &mut h)?;
        if w == 0 || h == 0 || w as u64 * h as u64 > 400_000_000 {
            return Err(fail("unsupported image size"));
        }
        let mut src: IWICBitmapSource = frame.cast()?;
        if let Some(m) = max
            && w.max(h) > m
        {
            let k = m as f32 / w.max(h) as f32;
            (w, h) = (((w as f32 * k) as u32).max(1), ((h as f32 * k) as u32).max(1));
            let s = wic.CreateBitmapScaler()?;
            s.Initialize(&src, w, h, WICBitmapInterpolationModeFant)?;
            src = s.cast()?;
        }
        let c = wic.CreateFormatConverter()?;
        c.Initialize(
            &src,
            &GUID_WICPixelFormat32bppBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )?;
        let mut img = Image::new(w, h);
        c.CopyPixels(std::ptr::null(), w * 4, &mut img.px)?;
        Ok(img)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::tests::noise;
    #[test]
    fn every_format_round_trips() {
        let img = noise(61, 33, 7);
        let dir = std::env::temp_dir().join(format!("clippa-codec-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for f in Format::ALL {
            let p = dir.join(format!("t.{}", f.ext()));
            std::fs::write(&p, encode(&img, f, 95).unwrap()).unwrap();
            // WebP decoding depends on an optional Windows codec, so use the encoder's own decoder.
            if f == Format::Webp {
                let b = std::fs::read(&p).unwrap();
                let mut d = image_webp::WebPDecoder::new(std::io::Cursor::new(b)).unwrap();
                let mut v = vec![0; d.output_buffer_size().unwrap()];
                d.read_image(&mut v).unwrap();
                assert!(v == packed(&img).0);
                continue;
            }
            let back = load(&p, None).unwrap();
            assert_eq!((back.w, back.h), (61, 33));
            if f != Format::Jpeg {
                assert!(back == img, "{f:?} must be lossless");
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn alpha_survives_png_and_is_white_in_bmp() {
        let mut img = noise(8, 8, 2);
        img.fill(Rect::new(0, 0, 4, 4), [255, 255, 255, 0]);
        let p = std::env::temp_dir().join(format!("clippa-a-{}.png", std::process::id()));
        std::fs::write(&p, encode_png(&img, true).unwrap()).unwrap();
        assert!(load(&p, None).unwrap() == img);
        std::fs::remove_file(p).unwrap();
        let (v, _) = rgb_over_white(&img);
        assert_eq!(&v[..3], &[255, 255, 255]);
    }
    use crate::win::Rect;
}
