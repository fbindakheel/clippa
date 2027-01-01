//! Thin Direct2D / DirectWrite layer. Everything except the editor canvas uses the software
//! rasteriser on purpose: it starts in a few milliseconds and never loads the GPU driver.
use crate::image::Image;
use crate::win::{self, Dib, Rect};
use std::cell::RefCell;
use std::collections::HashMap;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Imaging::*;
use windows::core::*;
pub use windows_numerics::{Matrix3x2, Vector2};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color(pub f32, pub f32, pub f32, pub f32);
impl Color {
    pub const fn hex(v: u32) -> Color {
        Color(((v >> 16) & 255) as f32 / 255.0, ((v >> 8) & 255) as f32 / 255.0, (v & 255) as f32 / 255.0, 1.0)
    }
    pub const fn a(self, a: f32) -> Color {
        Color(self.0, self.1, self.2, self.3 * a)
    }
    pub fn mix(self, o: Color, t: f32) -> Color {
        let l = |a: f32, b: f32| a + (b - a) * t;
        Color(l(self.0, o.0), l(self.1, o.1), l(self.2, o.2), l(self.3, o.3))
    }
    pub fn to_hex(self) -> u32 {
        let c = |v: f32| (v * 255.0 + 0.5) as u32;
        (c(self.0) << 16) | (c(self.1) << 8) | c(self.2)
    }
    pub fn luminance(self) -> f32 {
        let l = |v: f32| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
        0.2126 * l(self.0) + 0.7152 * l(self.1) + 0.0722 * l(self.2)
    }
}
impl From<Color> for D2D1_COLOR_F {
    fn from(c: Color) -> Self {
        D2D1_COLOR_F { r: c.0, g: c.1, b: c.2, a: c.3 }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}
pub const fn rf(x: f32, y: f32, w: f32, h: f32) -> RectF {
    RectF { x, y, w, h }
}
impl RectF {
    pub fn r(&self) -> f32 {
        self.x + self.w
    }
    pub fn b(&self) -> f32 {
        self.y + self.h
    }
    pub fn has(&self, p: (f32, f32)) -> bool {
        p.0 >= self.x && p.1 >= self.y && p.0 < self.r() && p.1 < self.b()
    }
    pub fn inset(&self, d: f32) -> RectF {
        rf(self.x + d, self.y + d, self.w - 2.0 * d, self.h - 2.0 * d)
    }
    pub fn center(&self) -> (f32, f32) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }
    pub fn d2d(&self) -> D2D_RECT_F {
        D2D_RECT_F { left: self.x, top: self.y, right: self.r(), bottom: self.b() }
    }
}
impl From<Rect> for RectF {
    fn from(r: Rect) -> Self {
        rf(r.x as f32, r.y as f32, r.w as f32, r.h as f32)
    }
}

pub const REGULAR: i32 = 400;
pub const SEMIBOLD: i32 = 600;
const ICONS: i32 = -1;
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Align {
    Left,
    Center,
    Right,
}

pub struct Fx {
    pub d2d: ID2D1Factory,
    pub dw: IDWriteFactory,
    pub round: ID2D1StrokeStyle,
    text_font: Vec<u16>,
    icon_font: Vec<u16>,
    formats: RefCell<HashMap<(u32, i32), IDWriteTextFormat>>,
}
thread_local! { static FX: std::cell::OnceCell<&'static Fx> = const { std::cell::OnceCell::new() }; }

/// Loads the DLLs and fills the process-wide font cache. Safe on any thread: the shared
/// DirectWrite factory is free-threaded and everything else created here stays on this thread.
pub fn warm_up() {
    if let Ok(f) = Fx::new() {
        for s in ["0123456789 ×#,", "ABCDEFabcdefghijklmnopqrstuvwxyz()+·"] {
            f.measure(s, 12.0, REGULAR, 1e4);
            f.measure(s, 12.0, SEMIBOLD, 1e4);
        }
    }
}

/// Per-thread factories. Leaked deliberately: each UI process has one UI thread and exits soon.
pub fn fx() -> &'static Fx {
    FX.with(|c| *c.get_or_init(|| Box::leak(Box::new(Fx::new().expect("Direct2D is part of Windows")))))
}
impl Fx {
    fn new() -> Result<Fx> {
        // SAFETY: factory creation with valid parameters.
        unsafe {
            let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let round = d2d.CreateStrokeStyle(
                &D2D1_STROKE_STYLE_PROPERTIES {
                    startCap: D2D1_CAP_STYLE_ROUND,
                    endCap: D2D1_CAP_STYLE_ROUND,
                    dashCap: D2D1_CAP_STYLE_ROUND,
                    lineJoin: D2D1_LINE_JOIN_ROUND,
                    miterLimit: 1.0,
                    dashStyle: D2D1_DASH_STYLE_SOLID,
                    dashOffset: 0.0,
                },
                None,
            )?;
            let mut fonts = None;
            dw.GetSystemFontCollection(&mut fonts, false)?;
            let pick = |names: [PCWSTR; 2]| {
                let (mut i, mut ok) = (0, BOOL(0));
                let found =
                    fonts.as_ref().is_some_and(|f| f.FindFamilyName(names[0], &mut i, &mut ok).is_ok() && ok.as_bool());
                let n = if found { names[0] } else { names[1] };
                win::wide(n.to_string().unwrap_or_default())
            };
            Ok(Fx {
                text_font: pick([w!("Segoe UI Variable Text"), w!("Segoe UI")]),
                icon_font: pick([w!("Segoe Fluent Icons"), w!("Segoe MDL2 Assets")]),
                d2d,
                dw,
                round,
                formats: Default::default(),
            })
        }
    }
    pub fn format(&self, size: f32, weight: i32) -> IDWriteTextFormat {
        let key = ((size * 8.0) as u32, weight);
        if let Some(f) = self.formats.borrow().get(&key) {
            return f.clone();
        }
        let (font, w) = if weight == ICONS { (&self.icon_font, 400) } else { (&self.text_font, weight) };
        // SAFETY: NUL-terminated family name.
        let f = unsafe {
            self.dw
                .CreateTextFormat(
                    PCWSTR(font.as_ptr()),
                    None,
                    DWRITE_FONT_WEIGHT(w),
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!("en-us"),
                )
                .expect("text format")
        };
        let mut m = self.formats.borrow_mut();
        if m.len() > 64 {
            m.clear();
        }
        m.insert(key, f.clone());
        f
    }
    pub fn layout(&self, s: &str, size: f32, weight: i32, max_w: f32) -> IDWriteTextLayout {
        let u: Vec<u16> = s.encode_utf16().collect();
        // SAFETY: the slice carries its own length.
        unsafe {
            self.dw.CreateTextLayout(&u, &self.format(size, weight), max_w.max(0.0), 100_000.0).expect("text layout")
        }
    }
    pub fn measure(&self, s: &str, size: f32, weight: i32, max_w: f32) -> (f32, f32) {
        let mut m = DWRITE_TEXT_METRICS::default();
        // SAFETY: out pointer is valid.
        unsafe { _ = self.layout(s, size, weight, max_w).GetMetrics(&mut m) };
        (m.widthIncludingTrailingWhitespace, m.height)
    }
}

pub fn target_props(kind: D2D1_RENDER_TARGET_TYPE, alpha: D2D1_ALPHA_MODE) -> D2D1_RENDER_TARGET_PROPERTIES {
    D2D1_RENDER_TARGET_PROPERTIES {
        r#type: kind,
        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: alpha },
        dpiX: 96.0,
        dpiY: 96.0,
        ..Default::default()
    }
}

/// Drawing surface plus one reusable brush. Coordinates are DIPs when a scale is set.
pub struct Painter {
    pub rt: ID2D1RenderTarget,
    brush: ID2D1SolidColorBrush,
}
impl Painter {
    pub fn new(rt: ID2D1RenderTarget) -> Result<Painter> {
        // SAFETY: plain resource creation.
        unsafe {
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let brush = rt.CreateSolidColorBrush(&Color::hex(0).into(), None)?;
            Ok(Painter { rt, brush })
        }
    }
    fn b(&self, c: Color) -> &ID2D1SolidColorBrush {
        // SAFETY: the brush belongs to this target.
        unsafe { self.brush.SetColor(&c.into()) };
        &self.brush
    }
    // Drawing methods run between BeginDraw and EndDraw with resources from the same render target.
    // Direct2D reports misuse at EndDraw instead of failing in the call.
    pub fn clear(&self, c: Color) {
        // SAFETY: live target between BeginDraw and EndDraw; arguments outlive the call.
        unsafe { self.rt.Clear(Some(&c.into())) }
    }
    pub fn rect(&self, r: RectF, c: Color) {
        // SAFETY: live target between BeginDraw and EndDraw; arguments outlive the call.
        unsafe { self.rt.FillRectangle(&r.d2d(), self.b(c)) }
    }
    pub fn rrect(&self, r: RectF, rad: f32, c: Color) {
        let q = D2D1_ROUNDED_RECT { rect: r.d2d(), radiusX: rad, radiusY: rad };
        // SAFETY: live target between BeginDraw and EndDraw; arguments outlive the call.
        unsafe { self.rt.FillRoundedRectangle(&q, self.b(c)) }
    }
    /// Stroke drawn just inside `r`.
    pub fn outline(&self, r: RectF, rad: f32, c: Color, w: f32) {
        let q = D2D1_ROUNDED_RECT { rect: r.inset(w / 2.0).d2d(), radiusX: rad, radiusY: rad };
        // SAFETY: live target between BeginDraw and EndDraw; arguments outlive the call.
        unsafe { self.rt.DrawRoundedRectangle(&q, self.b(c), w, None) }
    }
    pub fn line(&self, a: (f32, f32), b: (f32, f32), c: Color, w: f32) {
        // SAFETY: live target between BeginDraw and EndDraw; arguments outlive the call.
        unsafe { self.rt.DrawLine(v2(a), v2(b), self.b(c), w, &fx().round) }
    }
    pub fn circle(&self, c: (f32, f32), r: f32, col: Color) {
        // SAFETY: live target between BeginDraw and EndDraw; arguments outlive the call.
        unsafe { self.rt.FillEllipse(&D2D1_ELLIPSE { point: v2(c), radiusX: r, radiusY: r }, self.b(col)) }
    }
    pub fn ellipse_outline(&self, r: RectF, c: Color, w: f32) {
        let e = D2D1_ELLIPSE { point: v2(r.center()), radiusX: r.w / 2.0, radiusY: r.h / 2.0 };
        // SAFETY: live target between BeginDraw and EndDraw; arguments outlive the call.
        unsafe { self.rt.DrawEllipse(&e, self.b(c), w, None) }
    }
    /// Polyline with round joins; `fill` closes and fills it instead.
    pub fn path(&self, pts: &[(f32, f32)], c: Color, w: f32, fill: bool) {
        if pts.is_empty() {
            return;
        }
        if pts.len() == 1 {
            return self.circle(pts[0], w / 2.0, c);
        }
        let build = || -> Result<ID2D1PathGeometry> {
            // SAFETY: the geometry sink is used and closed within this block.
            unsafe {
                let g = fx().d2d.CreatePathGeometry()?;
                let s = g.Open()?;
                s.BeginFigure(v2(pts[0]), if fill { D2D1_FIGURE_BEGIN_FILLED } else { D2D1_FIGURE_BEGIN_HOLLOW });
                s.AddLines(&pts[1..].iter().map(|p| v2(*p)).collect::<Vec<_>>());
                s.EndFigure(if fill { D2D1_FIGURE_END_CLOSED } else { D2D1_FIGURE_END_OPEN });
                s.Close()?;
                Ok(g)
            }
        };
        if let Ok(g) = build() {
            // SAFETY: live target between BeginDraw and EndDraw; arguments outlive the call.
            unsafe {
                if fill {
                    self.rt.FillGeometry(&g, self.b(c), None)
                } else {
                    self.rt.DrawGeometry(&g, self.b(c), w, &fx().round)
                }
            }
        }
    }
    /// Single-line text, vertically centred in `r`, clipped to it.
    pub fn text(&self, s: &str, r: RectF, size: f32, weight: i32, c: Color, al: Align) {
        self.text_impl(s, r, size, weight, c, al, true)
    }
    /// Wrapping text from the top of `r`. Returns its height.
    pub fn para(&self, s: &str, r: RectF, size: f32, c: Color) -> f32 {
        let l = fx().layout(s, size, REGULAR, r.w);
        // SAFETY: live target between BeginDraw and EndDraw; arguments outlive the call.
        unsafe { self.rt.DrawTextLayout(v2((r.x, r.y)), &l, self.b(c), D2D1_DRAW_TEXT_OPTIONS_NONE) };
        let mut m = DWRITE_TEXT_METRICS::default();
        // SAFETY: out-pointer to a local.
        unsafe { _ = l.GetMetrics(&mut m) };
        m.height
    }
    #[allow(clippy::too_many_arguments)]
    fn text_impl(&self, s: &str, r: RectF, size: f32, weight: i32, c: Color, al: Align, clip: bool) {
        let l = fx().layout(s, size, weight, r.w);
        // SAFETY: live target between BeginDraw and EndDraw; arguments outlive the call.
        unsafe {
            _ = l.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            _ = l.SetMaxHeight(r.h);
            _ = l.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            _ = l.SetTextAlignment(match al {
                Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
                Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                Align::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
            });
            if clip && weight != ICONS {
                let t = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, ..Default::default() };
                if let Ok(e) = fx().dw.CreateEllipsisTrimmingSign(&fx().format(size, weight)) {
                    _ = l.SetTrimming(&t, &e);
                }
            }
            self.rt.DrawTextLayout(v2((r.x, r.y)), &l, self.b(c), D2D1_DRAW_TEXT_OPTIONS_NONE);
        }
    }
    pub fn icon(&self, glyph: char, r: RectF, size: f32, c: Color) {
        self.text_impl(glyph.encode_utf8(&mut [0; 4]), r, size, ICONS, c, Align::Center, false)
    }
    pub fn push_clip(&self, r: RectF) {
        // SAFETY: live target between BeginDraw and EndDraw; arguments outlive the call.
        unsafe { self.rt.PushAxisAlignedClip(&r.d2d(), D2D1_ANTIALIAS_MODE_ALIASED) }
    }
    pub fn pop_clip(&self) {
        // SAFETY: live target between BeginDraw and EndDraw; arguments outlive the call.
        unsafe { self.rt.PopAxisAlignedClip() }
    }
    pub fn transform(&self, m: Matrix3x2) {
        // SAFETY: live target between BeginDraw and EndDraw; arguments outlive the call.
        unsafe { self.rt.SetTransform(&m) }
    }
    pub fn bitmap(&self, img: &Image) -> Result<ID2D1Bitmap> {
        let p = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        let size = D2D_SIZE_U { width: img.w, height: img.h };
        // Our pixels are straight alpha. Opaque images need no conversion and no second copy.
        let pre;
        let px = if img.is_opaque() {
            &img.px
        } else {
            pre = premultiply(&img.px);
            &pre
        };
        // SAFETY: source covers pitch * height bytes and is copied during the call.
        unsafe { self.rt.CreateBitmap(size, Some(px.as_ptr() as _), img.w * 4, &p) }
    }
    pub fn image(&self, b: &ID2D1Bitmap, dst: RectF, smooth: bool) {
        let m = if smooth {
            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR
        } else {
            D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR
        };
        // SAFETY: live target between BeginDraw and EndDraw; arguments outlive the call.
        unsafe { self.rt.DrawBitmap(b, Some(&dst.d2d()), 1.0, m, None) }
    }
    pub fn layout(&self, l: &IDWriteTextLayout, at: (f32, f32), c: Color) {
        // SAFETY: live target between BeginDraw and EndDraw; arguments outlive the call.
        unsafe { self.rt.DrawTextLayout(v2(at), l, self.b(c), D2D1_DRAW_TEXT_OPTIONS_NONE) }
    }
}
pub fn v2(p: (f32, f32)) -> Vector2 {
    Vector2 { x: p.0, y: p.1 }
}
fn premultiply(px: &[u8]) -> Vec<u8> {
    let mut v = px.to_vec();
    for p in v.chunks_exact_mut(4) {
        let a = p[3] as u32;
        for c in &mut p[..3] {
            *c = ((*c as u32 * a + 127) / 255) as u8;
        }
    }
    v
}

/// Software target that draws into part of a memory DC.
pub struct DcTarget {
    dc: ID2D1DCRenderTarget,
    pub p: Painter,
}
impl DcTarget {
    pub fn new() -> Result<DcTarget> {
        // SAFETY: plain resource creation.
        unsafe {
            let dc = fx()
                .d2d
                .CreateDCRenderTarget(&target_props(D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_ALPHA_MODE_IGNORE))?;
            let p = Painter::new(dc.cast()?)?;
            Ok(DcTarget { dc, p })
        }
    }
    /// Draws into `area` of `dib`; (0,0) in the callback is the area's top-left corner.
    pub fn draw(&self, dib: &Dib, area: Rect, scale: f32, f: impl FnOnce(&Painter)) -> Result<()> {
        // SAFETY: the DIB outlives the BeginDraw/EndDraw pair.
        unsafe {
            self.dc.BindDC(dib.dc, &area.into())?;
            self.p.rt.SetDpi(96.0 * scale, 96.0 * scale);
            self.p.rt.BeginDraw();
            f(&self.p);
            self.p.rt.EndDraw(None, None)
        }
    }
}

/// Renders vector content onto a copy of `img` at full resolution, returning flat pixels.
pub fn flatten(img: &Image, f: impl FnOnce(&Painter)) -> Result<Image> {
    let wic = crate::codec::wic()?;
    // SAFETY: the WIC bitmap is locked for reading only after the target is gone.
    unsafe {
        let pre = premultiply(&img.px);
        let bmp = wic.CreateBitmapFromMemory(img.w, img.h, &GUID_WICPixelFormat32bppPBGRA, img.w * 4, &pre)?;
        drop(pre);
        {
            let rt = fx().d2d.CreateWicBitmapRenderTarget(
                &bmp,
                &target_props(D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_ALPHA_MODE_PREMULTIPLIED),
            )?;
            let p = Painter::new(rt)?;
            p.rt.BeginDraw();
            f(&p);
            p.rt.EndDraw(None, None)?;
        }
        let mut out = Image::new(img.w, img.h);
        bmp.CopyPixels(std::ptr::null(), img.w * 4, &mut out.px)?;
        for p in out.px.chunks_exact_mut(4).filter(|p| p[3] != 255) {
            let a = p[3] as u32;
            if a == 0 {
                p.copy_from_slice(&[255, 255, 255, 0]);
                continue;
            }
            for c in &mut p[..3] {
                *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
            }
        }
        Ok(out)
    }
}
