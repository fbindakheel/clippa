//! Screen capture.
//!
//! * SDR: one GDI `BitBlt` of the composed desktop. No capture session, no D3D device, no border,
//!   nothing for overlays or recorders to notice, and the fastest option measured.
//! * HDR monitors: one DXGI Desktop Duplication frame in FP16, converted to SDR. Released at once.
//! * Covered windows: `PrintWindow`, so windows in front do not end up in the picture.
use crate::image::Image;
use crate::win::{self, Dib, Rect};
use std::ffi::c_void;
use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

#[derive(Clone, Debug)]
pub struct Monitor {
    pub rect: Rect,
    pub work: Rect,
    pub scale: f32,
    pub primary: bool,
    pub device: String,
    /// SDR white in scRGB units (1.0 = 80 nits) when HDR is on.
    pub hdr_white: Option<f32>,
}

pub fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn each(m: HMONITOR, _: HDC, _: *mut RECT, l: LPARAM) -> BOOL {
        // SAFETY: l is the Vec passed to EnumDisplayMonitors below, which is synchronous.
        unsafe {
            let v = &mut *(l.0 as *mut Vec<Monitor>);
            let mut i = MONITORINFOEXW::default();
            i.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
            if GetMonitorInfoW(m, &mut i.monitorInfo).as_bool() {
                let (mut dx, mut dy) = (96, 96);
                _ = GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
                v.push(Monitor {
                    rect: i.monitorInfo.rcMonitor.into(),
                    work: i.monitorInfo.rcWork.into(),
                    scale: dx as f32 / 96.0,
                    primary: i.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
                    device: win::from_wide(&i.szDevice),
                    hdr_white: None,
                });
            }
            true.into()
        }
    }
    let mut v: Vec<Monitor> = vec![];
    // SAFETY: synchronous enumeration into a live Vec.
    unsafe { _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut v as *mut _ as isize)) };
    for (dev, white) in hdr_outputs() {
        if let Some(m) = v.iter_mut().find(|m| m.device == dev) {
            m.hdr_white = Some(white);
        }
    }
    v.sort_by_key(|m| (!m.primary, m.rect.x, m.rect.y));
    v
}

/// GDI device names of outputs with HDR enabled, with their SDR white level.
fn hdr_outputs() -> Vec<(String, f32)> {
    let mut out = vec![];
    // SAFETY: buffers are sized by the system's own answer and every packet header is filled in.
    unsafe {
        let (mut np, mut nm) = (0, 0);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm).is_err() {
            return out;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
        if QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None)
            .is_err()
        {
            return out;
        }
        for p in &paths[..np as usize] {
            let head = |t, size: usize, src: bool| DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: t,
                size: size as u32,
                adapterId: if src { p.sourceInfo.adapterId } else { p.targetInfo.adapterId },
                id: if src { p.sourceInfo.id } else { p.targetInfo.id },
            };
            let mut c = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO {
                header: head(
                    DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
                    size_of::<DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO>(),
                    false,
                ),
                ..Default::default()
            };
            // Bit 1 of the flags is advancedColorEnabled.
            if DisplayConfigGetDeviceInfo(&mut c.header) != 0 || c.Anonymous.value & 2 == 0 {
                continue;
            }
            let mut w = DISPLAYCONFIG_SDR_WHITE_LEVEL {
                header: head(
                    DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
                    size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>(),
                    false,
                ),
                ..Default::default()
            };
            let white = if DisplayConfigGetDeviceInfo(&mut w.header) == 0 && w.SDRWhiteLevel > 0 {
                w.SDRWhiteLevel as f32 / 1000.0
            } else {
                1.0
            };
            let mut n = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                header: head(
                    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                    size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>(),
                    true,
                ),
                ..Default::default()
            };
            if DisplayConfigGetDeviceInfo(&mut n.header) == 0 {
                out.push((win::from_wide(&n.viewGdiDeviceName), white));
            }
        }
    }
    out
}

pub fn virtual_bounds(m: &[Monitor]) -> Rect {
    m.iter().fold(Rect::default(), |a, m| a.union(&m.rect))
}
pub fn monitor_at(m: &[Monitor], p: (i32, i32)) -> Option<&Monitor> {
    m.iter().find(|m| m.rect.contains(p)).or(m.first())
}
pub fn cursor_pos() -> (i32, i32) {
    let mut p = POINT::default();
    // SAFETY: valid out pointer.
    unsafe { _ = GetCursorPos(&mut p) };
    (p.x, p.y)
}

/// A frozen picture of part of the virtual desktop.
pub struct Frame {
    pub dib: Dib,
    /// Virtual-desktop position of the frame's top-left pixel.
    pub origin: (i32, i32),
    /// Monitors that came back completely black.
    pub blank: bool,
    pub backend: &'static str,
}
impl Frame {
    pub fn rect(&self) -> Rect {
        Rect::new(self.origin.0, self.origin.1, self.dib.w, self.dib.h)
    }
    /// Copies an area given in virtual-desktop coordinates.
    pub fn crop(&self, r: Rect) -> Image {
        let r = r.intersect(&self.rect()).offset(-self.origin.0, -self.origin.1);
        let (src, st) = (self.dib.bytes(), self.dib.w as usize * 4);
        let mut px = Vec::with_capacity((r.w * r.h * 4) as usize);
        for y in r.y..r.bottom() {
            let i = y as usize * st + r.x as usize * 4;
            px.extend_from_slice(&src[i..i + r.w as usize * 4]);
        }
        px.chunks_exact_mut(4).for_each(|p| p[3] = 255);
        Image { w: r.w as u32, h: r.h as u32, px }
    }
}

pub fn grab(rect: Rect, mons: &[Monitor], cursor: bool) -> Result<Frame> {
    if rect.is_empty() {
        return Err(Error::new(E_INVALIDARG, "The capture area is empty."));
    }
    let dib = gdi(rect)?;
    let mut f = Frame { dib, origin: (rect.x, rect.y), blank: false, backend: "gdi" };
    for m in mons {
        let part = m.rect.intersect(&rect);
        if part.is_empty() {
            continue;
        }
        let blank = m.hdr_white.is_none() && is_blank(&f, part);
        if m.hdr_white.is_some() || blank {
            // If duplication is unavailable (secure desktop, remote session), the GDI picture stays:
            // Windows has already converted it to SDR, only highlights are clipped.
            if let Ok(img) = duplicate(m) {
                if !(blank && img.px.chunks_exact(4).all(|p| p[..3] == [0, 0, 0])) {
                    paste(&mut f, &img, m.rect, part);
                    f.backend = "dxgi";
                } else {
                    f.blank = true;
                }
            } else {
                f.blank |= blank;
            }
        }
    }
    if cursor {
        draw_cursor(&f);
    }
    Ok(f)
}

fn paste(f: &mut Frame, img: &Image, at: Rect, part: Rect) {
    let (ox, oy, st) = (f.origin.0, f.origin.1, f.dib.w as usize * 4);
    let dst = f.dib.bytes_mut();
    for y in part.y..part.bottom() {
        let s = (y - at.y) as usize * img.stride() + (part.x - at.x) as usize * 4;
        let d = (y - oy) as usize * st + (part.x - ox) as usize * 4;
        let n = part.w as usize * 4;
        if s + n <= img.px.len() {
            dst[d..d + n].copy_from_slice(&img.px[s..s + n]);
        }
    }
}

fn is_blank(f: &Frame, part: Rect) -> bool {
    let (b, st) = (f.dib.bytes(), f.dib.w as usize);
    let p = part.offset(-f.origin.0, -f.origin.1);
    // A normal screen exits at the first row; only a truly black one is scanned in full.
    (p.y..p.bottom()).all(|y| {
        let i = (y as usize * st + p.x as usize) * 4;
        b[i..i + p.w as usize * 4].chunks_exact(4).all(|c| c[..3] == [0, 0, 0])
    })
}

pub fn gdi(r: Rect) -> Result<Dib> {
    let dib = Dib::new(r.w, r.h)?;
    // SAFETY: the screen DC is released on both paths.
    unsafe {
        let s = GetDC(None);
        if s.is_invalid() {
            return Err(Error::new(E_FAIL, "The screen is not accessible right now."));
        }
        let ok = BitBlt(dib.dc, 0, 0, r.w, r.h, Some(s), r.x, r.y, SRCCOPY);
        ReleaseDC(None, s);
        ok?;
    }
    Ok(dib)
}

fn draw_cursor(f: &Frame) {
    // SAFETY: icon bitmaps returned by GetIconInfo are owned by us and deleted here.
    unsafe {
        let mut c = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
        if GetCursorInfo(&mut c).is_err() || c.flags != CURSOR_SHOWING {
            return;
        }
        let mut i = ICONINFO::default();
        if GetIconInfo(c.hCursor.into(), &mut i).is_ok() {
            let (x, y) =
                (c.ptScreenPos.x - i.xHotspot as i32 - f.origin.0, c.ptScreenPos.y - i.yHotspot as i32 - f.origin.1);
            _ = DrawIconEx(f.dib.dc, x, y, c.hCursor.into(), 0, 0, 0, None, DI_NORMAL);
            _ = DeleteObject(i.hbmMask.into());
            _ = DeleteObject(i.hbmColor.into());
        }
    }
}

// ---- DXGI Desktop Duplication ----

struct FrameLease<'a>(&'a IDXGIOutputDuplication);
impl Drop for FrameLease<'_> {
    fn drop(&mut self) {
        // SAFETY: created only after a successful AcquireNextFrame.
        unsafe { _ = self.0.ReleaseFrame() }
    }
}

/// Grabs exactly one frame of one monitor; the session ends when this returns.
pub fn duplicate(m: &Monitor) -> Result<Image> {
    // SAFETY: COM objects are reference counted; the staging texture is mapped for reading and
    // unmapped before release; row reads stay within RowPitch * height.
    unsafe {
        let fac: IDXGIFactory1 = CreateDXGIFactory1()?;
        let (adapter, output) = find_output(&fac, &m.device)?;
        let (mut dev, mut ctx) = (None, None);
        D3D11CreateDevice(
            &adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut dev),
            None,
            Some(&mut ctx),
        )?;
        let (dev, ctx) = (dev.ok_or(E_FAIL)?, ctx.ok_or(E_FAIL)?);
        let dup = match output.cast::<IDXGIOutput5>() {
            Ok(o5) => o5.DuplicateOutput1(&dev, 0, &[DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_B8G8R8A8_UNORM])?,
            Err(_) => output.cast::<IDXGIOutput1>()?.DuplicateOutput(&dev)?,
        };
        for _ in 0..10 {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut res = None;
            match dup.AcquireNextFrame(50, &mut info, &mut res) {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => continue,
                Err(e) => return Err(e),
            }
            let _lease = FrameLease(&dup);
            // The first frame may carry only a pointer update and no picture yet.
            if info.LastPresentTime == 0 {
                continue;
            }
            let tex: ID3D11Texture2D = res.ok_or(E_FAIL)?.cast()?;
            let mut d = D3D11_TEXTURE2D_DESC::default();
            tex.GetDesc(&mut d);
            d.Usage = D3D11_USAGE_STAGING;
            d.BindFlags = 0;
            d.MiscFlags = 0;
            d.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            let mut st = None;
            dev.CreateTexture2D(&d, None, Some(&mut st))?;
            let st = st.ok_or(E_FAIL)?;
            ctx.CopyResource(&st, &tex);
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(&st, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
            let bpp = if d.Format == DXGI_FORMAT_R16G16B16A16_FLOAT { 8 } else { 4 };
            let rows: Vec<&[u8]> = (0..d.Height as usize)
                .map(|y| {
                    std::slice::from_raw_parts(
                        (map.pData as *const u8).add(y * map.RowPitch as usize),
                        d.Width as usize * bpp,
                    )
                })
                .collect();
            let img = if bpp == 8 {
                scrgb_to_srgb(&rows, d.Width, m.hdr_white.unwrap_or(1.0))
            } else {
                let mut px = rows.concat();
                px.chunks_exact_mut(4).for_each(|p| p[3] = 255);
                Image { w: d.Width, h: d.Height, px }
            };
            ctx.Unmap(&st, 0);
            // Duplication delivers the panel's native orientation.
            let turns = match dup.GetDesc().Rotation {
                DXGI_MODE_ROTATION_ROTATE90 => 1,
                DXGI_MODE_ROTATION_ROTATE180 => 2,
                DXGI_MODE_ROTATION_ROTATE270 => 3,
                _ => 0,
            };
            return Ok((0..turns).fold(img, |i, _| i.rotate_cw()));
        }
        Err(Error::new(E_FAIL, "The display did not deliver a frame."))
    }
}

unsafe fn find_output(fac: &IDXGIFactory1, device: &str) -> Result<(IDXGIAdapter1, IDXGIOutput)> {
    // SAFETY: enumeration ends with DXGI_ERROR_NOT_FOUND.
    unsafe {
        let mut a = 0;
        while let Ok(ad) = fac.EnumAdapters1(a) {
            let mut o = 0;
            while let Ok(out) = ad.EnumOutputs(o) {
                if win::from_wide(&out.GetDesc()?.DeviceName) == device {
                    return Ok((ad, out));
                }
                o += 1;
            }
            a += 1;
        }
        Err(Error::new(E_FAIL, "No matching display output."))
    }
}

fn half_to_f32(h: u16) -> f32 {
    let (s, e, m) = ((h >> 15) as u32, ((h >> 10) & 31) as u32, (h & 1023) as u32);
    let v = match e {
        0 => m as f32 * 2f32.powi(-24),
        31 => {
            if m == 0 {
                f32::INFINITY
            } else {
                f32::NAN
            }
        }
        _ => f32::from_bits(((e + 112) << 23) | (m << 13)),
    };
    if s == 1 { -v } else { v }
}

/// Maps linear scRGB to 8-bit sRGB relative to the SDR white level.
/// SDR content is reproduced exactly. Only when a real share of the picture is brighter than SDR
/// white does a shoulder above 75% keep highlight detail instead of clipping it.
fn tone_table(white: f32, shoulder: bool) -> Vec<u8> {
    const KNEE: f32 = 0.75;
    (0..=u16::MAX)
        .map(|h| {
            let v = half_to_f32(h) / white.max(0.1);
            let mut v = if v.is_nan() { 0.0 } else { v.max(0.0) };
            if shoulder && v > KNEE {
                let x = (v - KNEE) / (1.0 - KNEE);
                v = if x.is_finite() { KNEE + (1.0 - KNEE) * (x / (1.0 + x)) } else { 1.0 };
            }
            let v = v.min(1.0);
            let s = if v <= 0.0031308 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
            (s * 255.0 + 0.5) as u8
        })
        .collect()
}

fn scrgb_to_srgb(rows: &[&[u8]], w: u32, white: f32) -> Image {
    let chan = |p: &[u8], i: usize| u16::from_le_bytes([p[i], p[i + 1]]);
    let (mut bright, mut n) = (0u32, 0u32);
    for r in rows.iter().step_by(4) {
        for p in r.chunks_exact(8).step_by(4) {
            n += 1;
            bright += (0..3).any(|k| half_to_f32(chan(p, k * 2)) > white * 1.05) as u32;
        }
    }
    let t = tone_table(white, bright * 100 > n);
    let mut px = Vec::with_capacity(w as usize * rows.len() * 4);
    for r in rows {
        for p in r.chunks_exact(8) {
            px.extend_from_slice(&[t[chan(p, 4) as usize], t[chan(p, 2) as usize], t[chan(p, 0) as usize], 255]);
        }
    }
    Image { w, h: rows.len() as u32, px }
}

// ---- Windows ----

#[derive(Clone, Debug)]
pub struct WindowInfo {
    pub hwnd: HWND,
    pub rect: Rect,
    pub title: String,
}

/// Visible frame without the invisible resize border and shadow.
pub fn window_rect(h: HWND) -> Rect {
    let mut r = RECT::default();
    // SAFETY: the out buffer has the size passed.
    unsafe {
        if DwmGetWindowAttribute(
            h,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut r as *mut _ as *mut c_void,
            size_of::<RECT>() as u32,
        )
        .is_err()
        {
            _ = GetWindowRect(h, &mut r);
        }
    }
    r.into()
}

fn cloaked(h: HWND) -> bool {
    let mut c = 0u32;
    // SAFETY: as above.
    unsafe { DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut c as *mut _ as *mut c_void, 4).is_ok() && c != 0 }
}

/// Top-level windows a user would recognise, front to back.
pub fn windows() -> Vec<WindowInfo> {
    unsafe extern "system" fn each(h: HWND, l: LPARAM) -> BOOL {
        // SAFETY: l is the Vec passed to the synchronous EnumWindows below.
        unsafe {
            let v = &mut *(l.0 as *mut Vec<WindowInfo>);
            let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(h, GWL_EXSTYLE) as u32);
            if !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() || cloaked(h) || ex.contains(WS_EX_TRANSPARENT) {
                return true.into();
            }
            let mut b = [0u16; 256];
            let n = GetClassNameW(h, &mut b);
            let class = String::from_utf16_lossy(&b[..n.max(0) as usize]);
            if matches!(class.as_str(), "Progman" | "WorkerW") || class.starts_with("ClippaToast") {
                return true.into();
            }
            let rect = window_rect(h);
            if rect.w < 8 || rect.h < 8 {
                return true.into();
            }
            // Internal query only: never sends a message, so a hung window cannot block us.
            let n = InternalGetWindowText(h, &mut b);
            v.push(WindowInfo { hwnd: h, rect, title: String::from_utf16_lossy(&b[..n.max(0) as usize]) });
            true.into()
        }
    }
    let mut v: Vec<WindowInfo> = vec![];
    // SAFETY: synchronous enumeration into a live Vec.
    unsafe { _ = EnumWindows(Some(each), LPARAM(&mut v as *mut _ as isize)) };
    v
}

/// A window's picture: from the frozen frame when nothing covers it, otherwise redrawn by the
/// window itself. Falls back to the frame if the window refuses.
pub fn window_image(f: &Frame, list: &[WindowInfo], w: &WindowInfo) -> Image {
    let on_screen = w.rect.intersect(&f.rect());
    let covered = list.iter().take_while(|o| o.hwnd != w.hwnd).any(|o| !o.rect.intersect(&w.rect).is_empty());
    if (covered || on_screen != w.rect)
        && let Some(i) = print_window(w)
    {
        return i;
    }
    f.crop(on_screen)
}

fn print_window(w: &WindowInfo) -> Option<Image> {
    // SAFETY: the DC belongs to our DIB; hung windows are skipped because PrintWindow sends messages.
    unsafe {
        if IsHungAppWindow(w.hwnd).as_bool() {
            return None;
        }
        let mut full = RECT::default();
        GetWindowRect(w.hwnd, &mut full).ok()?;
        let full: Rect = full.into();
        let dib = Dib::new(full.w, full.h).ok()?;
        // 2 = PW_RENDERFULLCONTENT: includes DirectComposition and hardware-rendered content.
        PrintWindow(w.hwnd, dib.dc, PRINT_WINDOW_FLAGS(2)).ok().ok()?;
        let f = Frame { dib, origin: (full.x, full.y), blank: false, backend: "print" };
        let img = f.crop(w.rect);
        (!img.px.chunks_exact(4).all(|p| p[..3] == [0, 0, 0])).then_some(img)
    }
}

pub fn active_window() -> Option<WindowInfo> {
    // SAFETY: handles may be stale; the rect is checked by the caller.
    let h = unsafe { GetAncestor(GetForegroundWindow(), GA_ROOT) };
    windows().into_iter().find(|w| w.hwnd == h)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn to_half(v: f32) -> u16 {
        (0..0x7c00u16).min_by(|a, b| (half_to_f32(*a) - v).abs().total_cmp(&(half_to_f32(*b) - v).abs())).unwrap()
    }
    #[test]
    fn half_floats() {
        assert_eq!(half_to_f32(0x3C00), 1.0);
        assert_eq!(half_to_f32(0xC000), -2.0);
        assert_eq!(half_to_f32(0x3800), 0.5);
        assert_eq!(half_to_f32(1), 2f32.powi(-24));
    }
    #[test]
    fn sdr_content_survives_hdr_mode_exactly() {
        for white in [1.0, 2.5, 6.0] {
            let t = tone_table(white, false);
            for c in 0..=255u32 {
                let s = c as f32 / 255.0;
                let lin = if s <= 0.04045 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) };
                assert!((t[to_half(lin * white) as usize] as i32 - c as i32).abs() <= 1, "{c} at {white}");
            }
        }
    }
    #[test]
    fn tone_curve_is_monotonic_and_safe() {
        for sh in [false, true] {
            let t = tone_table(2.0, sh);
            assert!((1..0x7c00).all(|i| t[i] >= t[i - 1]));
            assert_eq!((t[0], t[0x7c00], t[0x7e00], t[0xC000]), (0, 255, 0, 0));
        }
    }
    #[test]
    fn hdr_rows_convert_channel_order() {
        let p: Vec<u8> = [to_half(2.0), 0, 0, 0x3C00].iter().flat_map(|h| h.to_le_bytes()).collect();
        assert_eq!(scrgb_to_srgb(&[&p[..]], 1, 2.0).px, [0, 0, 255, 255]);
    }
}
