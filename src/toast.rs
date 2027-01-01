//! Preview notification, messages and the delay countdown. Never takes focus.
use crate::capture;
use crate::clipboard::{self, Report, Status};
use crate::config::Config;
use crate::gfx::*;
use crate::host::{self, Options, Style, View, WM_TARGET_LOST};
use crate::image::Image;
use crate::output;
use crate::ui::{Kind, Ui, glyph};
use crate::win::{self, Rect};
use crate::worker::{Saved, copy_async};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

const CLASS: PCWSTR = w!("ClippaToast");
const KEEP: PCWSTR = w!("ClippaKeep");
const TIMER_TICK: usize = 0x70;

#[derive(Clone, Default)]
pub enum Next {
    #[default]
    None,
    Edit(Option<PathBuf>),
    Pin,
    Ocr,
}

/// Headline and detail for a copy result, in the user's terms.
pub fn explain(r: &Report) -> (String, String) {
    let who = r.holder.clone().map(|h| match h.len().checked_sub(4) {
        Some(n) if h.is_char_boundary(n) && h[n..].eq_ignore_ascii_case(".exe") => h[..n].to_string(),
        _ => h,
    });
    match r.status {
        Status::Ok => ("Copied to clipboard".into(), String::new()),
        Status::Busy => (
            format!("Clipboard busy: {}", who.unwrap_or("another app".into())),
            "Your screenshot is kept here. Retry or save it.".into(),
        ),
        Status::Superseded => {
            ("You copied something newer".into(), "The clipboard was left alone. Copy anyway?".into())
        }
        Status::OwnerHung | Status::TimedOut => (
            format!("Not responding: {}", who.unwrap_or("clipboard owner".into())),
            "Retry can take about 5 seconds.".into(),
        ),
        _ => ("Could not copy".into(), format!("Windows error {:#010x}. Retry or save it.", r.hresult)),
    }
}

/// Bottom-right of the pointer's screen, above notices that are waiting for a decision.
fn place(size: (f32, f32), at: (i32, i32)) -> Rect {
    let m = capture::monitors();
    let (wk, s) = capture::monitor_at(&m, at).map_or((Rect::new(0, 0, 800, 600), 1.0), |m| (m.work, m.scale));
    let (w, h, gap) = ((size.0 * s) as i32, (size.1 * s) as i32, (16.0 * s) as i32);
    let mut y = wk.bottom() - h - gap;
    let mut prev = None;
    // SAFETY: walks top-level windows of our own class; messages are posted, never sent.
    unsafe {
        while let Ok(t) = FindWindowExW(None, prev, CLASS, None) {
            if GetPropW(t, KEEP).is_invalid() {
                _ = PostMessageW(Some(t), WM_CLOSE, WPARAM(0), LPARAM(0));
            } else {
                y = y.min(capture::window_rect(t).y - h - gap / 2);
            }
            prev = Some(t);
        }
    }
    Rect::new(wk.right() - w - gap, y.max(wk.y), w, h)
}

enum Job {
    Copy,
    Save,
    Delete,
    Open,
    Quit,
}
struct Preview {
    cfg: Config,
    img: Arc<Image>,
    thumb_src: Image,
    thumb: Option<ID2D1Bitmap>,
    mode: &'static str,
    report: Option<Report>,
    rx: Option<mpsc::Receiver<Report>>,
    saver: Option<JoinHandle<Saved>>,
    saved: Saved,
    blank: bool,
    note: Option<(String, bool)>,
    left_ms: i32,
    hovered: bool,
    jobs: Vec<Job>,
    next: Rc<RefCell<Next>>,
    timer: bool,
}
impl Preview {
    #[allow(clippy::too_many_arguments)]
    fn new(
        cfg: &Config,
        img: Arc<Image>,
        mode: &'static str,
        report: Option<Report>,
        rx: Option<mpsc::Receiver<Report>>,
        saver: Option<JoinHandle<Saved>>,
        blank: bool,
        next: Rc<RefCell<Next>>,
    ) -> Preview {
        let k = (320.0 / img.w.max(img.h) as f32).min(1.0);
        Preview {
            cfg: cfg.clone(),
            thumb_src: img.resize((img.w as f32 * k).ceil() as u32, (img.h as f32 * k).ceil() as u32),
            img,
            thumb: None,
            mode,
            report,
            rx,
            saver,
            saved: Saved::default(),
            blank,
            note: None,
            left_ms: cfg.preview_seconds * 1000,
            hovered: false,
            jobs: vec![],
            next,
            timer: false,
        }
    }
    fn needs_user(&self) -> bool {
        self.report.as_ref().is_some_and(|r| r.status != Status::Ok)
    }
    fn poll(&mut self) -> bool {
        let mut changed = false;
        if let Some(r) = self.rx.as_ref().and_then(|r| r.try_recv().ok()) {
            self.rx = None;
            self.report = Some(r);
            self.left_ms = self.cfg.preview_seconds * 1000;
            changed = true;
        }
        if self.saver.as_ref().is_some_and(|s| s.is_finished()) {
            self.saved = self.saver.take().unwrap().join().unwrap_or_default();
            changed = true;
        }
        changed
    }
}
impl View for Preview {
    fn theme(&self) -> Option<crate::theme::Theme> {
        Some(crate::theme::resolve(self.cfg.theme))
    }
    fn frame(&mut self, ui: &mut Ui, (w, h): (f32, f32)) {
        let t = ui.t;
        self.hovered = rf(0.0, 0.0, w, h).has(ui.st.input.mouse);
        ui.p.rect(rf(0.0, 0.0, w, h), t.card);
        // Thumbnail
        let b = rf(12.0, 12.0, 116.0, h - 24.0);
        ui.p.rrect(b, 6.0, t.bg);
        if self.thumb.is_none() {
            self.thumb = ui.p.bitmap(&self.thumb_src).ok();
        }
        if let Some(bm) = &self.thumb {
            let (iw, ih) = (self.thumb_src.w as f32, self.thumb_src.h as f32);
            let k = ((b.w - 8.0) / iw).min((b.h - 8.0) / ih).min(1.0);
            let (dw, dh) = (iw * k, ih * k);
            ui.p.image(bm, rf(b.x + (b.w - dw) / 2.0, b.y + (b.h - dh) / 2.0, dw, dh), true);
        }
        ui.p.outline(b, 6.0, t.border, 1.0);
        if ui.behave(1, b, Some("Edit")).0 {
            self.jobs.push(Job::Open);
        }
        let x = b.r() + 14.0;
        let tw = w - x - 40.0;
        let (title, sub, good) = match (&self.note, &self.report) {
            (Some((n, good)), _) => (n.clone(), String::new(), *good),
            (_, _) if self.rx.is_some() => ("Copying…".into(), "Waiting for the clipboard".into(), true),
            (_, Some(r)) => {
                let (a, b) = explain(r);
                (a, b, r.status == Status::Ok)
            }
            _ => ("Screenshot taken".into(), String::new(), true),
        };
        let detail = if self.blank {
            "The screen came back black. The app may be protected.".to_string()
        } else if !sub.is_empty() {
            sub
        } else if let Some(e) = &self.saved.error {
            format!("Not saved: {e}")
        } else {
            let mut s = format!("{} × {}", self.img.w, self.img.h);
            if let Some(f) = self.saved.file.as_ref().and_then(|f| f.file_name()) {
                s += &format!("  ·  {}", f.to_string_lossy());
            }
            s
        };
        let good = good && !self.blank;
        let (g, c) = if good { (glyph::CHECK, t.ok) } else { (glyph::WARNING, t.warn) };
        ui.p.icon(g, rf(x, 13.0, 16.0, 20.0), 13.0, c);
        ui.label(&title, rf(x + 22.0, 13.0, tw - 22.0, 20.0), 13.5, SEMIBOLD, t.text);
        ui.label(&detail, rf(x, 35.0, tw + 28.0, 18.0), 12.0, REGULAR, t.dim);
        if ui.icon_button("Close", rf(w - 34.0, 8.0, 26.0, 26.0), glyph::CLOSE, false) {
            self.jobs.push(Job::Quit);
        }
        let y = h - 42.0;
        let mut bx = x;
        if self.needs_user() {
            let label = if self.report.as_ref().is_some_and(|r| r.status == Status::Superseded) {
                "Copy anyway"
            } else {
                "Retry"
            };
            if ui.button(label, rf(bx, y, 126.0, 30.0), Some(glyph::RETRY), Kind::Primary) {
                self.jobs.push(Job::Copy);
            }
            if ui.button("Save", rf(bx + 134.0, y, 80.0, 30.0), Some(glyph::SAVE), Kind::Normal) {
                self.jobs.push(Job::Save);
            }
            return;
        }
        for (n, g) in [
            ("Copy", glyph::COPY),
            ("Edit", glyph::EDIT),
            ("Save as", glyph::SAVE),
            ("Copy text", glyph::OCR),
            ("Pin", glyph::PIN),
            ("Delete", glyph::DELETE),
        ] {
            if ui.icon_button(n, rf(bx, y, 32.0, 32.0), g, false) {
                match n {
                    "Copy" => self.jobs.push(Job::Copy),
                    "Edit" => self.jobs.push(Job::Open),
                    "Save as" => self.jobs.push(Job::Save),
                    "Delete" => self.jobs.push(Job::Delete),
                    "Pin" => {
                        *self.next.borrow_mut() = Next::Pin;
                        self.jobs.push(Job::Quit);
                    }
                    _ => {
                        *self.next.borrow_mut() = Next::Ocr;
                        self.jobs.push(Job::Quit);
                    }
                }
            }
            bx += 36.0;
        }
    }
    fn after(&mut self, h: HWND) {
        // SAFETY: timers, properties and messages on our own window.
        unsafe {
            if !self.timer {
                self.timer = true;
                SetTimer(Some(h), TIMER_TICK, 100, None);
            }
            if self.needs_user() {
                _ = SetPropW(h, KEEP, Some(HANDLE(1 as _)));
            } else {
                _ = RemovePropW(h, KEEP);
            }
        }
        for j in std::mem::take(&mut self.jobs) {
            match j {
                Job::Copy => {
                    // Pressing the button is the explicit consent to wait for a hung owner.
                    self.rx = Some(copy_async(&self.cfg, self.img.clone(), clipboard::FORCED));
                    self.report = None;
                    self.note = None;
                }
                Job::Save => match output::save_as(h, &self.cfg, &self.img, self.mode) {
                    Ok(Some(p)) => {
                        self.note =
                            Some((format!("Saved {}", p.file_name().unwrap_or_default().to_string_lossy()), true));
                        self.report = None;
                        self.left_ms = 2500;
                    }
                    Ok(None) => {}
                    Err(e) => self.note = Some((format!("Not saved: {e}"), false)),
                },
                Job::Delete => {
                    if let Some(s) = self.saver.take() {
                        self.saved = s.join().unwrap_or_default();
                    }
                    for p in [self.saved.file.take(), self.saved.history.take()].into_iter().flatten() {
                        output::recycle(&p);
                    }
                    close(h);
                }
                Job::Open => {
                    if let Some(s) = self.saver.take() {
                        self.saved = s.join().unwrap_or_default();
                    }
                    *self.next.borrow_mut() = Next::Edit(self.saved.file.clone());
                    close(h);
                }
                Job::Quit => close(h),
            }
            // SAFETY: repaint of our own window.
            unsafe { _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(h), None, false) };
        }
    }
    fn message(&mut self, h: HWND, m: u32, w: WPARAM, _l: LPARAM) -> Option<LRESULT> {
        match m {
            WM_TARGET_LOST => self.thumb = None,
            WM_MOUSEACTIVATE => return Some(LRESULT(MA_NOACTIVATE as isize)),
            WM_TIMER if w.0 == TIMER_TICK => {
                if self.poll() {
                    // SAFETY: repaint of our own window.
                    unsafe { _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(h), None, false) };
                }
                // Undecided failures stay until the user acts; the screenshot exists nowhere else.
                if !self.hovered && self.rx.is_none() && !self.needs_user() {
                    self.left_ms -= 100;
                    if self.left_ms <= 0 {
                        close(h);
                    }
                }
                return Some(LRESULT(0));
            }
            _ => {}
        }
        None
    }
    fn closing(&mut self, _h: HWND) -> bool {
        // A newer capture may ask us to go. Finish a running copy and writing files first; a copy
        // that fails now still needs the user's decision.
        if let Some(r) = self.rx.take().and_then(|r| r.recv().ok()) {
            let ok = r.status == Status::Ok;
            self.report = Some(r);
            if !ok {
                return false;
            }
        }
        if let Some(s) = self.saver.take() {
            _ = s.join();
        }
        true
    }
}
fn close(h: HWND) {
    // SAFETY: posted to our own window.
    unsafe { _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0)) };
}

#[allow(clippy::too_many_arguments)]
pub fn preview(
    cfg: &Config,
    img: Arc<Image>,
    mode: &'static str,
    at: (i32, i32),
    report: Option<Report>,
    rx: Option<mpsc::Receiver<Report>>,
    saver: JoinHandle<Saved>,
    blank: bool,
) -> Next {
    let next = Rc::new(RefCell::new(Next::None));
    let v = Preview::new(cfg, img, mode, report, rx, Some(saver), blank, next.clone());
    let size = (392.0, 112.0);
    let o = Options {
        title: "Clippa preview",
        class: CLASS,
        size,
        min: size,
        style: Style::Toast,
        at: Some(place(size, at)),
        gpu: false,
    };
    if let Err(e) = host::run(Box::new(v), cfg, o) {
        crate::config::log(cfg, &format!("preview failed: {e}"));
    }
    next.take()
}

/// The preview without its window, for the QA renderer.
pub fn preview_view(cfg: &Config, img: &Image, r: Report) -> Box<dyn View> {
    Box::new(Preview::new(cfg, Arc::new(img.clone()), "region", Some(r), None, None, false, Rc::default()))
}

struct Message {
    title: String,
    body: String,
    left_ms: i32,
    hovered: bool,
    quit: bool,
    timer: bool,
}
impl View for Message {
    fn frame(&mut self, ui: &mut Ui, (w, h): (f32, f32)) {
        let t = ui.t;
        self.hovered = rf(0.0, 0.0, w, h).has(ui.st.input.mouse);
        ui.p.rect(rf(0.0, 0.0, w, h), t.card);
        ui.p.rrect(rf(14.0, 17.0, 3.0, 16.0), 1.5, t.accent);
        ui.label(&self.title, rf(26.0, 14.0, w - 66.0, 22.0), 13.5, SEMIBOLD, t.text);
        let r = rf(26.0, 39.0, w - 42.0, h - 50.0);
        ui.p.push_clip(r);
        ui.p.para(&self.body, r, 12.0, t.dim);
        ui.p.pop_clip();
        self.quit |= ui.icon_button("Close", rf(w - 34.0, 8.0, 26.0, 26.0), glyph::CLOSE, false);
    }
    fn after(&mut self, h: HWND) {
        if !self.timer {
            self.timer = true;
            // SAFETY: timer on our own window.
            unsafe { SetTimer(Some(h), TIMER_TICK, 100, None) };
        }
        if self.quit {
            close(h);
        }
    }
    fn message(&mut self, h: HWND, m: u32, w: WPARAM, _: LPARAM) -> Option<LRESULT> {
        if m == WM_MOUSEACTIVATE {
            return Some(LRESULT(MA_NOACTIVATE as isize));
        }
        if m == WM_TIMER && w.0 == TIMER_TICK {
            if !self.hovered {
                self.left_ms -= 100;
            }
            if self.left_ms <= 0 {
                close(h);
            }
            return Some(LRESULT(0));
        }
        None
    }
}
pub fn message(cfg: &Config, title: &str, body: &str) {
    let size = (372.0, 100.0);
    let v = Message {
        title: title.into(),
        body: body.chars().take(400).collect(),
        left_ms: 6000,
        hovered: false,
        quit: false,
        timer: false,
    };
    let o = Options {
        title: "Clippa",
        class: CLASS,
        size,
        min: size,
        style: Style::Toast,
        at: Some(place(size, capture::cursor_pos())),
        gpu: false,
    };
    _ = host::run(Box::new(v), cfg, o);
}

struct Countdown {
    end: u64,
    go: Rc<RefCell<bool>>,
    timer: bool,
}
impl View for Countdown {
    fn frame(&mut self, ui: &mut Ui, (w, h): (f32, f32)) {
        let t = ui.t;
        ui.p.rect(rf(0.0, 0.0, w, h), t.card);
        let left = self.end.saturating_sub(win::now_us()).div_ceil(1_000_000);
        ui.p.text(&left.to_string(), rf(8.0, 0.0, 44.0, h), 22.0, SEMIBOLD, t.accent, Align::Center);
        ui.label("Capturing soon", rf(58.0, 0.0, 110.0, h), 13.0, REGULAR, t.text);
        if ui.button("Cancel", rf(w - 84.0, 10.0, 74.0, h - 20.0), None, Kind::Normal) {
            self.end = u64::MAX;
        }
    }
    fn after(&mut self, h: HWND) {
        if !self.timer {
            self.timer = true;
            // SAFETY: timer on our own window.
            unsafe { SetTimer(Some(h), TIMER_TICK, 100, None) };
        }
        if self.end == u64::MAX {
            close(h);
        }
    }
    fn message(&mut self, h: HWND, m: u32, w: WPARAM, _: LPARAM) -> Option<LRESULT> {
        if m == WM_MOUSEACTIVATE {
            return Some(LRESULT(MA_NOACTIVATE as isize));
        }
        if m == WM_TIMER && w.0 == TIMER_TICK {
            if win::now_us() >= self.end {
                *self.go.borrow_mut() = true;
                close(h);
            }
            // SAFETY: repaint of our own window.
            unsafe { _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(h), None, false) };
            return Some(LRESULT(0));
        }
        None
    }
}
/// Returns false if the user cancelled. The notice is hidden from captures anyway.
pub fn countdown(cfg: &Config, secs: u32) -> bool {
    let go = Rc::new(RefCell::new(false));
    let size = (270.0, 52.0);
    let v = Countdown { end: win::now_us() + secs as u64 * 1_000_000, go: go.clone(), timer: false };
    let o = Options {
        title: "Clippa countdown",
        class: CLASS,
        size,
        min: size,
        style: Style::Toast,
        at: Some(place(size, capture::cursor_pos())),
        gpu: false,
    };
    _ = host::run(Box::new(v), cfg, o);
    *go.borrow()
}
