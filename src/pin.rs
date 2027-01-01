//! A screenshot floating above other windows. Drag to move, wheel to zoom, double-click to close.
use crate::config::Config;
use crate::gfx::*;
use crate::host::{self, Options, Style, View, WM_TARGET_LOST};
use crate::image::Image;
use crate::ui::Ui;
use crate::win::{self, Rect};
use crate::{capture, clipboard, output, worker};
use std::sync::Arc;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

struct Pin {
    cfg: Config,
    img: Arc<Image>,
    bmp: Option<ID2D1Bitmap>,
    zoom: f32,
}
const COPY: usize = 1;
const SAVE: usize = 2;
const RESET: usize = 3;
const CLOSE: usize = 4;

impl Pin {
    fn menu(&mut self, h: HWND) {
        let p = capture::cursor_pos();
        // SAFETY: the menu is destroyed after use; commands come back as the return value.
        let cmd = unsafe {
            let Ok(m) = CreatePopupMenu() else { return };
            for (i, s) in [
                (COPY, w!("Copy\tCtrl+C")),
                (SAVE, w!("Save as…\tCtrl+S")),
                (RESET, w!("Actual size\tCtrl+0")),
                (CLOSE, w!("Close\tEsc")),
            ] {
                _ = AppendMenuW(m, MF_STRING, i, s);
            }
            let c = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, p.0, p.1, None, h, None);
            _ = DestroyMenu(m);
            c.0 as usize
        };
        self.command(h, cmd);
    }
    fn command(&mut self, h: HWND, c: usize) {
        match c {
            COPY => _ = worker::copy_async(&self.cfg, self.img.clone(), clipboard::FORCED).recv(),
            SAVE => _ = output::save_as(h, &self.cfg, &self.img, "pin"),
            RESET => self.set_zoom(h, 1.0),
            // SAFETY: posted to our own window.
            CLOSE => unsafe { _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0)) },
            _ => {}
        }
    }
    fn set_zoom(&mut self, h: HWND, z: f32) {
        self.zoom = z.clamp(0.1, 8.0);
        let (w, ht) =
            ((self.img.w as f32 * self.zoom).max(24.0) as i32, (self.img.h as f32 * self.zoom).max(24.0) as i32);
        let r = capture::window_rect(h);
        let (cx, cy) = (r.x + r.w / 2, r.y + r.h / 2);
        // SAFETY: our own window.
        unsafe { _ = SetWindowPos(h, None, cx - w / 2, cy - ht / 2, w, ht, SWP_NOZORDER | SWP_NOACTIVATE) };
    }
}
impl View for Pin {
    fn frame(&mut self, ui: &mut Ui, (w, h): (f32, f32)) {
        if self.bmp.is_none() {
            self.bmp = ui.p.bitmap(&self.img).ok();
        }
        if let Some(b) = &self.bmp {
            ui.p.image(b, rf(0.0, 0.0, w, h), self.zoom < 2.0 && self.zoom != 1.0);
        }
    }
    fn message(&mut self, h: HWND, m: u32, w: WPARAM, _: LPARAM) -> Option<LRESULT> {
        match m {
            WM_TARGET_LOST => self.bmp = None,
            // The whole picture acts as a title bar, so Windows provides dragging and snapping.
            WM_NCHITTEST => return Some(LRESULT(HTCAPTION as isize)),
            WM_NCLBUTTONDBLCLK => self.command(h, CLOSE),
            WM_NCRBUTTONUP => self.menu(h),
            WM_MOUSEWHEEL => {
                let d = ((w.0 >> 16) as u16 as i16) as f32 / 120.0;
                let z = self.zoom * 1.1f32.powf(d);
                self.set_zoom(h, if (z - 1.0).abs() < 0.04 { 1.0 } else { z });
            }
            WM_KEYDOWN => {
                // SAFETY: no preconditions.
                let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
                match (w.0 as u8, ctrl) {
                    (b'C', true) => self.command(h, COPY),
                    (b'S', true) => self.command(h, SAVE),
                    (b'0', true) => self.command(h, RESET),
                    (27, _) => self.command(h, CLOSE),
                    _ => return None,
                }
            }
            _ => return None,
        }
        (m != WM_TARGET_LOST).then_some(LRESULT(0))
    }
}

pub fn run(cfg: &Config, img: Arc<Image>, at: (i32, i32)) -> i32 {
    let m = capture::monitors();
    let wk = capture::monitor_at(&m, at).map_or(Rect::new(0, 0, 800, 600), |m| m.work);
    // Start at actual size unless it would fill the screen.
    let zoom = (wk.w as f32 * 0.8 / img.w as f32).min(wk.h as f32 * 0.8 / img.h as f32).min(1.0);
    let (w, h) = (((img.w as f32 * zoom) as i32).max(24), ((img.h as f32 * zoom) as i32).max(24));
    let x = (at.0 - w).clamp(wk.x, (wk.right() - w).max(wk.x));
    let y = (at.1 - h).clamp(wk.y, (wk.bottom() - h).max(wk.y));
    let v = Pin { cfg: cfg.clone(), img, bmp: None, zoom };
    let o = Options {
        title: "Clippa pin",
        class: w!("ClippaPin"),
        size: (0.0, 0.0),
        min: (0.0, 0.0),
        style: Style::Pin,
        at: Some(Rect::new(x, y, w, h)),
        gpu: false,
    };
    if let Err(e) = host::run(Box::new(v), cfg, o) {
        win::error_box(&format!("The screenshot could not be pinned.\n{}", e.message()));
        return 1;
    }
    0
}
