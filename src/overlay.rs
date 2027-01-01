//! Selection overlay: one borderless window across the virtual desktop showing the frozen frame.
//! Only changed rectangles are recomposed, in software, so pointer moves cost well under a
//! millisecond and the GPU driver is never involved.
use crate::capture::{Frame, Monitor, WindowInfo};
use crate::config::Config;
use crate::gfx::*;
use crate::theme::DARK;
use crate::ui::glyph;
use crate::win::{self, Dib, Rect, now_us};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Region,
    Freeform,
    Window,
    Monitor,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Whatever the settings say: normally copy and show the preview.
    Default,
    Copy,
    Save,
    Edit,
    Ocr,
    Pin,
}
/// All coordinates are virtual-desktop pixels.
#[derive(Clone, Debug)]
pub enum Selection {
    Region(Rect),
    Freeform(Vec<(i32, i32)>),
    Window(usize),
    Monitor(Rect),
    All,
}
pub struct Picked {
    pub sel: Selection,
    pub action: Action,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Cmd {
    Mode(Mode),
    All,
    Cancel,
    Act(Action),
}
#[derive(Clone, Copy, PartialEq, Debug)]
enum Grip {
    Move,
    /// Which edges follow the pointer: -1 left/top, 1 right/bottom, 0 none.
    Edge(i32, i32),
}
enum Phase {
    Idle,
    Drag { anchor: (i32, i32) },
    Lasso(Vec<(i32, i32)>),
    Adjust { r: Rect, grip: Option<(Grip, (i32, i32), Rect)> },
}

struct Overlay<'a> {
    hwnd: HWND,
    frame: &'a Frame,
    dim: Dib,
    back: Dib,
    rt: DcTarget,
    mons: &'a [Monitor],
    wins: &'a [WindowInfo],
    cfg: &'a Config,
    mode: Mode,
    phase: Phase,
    cur: (i32, i32),
    /// Extra rectangles painted by the previous state; repainted when it changes.
    chrome: Vec<Rect>,
    lit: Rect,
    hot: Option<Cmd>,
    down_on: Option<Cmd>,
    result: Option<Picked>,
    done: bool,
    cursor: PCWSTR,
    first_paint: u64,
    paints: Vec<u32>,
}

pub struct Stats {
    /// When the first complete picture was on screen.
    pub ready_us: u64,
    pub paints: Vec<u32>,
}

pub const CLASS: PCWSTR = w!("ClippaOverlay");

pub fn run(
    frame: &Frame,
    mons: &[Monitor],
    wins: &[WindowInfo],
    cfg: &Config,
    mode: Mode,
) -> Result<(Option<Picked>, Stats)> {
    win::register_class(CLASS, Some(proc_), IDC_CROSS, CS_DBLCLKS);
    let (w, h) = (frame.dib.w, frame.dib.h);
    let mut dim = Dib::new(w, h)?;
    let keep = (100 - cfg.dim_percent) as u32 * 256 / 100;
    for (d, s) in dim.bytes_mut().iter_mut().zip(frame.dib.bytes()) {
        *d = ((*s as u32 * keep) >> 8) as u8;
    }
    let c = crate::capture::cursor_pos();
    let mut o = Box::new(Overlay {
        hwnd: HWND::default(),
        frame,
        dim,
        back: Dib::new(w, h)?,
        rt: DcTarget::new()?,
        mons,
        wins,
        cfg,
        mode,
        phase: Phase::Idle,
        cur: (c.0 - frame.origin.0, c.1 - frame.origin.1),
        chrome: vec![],
        lit: Rect::default(),
        hot: None,
        down_on: None,
        result: None,
        done: false,
        cursor: IDC_CROSS,
        first_paint: 0,
        paints: vec![],
    });
    // SAFETY: `o` is boxed and outlives the window, which is destroyed before this returns.
    unsafe {
        let prev = GetForegroundWindow();
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            CLASS,
            w!("Clippa capture"),
            WS_POPUP,
            frame.origin.0,
            frame.origin.1,
            w,
            h,
            None,
            None,
            Some(win::hinst()),
            None,
        )?;
        o.hwnd = hwnd;
        win::attach_state(hwnd, &mut *o);
        // Draw everything while cloaked, then reveal: no black, white or half-drawn frame.
        crate::host::cloak(hwnd, true);
        _ = ShowWindow(hwnd, SW_SHOWNA);
        o.update();
        _ = UpdateWindow(hwnd);
        crate::host::cloak(hwnd, false);
        o.first_paint = now_us();
        _ = SetForegroundWindow(hwnd);
        _ = SetFocus(Some(hwnd));
        let mut m = MSG::default();
        while !o.done && GetMessageW(&mut m, None, 0, 0).0 > 0 {
            _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
        win::detach_state(hwnd);
        if GetForegroundWindow() == hwnd {
            // Give focus back to whatever the user was working in.
            _ = SetForegroundWindow(prev);
        }
        _ = DestroyWindow(hwnd);
    }
    let stats = Stats { ready_us: o.first_paint, paints: std::mem::take(&mut o.paints) };
    Ok((o.result.take(), stats))
}

impl Overlay<'_> {
    fn bounds(&self) -> Rect {
        Rect::new(0, 0, self.back.w, self.back.h)
    }
    fn mon(&self) -> (Rect, f32) {
        let v = (self.cur.0 + self.frame.origin.0, self.cur.1 + self.frame.origin.1);
        match crate::capture::monitor_at(self.mons, v) {
            Some(m) => (m.rect.offset(-self.frame.origin.0, -self.frame.origin.1), m.scale),
            None => (self.bounds(), 1.0),
        }
    }
    fn hovered_window(&self) -> Option<usize> {
        let p = (self.cur.0 + self.frame.origin.0, self.cur.1 + self.frame.origin.1);
        self.wins.iter().position(|w| w.rect.contains(p))
    }
    /// The undimmed rectangle for the current state.
    fn lit_rect(&self) -> Rect {
        match &self.phase {
            Phase::Drag { anchor } => Rect::from_points(*anchor, self.cur).intersect(&self.bounds()),
            Phase::Adjust { r, .. } => *r,
            Phase::Lasso(_) => Rect::default(),
            Phase::Idle => match self.mode {
                Mode::Window => self
                    .hovered_window()
                    .map(|i| {
                        self.wins[i].rect.offset(-self.frame.origin.0, -self.frame.origin.1).intersect(&self.bounds())
                    })
                    .unwrap_or_default(),
                Mode::Monitor => self.mon().0.intersect(&self.bounds()),
                _ => Rect::default(),
            },
        }
    }
    fn modes(&self) -> [(Cmd, &'static str); 6] {
        [
            (Cmd::Mode(Mode::Region), "Region"),
            (Cmd::Mode(Mode::Freeform), "Freeform"),
            (Cmd::Mode(Mode::Window), "Window"),
            (Cmd::Mode(Mode::Monitor), "Screen"),
            (Cmd::All, "All screens"),
            (Cmd::Cancel, "Cancel (Esc)"),
        ]
    }
    fn actions() -> [(Cmd, char, &'static str); 6] {
        [
            (Cmd::Act(Action::Default), glyph::CHECK, "Done (Enter)"),
            (Cmd::Act(Action::Save), glyph::SAVE, "Save (Ctrl+S)"),
            (Cmd::Act(Action::Edit), glyph::EDIT, "Edit"),
            (Cmd::Act(Action::Ocr), glyph::OCR, "Copy text"),
            (Cmd::Act(Action::Pin), glyph::PIN, "Pin"),
            (Cmd::Cancel, glyph::CLOSE, "Cancel (Esc)"),
        ]
    }
    /// Mode bar at the top of the pointer's screen, or actions next to a finished selection.
    fn bar(&self) -> Option<(Rect, Vec<(Rect, Cmd)>)> {
        let (m, s) = self.mon();
        let px = |v: f32| (v * s).round() as i32;
        let (b, pad) = (px(36.0), px(5.0));
        let cmds: Vec<Cmd> = match &self.phase {
            Phase::Idle => self.modes().iter().map(|c| c.0).collect(),
            Phase::Adjust { grip: None, .. } => Self::actions().iter().map(|c| c.0).collect(),
            _ => return None,
        };
        let (w, h) = (b * cmds.len() as i32 + 2 * pad, b + 2 * pad);
        let r = match &self.phase {
            Phase::Adjust { r, .. } => {
                let below = r.bottom() + px(10.0);
                let y = if below + h <= m.bottom() {
                    below
                } else if r.y - h - px(10.0) >= m.y {
                    r.y - h - px(10.0)
                } else {
                    r.bottom() - h - px(10.0)
                };
                Rect::new((r.right() - w).clamp(m.x + 4, (m.right() - w - 4).max(m.x + 4)), y, w, h)
            }
            _ => Rect::new(m.x + (m.w - w) / 2, m.y + px(18.0), w, h),
        };
        let items =
            cmds.iter().enumerate().map(|(i, c)| (Rect::new(r.x + pad + b * i as i32, r.y + pad, b, b), *c)).collect();
        Some((r, items))
    }
    fn hint(&self) -> Option<(Rect, String)> {
        let (bar, items) = self.bar()?;
        let (m, s) = self.mon();
        let text = if let Some(c) = self.hot.filter(|c| items.iter().any(|i| i.1 == *c)) {
            self.modes()
                .iter()
                .map(|x| (x.0, x.1))
                .chain(Self::actions().iter().map(|x| (x.0, x.2)))
                .find(|x| x.0 == c)?
                .1
                .to_string()
        } else if matches!(self.phase, Phase::Idle) {
            match self.mode {
                Mode::Region if !self.cfg.adjust_before_copy => "Drag to capture · hold Shift to adjust first".into(),
                Mode::Region => "Drag to select an area".into(),
                Mode::Freeform => "Draw around what you want".into(),
                Mode::Window => match self.hovered_window().map(|i| self.wins[i].title.clone()) {
                    Some(t) if !t.is_empty() => t.chars().take(60).collect(),
                    _ => "Click a window".into(),
                },
                Mode::Monitor => "Click a screen".into(),
            }
        } else {
            return None;
        };
        let w = ((fx().measure(&text, 12.0, REGULAR, 1e4).0 + 22.0) * s).ceil() as i32;
        let h = (26.0 * s) as i32;
        let y = bar.bottom() + (6.0 * s) as i32;
        let y = if y + h > m.bottom() { bar.y - h - (6.0 * s) as i32 } else { y };
        Some((Rect::new((bar.x + (bar.w - w) / 2).clamp(m.x, (m.right() - w).max(m.x)), y, w, h), text))
    }
    fn size_label(&self) -> Option<(Rect, String)> {
        let r = match self.phase {
            Phase::Drag { .. } | Phase::Adjust { .. } => self.lit,
            Phase::Idle if matches!(self.mode, Mode::Window | Mode::Monitor) => self.lit,
            _ => return None,
        };
        if r.is_empty() {
            return None;
        }
        let s = self.mon().1;
        let t = format!("{} × {}", r.w, r.h);
        let w = ((fx().measure(&t, 12.0, SEMIBOLD, 1e4).0 + 16.0) * s).ceil() as i32;
        let h = (24.0 * s) as i32;
        let gap = (6.0 * s) as i32;
        let y = if r.y - h - gap >= 0 { r.y - h - gap } else { r.y + gap };
        Some((Rect::new(r.x.clamp(0, (self.back.w - w).max(0)), y, w, h), t))
    }
    fn loupe(&self) -> Option<Rect> {
        if !self.cfg.show_loupe || self.hot.is_some() {
            return None;
        }
        let show = match &self.phase {
            Phase::Idle => self.mode == Mode::Region,
            Phase::Drag { .. } => true,
            Phase::Adjust { grip: Some((Grip::Edge(..), ..)), .. } => true,
            _ => false,
        };
        if !show {
            return None;
        }
        let (m, s) = self.mon();
        let (w, h, gap) = ((LOUPE * LOUPE_ZOOM) as f32 * s, (LOUPE * LOUPE_ZOOM + 42) as f32 * s, 22.0 * s);
        let (w, h, gap) = (w as i32, h as i32, gap as i32);
        let x = if self.cur.0 + gap + w < m.right() { self.cur.0 + gap } else { self.cur.0 - gap - w };
        let y = if self.cur.1 + gap + h < m.bottom() { self.cur.1 + gap } else { self.cur.1 - gap - h };
        Some(Rect::new(x, y, w, h))
    }
    fn guides(&self) -> Vec<Rect> {
        if !self.cfg.show_guides
            || !matches!(self.phase, Phase::Idle)
            || self.mode != Mode::Region
            || self.hot.is_some()
        {
            return vec![];
        }
        let m = self.mon().0;
        vec![Rect::new(m.x, self.cur.1, m.w, 1), Rect::new(self.cur.0, m.y, 1, m.h)]
    }
    fn border(&self) -> i32 {
        (self.mon().1 * 1.5).round().max(1.0) as i32
    }
    fn handles(&self, r: Rect) -> Vec<(Rect, Grip)> {
        let s = (4.0 * self.mon().1).round() as i32;
        let (cx, cy) = (r.x + r.w / 2, r.y + r.h / 2);
        let mut v = vec![];
        for (x, ex) in [(r.x, -1), (cx, 0), (r.right(), 1)] {
            for (y, ey) in [(r.y, -1), (cy, 0), (r.bottom(), 1)] {
                if (ex, ey) != (0, 0) {
                    v.push((Rect::new(x - s, y - s, 2 * s, 2 * s), Grip::Edge(ex, ey)));
                }
            }
        }
        v
    }
    fn strips(r: Rect, t: i32) -> [Rect; 4] {
        [
            Rect::new(r.x - t, r.y - t, r.w + 2 * t, t),
            Rect::new(r.x - t, r.bottom(), r.w + 2 * t, t),
            Rect::new(r.x - t, r.y, t, r.h),
            Rect::new(r.right(), r.y, t, r.h),
        ]
    }
    /// Panels drawn with anti-aliasing; each must be repainted as a whole.
    fn panels(&self) -> Vec<Rect> {
        let mut v = vec![];
        v.extend(self.loupe());
        v.extend(self.size_label().map(|x| x.0));
        v.extend(self.bar().map(|x| x.0));
        v.extend(self.hint().map(|x| x.0));
        v
    }

    /// Recomputes the state's geometry and invalidates exactly what differs.
    fn update(&mut self) {
        let old_lit = self.lit;
        self.lit = self.lit_rect();
        let mut now: Vec<Rect> = self.panels();
        now.extend(self.guides());
        if !self.lit.is_empty() {
            now.extend(Self::strips(self.lit, self.border()));
            if matches!(self.phase, Phase::Adjust { .. }) {
                now.extend(self.handles(self.lit).iter().map(|h| h.0.inflate(1)));
            }
        }
        // SAFETY: regions are created and deleted here; the window is ours.
        unsafe {
            if old_lit != self.lit {
                let mk = |r: Rect| CreateRectRgn(r.x, r.y, r.right(), r.bottom());
                let (a, b) = (mk(old_lit), mk(self.lit));
                CombineRgn(Some(a), Some(a), Some(b), RGN_XOR);
                _ = InvalidateRgn(self.hwnd, Some(a), false);
                _ = DeleteObject(a.into());
                _ = DeleteObject(b.into());
            }
            for r in self.chrome.iter().chain(&now) {
                _ = InvalidateRect(Some(self.hwnd), Some(&(*r).into()), false);
            }
            if let Phase::Lasso(p) = &self.phase {
                let t = self.border() * 2 + 2;
                if let [.., a, b] = p[..] {
                    _ = InvalidateRect(Some(self.hwnd), Some(&Rect::from_points(a, b).inflate(t).into()), false);
                }
            }
        }
        self.chrome = now;
    }

    fn paint(&mut self) {
        let t0 = now_us();
        let b = self.bounds();
        // SAFETY: region data is read with the size Windows reports; DCs are our own.
        let rects = unsafe {
            for p in self.panels() {
                let mut u = RECT::default();
                let pr: RECT = p.into();
                // Expand so a partially damaged panel is redrawn whole, never blended twice.
                if GetUpdateRect(self.hwnd, Some(&mut u), false).as_bool() && !Rect::from(u).intersect(&p).is_empty() {
                    _ = InvalidateRect(Some(self.hwnd), Some(&pr), false);
                }
            }
            let rgn = CreateRectRgn(0, 0, 0, 0);
            GetUpdateRgn(self.hwnd, rgn, false);
            let n = GetRegionData(rgn, 0, None);
            let mut buf = vec![0u64; (n as usize).div_ceil(8).max(8)];
            let d = buf.as_mut_ptr() as *mut RGNDATA;
            GetRegionData(rgn, n, Some(d));
            let cnt = if n == 0 { 0 } else { (*d).rdh.nCount as usize };
            let first = (&raw const (*d).Buffer) as *const RECT;
            let v: Vec<Rect> = (0..cnt).map(|i| Rect::from(first.add(i).read_unaligned()).intersect(&b)).collect();
            _ = DeleteObject(rgn.into());
            _ = ValidateRect(Some(self.hwnd), None);
            v
        };
        let accent = [0x4D, 0x48, 0xE5];
        let border = self.border();
        let guides = self.guides();
        for r in &rects {
            self.blit(&self.dim, *r);
            let l = self.lit.intersect(r);
            if !l.is_empty() {
                self.blit(&self.frame.dib, l);
            }
            for g in &guides {
                self.blend(g.intersect(r), [255, 255, 255], 90);
            }
            if !self.lit.is_empty() {
                for s in Self::strips(self.lit, border) {
                    self.blend(s.intersect(r), accent, 256);
                }
                if matches!(self.phase, Phase::Adjust { .. }) {
                    for (h, _) in self.handles(self.lit) {
                        self.blend(h.inflate(1).intersect(r), accent, 256);
                        self.blend(h.inflate(-1).intersect(r), [255, 255, 255], 256);
                    }
                }
            }
        }
        if let Phase::Lasso(p) = &self.phase {
            let t = border as f32 * 1.4;
            // Draw each damaged rectangle with its own clip so strokes are never blended twice.
            for r in &rects {
                let pts: Vec<(f32, f32)> = p.iter().map(|q| ((q.0 - r.x) as f32, (q.1 - r.y) as f32)).collect();
                _ = self.rt.draw(&self.back, *r, 1.0, |g| g.path(&pts, Color::hex(0xE5484D), t, false));
            }
        }
        let hit = |p: &Rect| rects.iter().any(|r| !r.intersect(p).is_empty());
        self.draw_panels(hit);
        // SAFETY: copies between our back buffer and our window.
        unsafe {
            let dc = GetDC(Some(self.hwnd));
            for r in &rects {
                _ = BitBlt(dc, r.x, r.y, r.w, r.h, Some(self.back.dc), r.x, r.y, SRCCOPY);
            }
            ReleaseDC(Some(self.hwnd), dc);
            _ = GdiFlush();
        }
        if self.paints.len() < 20_000 {
            self.paints.push((now_us() - t0) as u32);
        }
    }
    fn blit(&self, src: &Dib, r: Rect) {
        // SAFETY: both DCs are valid and the rectangle lies inside both bitmaps.
        unsafe { _ = BitBlt(self.back.dc, r.x, r.y, r.w, r.h, Some(src.dc), r.x, r.y, SRCCOPY) };
    }
    fn blend(&mut self, r: Rect, bgr: [u8; 3], a: u32) {
        let r = r.intersect(&self.bounds());
        if r.is_empty() {
            return;
        }
        let w = self.back.w as usize * 4;
        let px = self.back.bytes_mut();
        for y in r.y..r.bottom() {
            let i = y as usize * w + r.x as usize * 4;
            for p in px[i..i + r.w as usize * 4].chunks_exact_mut(4) {
                for k in 0..3 {
                    p[k] = ((p[k] as u32 * (256 - a) + bgr[k] as u32 * a) >> 8) as u8;
                }
            }
        }
    }
    fn draw_panels(&self, hit: impl Fn(&Rect) -> bool) {
        let s = self.mon().1;
        let t = DARK;
        let back = &self.back;
        let panel = |p: &Painter, r: Rect, rad: f32| {
            let f = rf(0.0, 0.0, r.w as f32 / s, r.h as f32 / s);
            p.rrect(f, rad, t.card.a(0.97));
            p.outline(f, rad, t.border, 1.0);
            f
        };
        if let Some((r, text)) = self.size_label().filter(|x| hit(&x.0)) {
            _ = self.rt.draw(back, r, s, |p| {
                let f = panel(p, r, 5.0);
                p.text(&text, f, 12.0, SEMIBOLD, t.text, Align::Center);
            });
        }
        if let Some((r, text)) = self.hint().filter(|x| hit(&x.0)) {
            _ = self.rt.draw(back, r, s, |p| {
                let f = panel(p, r, 6.0);
                p.text(&text, f.inset(2.0), 12.0, REGULAR, t.dim, Align::Center);
            });
        }
        if let Some((r, items)) = self.bar().filter(|x| hit(&x.0)) {
            _ = self.rt.draw(back, r, s, |p| {
                panel(p, r, 10.0);
                for (ir, c) in &items {
                    let f = rf((ir.x - r.x) as f32 / s, (ir.y - r.y) as f32 / s, ir.w as f32 / s, ir.h as f32 / s);
                    let on = *c == Cmd::Mode(self.mode) && matches!(self.phase, Phase::Idle)
                        || *c == Cmd::Act(Action::Default);
                    if on {
                        p.rrect(f.inset(2.0), 7.0, t.fill);
                    } else if self.hot == Some(*c) {
                        p.rrect(f.inset(2.0), 7.0, t.press);
                    }
                    let col = if on { t.on_accent } else { t.text };
                    match c {
                        Cmd::Mode(m) => mode_icon(p, f, *m, col),
                        Cmd::All => all_icon(p, f, col),
                        c => {
                            let g = Self::actions().iter().find(|a| a.0 == *c).map_or(glyph::CLOSE, |a| a.1);
                            p.icon(g, f, 15.0, col);
                        }
                    }
                }
            });
        }
        if let Some(r) = self.loupe().filter(|r| hit(r)) {
            let n = LOUPE;
            let side = r.w;
            // SAFETY: StretchBlt clips reads outside the source; the area below is cleared first.
            unsafe {
                _ = PatBlt(back.dc, r.x, r.y, r.w, r.h, BLACKNESS);
                SetStretchBltMode(back.dc, COLORONCOLOR);
                _ = StretchBlt(
                    back.dc,
                    r.x,
                    r.y,
                    side,
                    side,
                    Some(self.frame.dib.dc),
                    self.cur.0 - n / 2,
                    self.cur.1 - n / 2,
                    n,
                    n,
                    SRCCOPY,
                );
            }
            let c = self.pixel(self.cur);
            _ = self.rt.draw(back, r, s, |p| {
                let (w, h) = (r.w as f32 / s, r.h as f32 / s);
                let z = w / n as f32;
                let m = (n / 2) as f32 * z;
                let soft = Color::hex(0xE5484D).a(0.35);
                p.rect(rf(m, 0.0, z, m), soft);
                p.rect(rf(m, m + z, z, m), soft);
                p.rect(rf(0.0, m, m, z), soft);
                p.rect(rf(m + z, m, m, z), soft);
                p.outline(rf(m - 1.0, m - 1.0, z + 2.0, z + 2.0), 0.0, Color::hex(0xFFFFFF), 1.0);
                p.rect(rf(0.0, w, w, h - w), t.card);
                let v = (self.cur.0 + self.frame.origin.0, self.cur.1 + self.frame.origin.1);
                p.text(
                    &format!("{}, {}", v.0, v.1),
                    rf(8.0, w + 3.0, w - 16.0, 18.0),
                    11.5,
                    REGULAR,
                    t.text,
                    Align::Left,
                );
                p.rrect(rf(8.0, w + 25.0, 10.0, 10.0), 2.0, c);
                p.text(
                    &format!("#{:06X}", c.to_hex()),
                    rf(23.0, w + 21.0, w - 30.0, 18.0),
                    11.5,
                    REGULAR,
                    t.dim,
                    Align::Left,
                );
                p.outline(rf(0.0, 0.0, w, h), 0.0, t.dim, 1.0);
            });
        }
    }
    fn pixel(&self, p: (i32, i32)) -> Color {
        if !self.bounds().contains(p) {
            return Color::hex(0);
        }
        let i = (p.1 as usize * self.back.w as usize + p.0 as usize) * 4;
        let b = &self.frame.dib.bytes()[i..i + 3];
        Color::hex((b[2] as u32) << 16 | (b[1] as u32) << 8 | b[0] as u32)
    }

    fn finish(&mut self, sel: Option<Selection>, action: Action) {
        self.result = sel.map(|sel| Picked { sel, action });
        self.done = true;
        // SAFETY: wakes our own loop so it notices `done` even without further input.
        unsafe { _ = PostMessageW(Some(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0)) };
    }
    fn accept(&mut self, action: Action) {
        let (ox, oy) = self.frame.origin;
        let sel = match &self.phase {
            Phase::Adjust { r, .. } => Some(Selection::Region(r.offset(ox, oy))),
            Phase::Drag { .. } => Some(Selection::Region(self.lit.offset(ox, oy))),
            Phase::Lasso(_) => None,
            Phase::Idle => match self.mode {
                Mode::Window => self.hovered_window().map(Selection::Window),
                Mode::Monitor => Some(Selection::Monitor(self.mon().0.offset(ox, oy))),
                _ => None,
            },
        };
        if sel.is_some() {
            self.finish(sel, action);
        }
    }
    fn run_cmd(&mut self, c: Cmd) {
        match c {
            Cmd::Mode(m) => {
                self.mode = m;
                self.phase = Phase::Idle;
            }
            Cmd::All => self.finish(Some(Selection::All), Action::Default),
            Cmd::Cancel => self.finish(None, Action::Default),
            Cmd::Act(a) => self.accept(a),
        }
    }
    fn grip_at(&self, p: (i32, i32)) -> Option<Grip> {
        let Phase::Adjust { r, .. } = &self.phase else { return None };
        let m = (6.0 * self.mon().1) as i32;
        let e = |v: i32, lo: i32, hi: i32| {
            if (v - lo).abs() <= m {
                -1
            } else if (v - hi).abs() <= m {
                1
            } else {
                0
            }
        };
        if !r.inflate(m).contains(p) {
            return None;
        }
        match (e(p.0, r.x, r.right()), e(p.1, r.y, r.bottom())) {
            (0, 0) => Some(Grip::Move),
            (x, y) => Some(Grip::Edge(x, y)),
        }
    }
    fn hover(&mut self) {
        self.hot = self.bar().and_then(|(_, v)| v.into_iter().find(|i| i.0.contains(self.cur)).map(|i| i.1));
        self.cursor = if self.hot.is_some() {
            IDC_HAND
        } else {
            match self.grip_at(self.cur) {
                Some(Grip::Move) => IDC_SIZEALL,
                Some(Grip::Edge(_, 0)) => IDC_SIZEWE,
                Some(Grip::Edge(0, _)) => IDC_SIZENS,
                Some(Grip::Edge(x, y)) if x == y => IDC_SIZENWSE,
                Some(_) => IDC_SIZENESW,
                None => IDC_CROSS,
            }
        };
    }
    fn press(&mut self) {
        self.hover();
        if self.hot.is_some() {
            self.down_on = self.hot;
            return;
        }
        if let Some(g) = self.grip_at(self.cur)
            && let Phase::Adjust { r, grip } = &mut self.phase
        {
            *grip = Some((g, self.cur, *r));
            return;
        }
        match self.mode {
            Mode::Region => self.phase = Phase::Drag { anchor: self.cur },
            Mode::Freeform => self.phase = Phase::Lasso(vec![self.cur]),
            _ => {}
        }
    }
    fn motion(&mut self) {
        let b = self.bounds();
        match &mut self.phase {
            Phase::Lasso(p) => {
                if p.last() != Some(&self.cur) {
                    p.push(self.cur);
                }
            }
            Phase::Adjust { r, grip: Some((g, from, start)) } => {
                let (dx, dy) = (self.cur.0 - from.0, self.cur.1 - from.1);
                *r = regrip(*start, *g, dx, dy, b);
            }
            _ => self.hover(),
        }
    }
    fn release(&mut self, shift: bool) {
        if let Some(c) = self.down_on.take() {
            if self.hot == Some(c) {
                self.run_cmd(c);
            }
            return;
        }
        match &mut self.phase {
            Phase::Drag { anchor } => {
                let a = *anchor;
                // A click or a twitch is not a selection.
                if (a.0 - self.cur.0).abs() < 3 && (a.1 - self.cur.1).abs() < 3 {
                    self.phase = Phase::Idle;
                } else if self.cfg.adjust_before_copy || shift {
                    self.phase = Phase::Adjust { r: self.lit_rect(), grip: None };
                } else {
                    self.lit = self.lit_rect();
                    self.accept(Action::Default);
                }
            }
            Phase::Lasso(p) => {
                let p = std::mem::take(p);
                let bb = p.iter().fold(Rect::default(), |a, q| a.union(&Rect::new(q.0, q.1, 1, 1)));
                self.phase = Phase::Idle;
                if bb.w > 4 && bb.h > 4 {
                    let (ox, oy) = self.frame.origin;
                    self.finish(
                        Some(Selection::Freeform(p.iter().map(|q| (q.0 + ox, q.1 + oy)).collect())),
                        Action::Default,
                    );
                }
            }
            Phase::Adjust { grip, .. } => *grip = None,
            Phase::Idle => {
                if matches!(self.mode, Mode::Window | Mode::Monitor) {
                    self.accept(Action::Default);
                }
            }
        }
        self.hover();
    }
    fn key(&mut self, k: VIRTUAL_KEY, shift: bool, ctrl: bool) {
        let step = if shift { 10 } else { 1 };
        let (dx, dy) = match k {
            VK_LEFT => (-step, 0),
            VK_RIGHT => (step, 0),
            VK_UP => (0, -step),
            VK_DOWN => (0, step),
            _ => (0, 0),
        };
        if (dx, dy) != (0, 0) {
            let b = self.bounds();
            if let Phase::Adjust { r, .. } = &mut self.phase {
                // Arrows move the selection, Ctrl+arrows move its bottom-right corner.
                *r = regrip(*r, if ctrl { Grip::Edge(1, 1) } else { Grip::Move }, dx, dy, b);
            } else {
                // Without a selection they steer the real pointer pixel by pixel.
                let p = crate::capture::cursor_pos();
                // SAFETY: moves the pointer because the user pressed an arrow key.
                unsafe { _ = SetCursorPos(p.0 + dx, p.1 + dy) };
            }
            return;
        }
        match k {
            VK_ESCAPE => {
                if matches!(self.phase, Phase::Idle) {
                    self.finish(None, Action::Default);
                } else {
                    // First Esc drops the selection, the second leaves.
                    self.phase = Phase::Idle;
                    self.down_on = None;
                }
            }
            VK_SPACE | VK_RETURN if matches!(self.phase, Phase::Idle) && self.mode == Mode::Region => {
                // Keyboard-only selection: start here, steer with the arrows, Enter to confirm.
                self.phase = Phase::Drag { anchor: self.cur };
            }
            VK_RETURN => self.accept(Action::Default),
            _ if ctrl && k.0 == b'C' as u16 => self.accept(Action::Copy),
            _ if ctrl && k.0 == b'S' as u16 => self.accept(Action::Save),
            _ if ctrl && k.0 == b'A' as u16 && self.mode == Mode::Region => {
                let m = self.mon().0.intersect(&self.bounds());
                self.phase = Phase::Adjust { r: m, grip: None };
            }
            _ if !ctrl && matches!(self.phase, Phase::Idle) => {
                self.mode = match k.0 as u8 {
                    b'1' => Mode::Region,
                    b'2' => Mode::Freeform,
                    b'3' => Mode::Window,
                    b'4' => Mode::Monitor,
                    _ => self.mode,
                }
            }
            _ => {}
        }
        self.hover();
    }
}

const LOUPE: i32 = 15;
const LOUPE_ZOOM: i32 = 8;

/// Moves or resizes inside `b`. Dragging an edge past its opposite flips the rectangle.
fn regrip(r: Rect, g: Grip, dx: i32, dy: i32, b: Rect) -> Rect {
    match g {
        Grip::Move => Rect::new(
            (r.x + dx).clamp(b.x, (b.right() - r.w).max(b.x)),
            (r.y + dy).clamp(b.y, (b.bottom() - r.h).max(b.y)),
            r.w,
            r.h,
        ),
        Grip::Edge(ex, ey) => {
            let axis = |lo: i32, len: i32, e: i32, d: i32, min: i32, max: i32| {
                let (mut a, mut z) = (lo, lo + len);
                match e {
                    -1 => a = (a + d).clamp(min, max),
                    1 => z = (z + d).clamp(min, max),
                    _ => {}
                }
                if a == z {
                    if z < max { z += 1 } else { a -= 1 }
                }
                (a.min(z), (a - z).abs())
            };
            let (x, w) = axis(r.x, r.w, ex, dx, b.x, b.right());
            let (y, h) = axis(r.y, r.h, ey, dy, b.y, b.bottom());
            Rect::new(x, y, w, h)
        }
    }
}

pub fn mode_icon(p: &Painter, r: RectF, m: Mode, c: Color) {
    let (cx, cy) = r.center();
    let w = 1.4;
    match m {
        Mode::Region => {
            let (a, l) = (7.0, 4.0);
            for (sx, sy) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                let (x, y) = (cx + sx * a, cy + sy * (a - 1.0));
                p.line((x, y), (x - sx * l, y), c, w);
                p.line((x, y), (x, y - sy * l), c, w);
            }
        }
        Mode::Freeform => {
            let pts: Vec<(f32, f32)> = (0..=28)
                .map(|i| {
                    let t = i as f32 / 28.0 * std::f32::consts::TAU;
                    let k = 1.0 + 0.2 * (t * 3.0 + 0.6).sin();
                    (cx + 7.0 * k * t.cos(), cy + 5.4 * k * t.sin())
                })
                .collect();
            p.path(&pts, c, w, false);
        }
        Mode::Window => {
            p.outline(rf(cx - 8.0, cy - 6.5, 16.0, 13.0), 2.5, c, w);
            p.line((cx - 7.5, cy - 2.7), (cx + 7.5, cy - 2.7), c, w);
        }
        Mode::Monitor => {
            p.outline(rf(cx - 8.0, cy - 7.0, 16.0, 11.0), 2.0, c, w);
            p.line((cx - 3.5, cy + 7.0), (cx + 3.5, cy + 7.0), c, w);
            p.line((cx, cy + 4.0), (cx, cy + 6.5), c, w);
        }
    }
}
fn all_icon(p: &Painter, r: RectF, c: Color) {
    let (cx, cy) = r.center();
    p.outline(rf(cx - 10.0, cy - 5.0, 9.0, 8.0), 1.5, c, 1.4);
    p.outline(rf(cx + 1.0, cy - 5.0, 9.0, 8.0), 1.5, c, 1.4);
    p.line((cx - 7.5, cy + 6.0), (cx - 3.5, cy + 6.0), c, 1.4);
    p.line((cx + 3.5, cy + 6.0), (cx + 7.5, cy + 6.0), c, 1.4);
}

unsafe extern "system" fn proc_(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: state is attached while the overlay runs. Handlers below do not send messages that
    // re-enter with a live borrow, apart from SetCapture, whose notifications fall to default.
    unsafe {
        let Some(o) = win::window_state::<Overlay>(h) else { return DefWindowProcW(h, m, w, l) };
        let down = |k: VIRTUAL_KEY| GetKeyState(k.0 as i32) < 0;
        match m {
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => {
                o.paint();
                return LRESULT(0);
            }
            WM_SETCURSOR => {
                SetCursor(LoadCursorW(None, o.cursor).ok());
                return LRESULT(1);
            }
            WM_MOUSEMOVE => {
                let p = win::lparam_point(l);
                if p == o.cur {
                    return LRESULT(0);
                }
                o.cur = p;
                o.motion();
            }
            WM_LBUTTONDOWN => {
                o.cur = win::lparam_point(l);
                SetCapture(h);
                o.press();
            }
            WM_LBUTTONDBLCLK => o.accept(Action::Default),
            WM_LBUTTONUP => {
                o.cur = win::lparam_point(l);
                o.motion();
                _ = ReleaseCapture();
                o.release(down(VK_SHIFT));
            }
            WM_RBUTTONUP => o.key(VK_ESCAPE, false, false),
            WM_KEYDOWN => o.key(VIRTUAL_KEY(w.0 as u16), down(VK_SHIFT), down(VK_CONTROL)),
            // The frozen picture no longer matches the desktop, or the session is going away.
            WM_DISPLAYCHANGE | WM_CLOSE | WM_ENDSESSION => o.finish(None, Action::Default),
            _ => return DefWindowProcW(h, m, w, l),
        }
        o.update();
        LRESULT(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const B: Rect = Rect::new(0, 0, 100, 80);
    #[test]
    fn grips_stay_in_bounds_and_never_collapse() {
        let r = Rect::new(10, 10, 20, 20);
        assert_eq!(regrip(r, Grip::Move, -50, 500, B), Rect::new(0, 60, 20, 20));
        assert_eq!(regrip(r, Grip::Edge(1, 0), 500, 9, B), Rect::new(10, 10, 90, 20));
        assert_eq!(regrip(r, Grip::Edge(-1, 0), 30, 0, B), Rect::new(30, 10, 10, 20));
        for e in [-1, 1] {
            for d in -200..200 {
                let q = regrip(r, Grip::Edge(e, e), d, -d, B);
                assert!(!q.is_empty() && q.intersect(&B) == q, "{d} {q:?}");
            }
        }
    }
}
