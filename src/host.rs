//! Window host for [`View`]s: input plumbing, DPI, painting, theming.
use crate::config::Config;
use crate::gfx::*;
use crate::theme::{self, Theme};
use crate::ui::{Cursor, Id, Node, Ui, UiState};
use crate::win::{self, Dib, Rect};
use std::cell::{Cell, RefCell};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::Ime::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

pub trait View {
    fn frame(&mut self, ui: &mut Ui, size: (f32, f32));
    /// Runs after painting, outside the render target. Dialogs and slow work belong here.
    fn after(&mut self, _h: HWND) {}
    fn message(&mut self, _h: HWND, _m: u32, _w: WPARAM, _l: LPARAM) -> Option<LRESULT> {
        None
    }
    /// Return false to keep the window open.
    fn closing(&mut self, _h: HWND) -> bool {
        true
    }
    fn theme(&self) -> Option<Theme> {
        None
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Style {
    Normal,
    /// Topmost, never activated, excluded from captures.
    Toast,
    /// Topmost borderless floating image.
    Pin,
}
pub struct Options<'a> {
    pub title: &'a str,
    pub class: PCWSTR,
    /// DIPs for `Normal`, physical pixels for the rest when `at` is set.
    pub size: (f32, f32),
    pub min: (f32, f32),
    pub style: Style,
    pub at: Option<Rect>,
    /// GPU target. Only the editor canvas benefits.
    pub gpu: bool,
}

enum Surface {
    Gpu(ID2D1HwndRenderTarget, Painter),
    Cpu(DcTarget, Dib),
}
struct Inner {
    view: Box<dyn View>,
    st: UiState,
    surface: Option<Surface>,
    gpu: bool,
    cfg: Config,
    last_click: (u32, (i32, i32)),
    tracking: bool,
}
struct Host {
    inner: RefCell<Inner>,
    style: Style,
    min: (f32, f32),
    cursor: Cell<Cursor>,
}

/// Posted by UI Automation to activate a control by id.
pub const WM_INVOKE: u32 = WM_APP + 40;
const TIMER_ANIM: usize = 0xA11;

pub fn run(view: Box<dyn View>, cfg: &Config, o: Options) -> Result<()> {
    crate::codec::com_init();
    win::register_class(o.class, Some(proc_), IDC_ARROW, CS_DBLCLKS);
    let (style, ex) = match o.style {
        Style::Normal => (WS_OVERLAPPEDWINDOW, WINDOW_EX_STYLE(0)),
        Style::Toast => (WS_POPUP, WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE),
        Style::Pin => (WS_POPUP, WS_EX_TOPMOST | WS_EX_TOOLWINDOW),
    };
    let host = Box::new(Host {
        inner: RefCell::new(Inner {
            view,
            st: UiState::new(cfg.animations && animations_enabled()),
            surface: None,
            gpu: o.gpu,
            cfg: cfg.clone(),
            last_click: Default::default(),
            tracking: false,
        }),
        style: o.style,
        min: o.min,
        cursor: Default::default(),
    });
    let title = win::wide(o.title);
    // SAFETY: the host outlives the window: it is dropped after the message loop ends, and the
    // pointer is cleared in WM_NCDESTROY.
    unsafe {
        let m = crate::capture::monitors();
        let mon = crate::capture::monitor_at(&m, crate::capture::cursor_pos()).cloned();
        let r = o.at.unwrap_or_else(|| {
            let (s, wk) = mon.map_or((1.0, Rect::new(0, 0, 1280, 720)), |m| (m.scale, m.work));
            let mut r = RECT { right: (o.size.0 * s) as i32, bottom: (o.size.1 * s) as i32, ..Default::default() };
            _ = AdjustWindowRectExForDpi(&mut r, style, false, ex, (96.0 * s) as u32);
            let (w, h) = ((r.right - r.left).min(wk.w), (r.bottom - r.top).min(wk.h));
            Rect::new(wk.x + (wk.w - w) / 2, wk.y + (wk.h - h) / 2, w, h)
        });
        let hwnd = CreateWindowExW(
            ex,
            o.class,
            PCWSTR(title.as_ptr()),
            style,
            r.x,
            r.y,
            r.w,
            r.h,
            None,
            None,
            Some(win::hinst()),
            None,
        )?;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, &*host as *const Host as isize);
        decorate(hwnd, o.style, &host);
        match o.style {
            Style::Toast => {
                // Keeps the preview out of the next screenshot and out of recordings.
                _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
                _ = SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
            }
            _ => {
                // First picture is drawn while cloaked, so no white flash.
                cloak(hwnd, true);
                _ = ShowWindow(hwnd, SW_SHOW);
                _ = UpdateWindow(hwnd);
                cloak(hwnd, false);
                _ = SetForegroundWindow(hwnd);
            }
        }
        win::message_loop();
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
    }
    drop(host);
    Ok(())
}

pub fn cloak(h: HWND, on: bool) {
    let v: BOOL = on.into();
    // SAFETY: attribute size matches.
    unsafe { _ = DwmSetWindowAttribute(h, DWMWA_CLOAK, &v as *const _ as _, 4) };
}
pub fn animations_enabled() -> bool {
    let mut v = BOOL(1);
    // SAFETY: BOOL out parameter.
    unsafe {
        _ = SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(&mut v as *mut _ as _), Default::default())
    };
    v.as_bool()
}

fn decorate(h: HWND, s: Style, host: &Host) {
    let t = host
        .inner
        .try_borrow()
        .map(|i| i.view.theme().unwrap_or_else(|| theme::resolve(i.cfg.theme)))
        .unwrap_or(theme::DARK);
    let bgr = |c: Color| {
        let v = c.to_hex();
        COLORREF(((v & 255) << 16) | (v & 0xff00) | (v >> 16))
    };
    // SAFETY: unknown attributes fail harmlessly on Windows 10.
    unsafe {
        let dark: BOOL = t.dark.into();
        _ = DwmSetWindowAttribute(h, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as _, 4);
        let c = bgr(t.side);
        _ = DwmSetWindowAttribute(h, DWMWA_CAPTION_COLOR, &c as *const _ as _, 4);
        if s != Style::Normal {
            let r = DWMWCP_ROUND;
            _ = DwmSetWindowAttribute(h, DWMWA_WINDOW_CORNER_PREFERENCE, &r as *const _ as _, 4);
            let b = bgr(t.border);
            _ = DwmSetWindowAttribute(h, DWMWA_BORDER_COLOR, &b as *const _ as _, 4);
        }
    }
}

/// UI Automation calls arrive on its own threads, so the snapshot is shared behind a lock.
/// Every UI process shows one hosted window at a time.
static NODES: std::sync::Mutex<Vec<Node>> = std::sync::Mutex::new(Vec::new());
/// Accessible snapshot of the window's controls, in client DIPs.
pub fn nodes() -> Vec<Node> {
    NODES.lock().unwrap().clone()
}

impl Inner {
    fn paint(&mut self, h: HWND, host: &Host) {
        let mut r = RECT::default();
        // SAFETY: h is our live window.
        unsafe { _ = GetClientRect(h, &mut r) };
        let (w, ht) = (r.right, r.bottom);
        if w <= 0 || ht <= 0 {
            return;
        }
        let scale = win::scale_of(h);
        if let Err(e) = self.render(h, host, w, ht, scale) {
            // Device lost or removed: rebuild next time. D2DERR_RECREATE_TARGET is the usual code.
            self.surface = None;
            crate::config::log(&self.cfg, &format!("render target rebuilt: {e}"));
            if self.gpu && e.code() != D2DERR_RECREATE_TARGET {
                self.gpu = false;
            }
            // SAFETY: schedules another paint.
            unsafe { _ = InvalidateRect(Some(h), None, false) };
        }
    }
    fn render(&mut self, h: HWND, host: &Host, w: i32, ht: i32, scale: f32) -> Result<()> {
        let size = D2D_SIZE_U { width: w as u32, height: ht as u32 };
        // SAFETY: targets are created for, and used with, this window only.
        unsafe {
            if self.surface.is_none() {
                self.surface = Some(if self.gpu {
                    let hp = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                        hwnd: h,
                        pixelSize: size,
                        presentOptions: D2D1_PRESENT_OPTIONS_NONE,
                    };
                    let rt = fx().d2d.CreateHwndRenderTarget(
                        &target_props(D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_ALPHA_MODE_IGNORE),
                        &hp,
                    )?;
                    let p = Painter::new(rt.cast()?)?;
                    Surface::Gpu(rt, p)
                } else {
                    Surface::Cpu(DcTarget::new()?, Dib::new(w, ht)?)
                });
                _ = self.view.message(h, WM_TARGET_LOST, WPARAM(0), LPARAM(0));
            }
            let t = self.view.theme().unwrap_or_else(|| theme::resolve(self.cfg.theme));
            let dips = (w as f32 / scale, ht as f32 / scale);
            let (view, st) = (&mut self.view, &mut self.st);
            let mut frame = |p: &Painter| {
                p.clear(t.bg);
                let mut ui = Ui::begin(p, t, st);
                view.frame(&mut ui, dips);
                ui.end();
            };
            match self.surface.as_mut().unwrap() {
                Surface::Gpu(rt, p) => {
                    let s = rt.GetPixelSize();
                    if (s.width, s.height) != (size.width, size.height) {
                        rt.Resize(&size)?;
                    }
                    rt.SetDpi(96.0 * scale, 96.0 * scale);
                    rt.BeginDraw();
                    frame(p);
                    rt.EndDraw(None, None)?;
                }
                Surface::Cpu(rt, dib) => {
                    if (dib.w, dib.h) != (w, ht) {
                        *dib = Dib::new(w, ht)?;
                    }
                    rt.draw(dib, Rect::new(0, 0, w, ht), scale, frame)?;
                    let dc = GetDC(Some(h));
                    _ = BitBlt(dc, 0, 0, w, ht, Some(dib.dc), 0, 0, SRCCOPY);
                    ReleaseDC(Some(h), dc);
                }
            }
        }
        let st = &mut self.st;
        st.input.end_frame();
        host.cursor.set(st.cursor);
        *NODES.lock().unwrap() = st.nodes.clone();
        // SAFETY: timers and invalidation on our own window.
        unsafe {
            if st.animating {
                SetTimer(Some(h), TIMER_ANIM, 10, None);
            } else {
                _ = KillTimer(Some(h), TIMER_ANIM);
            }
            if st.repaint {
                _ = InvalidateRect(Some(h), None, false);
            }
        }
        Ok(())
    }
}

/// Sent to views when their device-dependent bitmaps must be recreated.
pub const WM_TARGET_LOST: u32 = WM_APP + 41;

fn load_cursor(c: Cursor) -> HCURSOR {
    let n = match c {
        Cursor::Arrow => IDC_ARROW,
        Cursor::Hand => IDC_HAND,
        Cursor::Text => IDC_IBEAM,
        Cursor::Cross => IDC_CROSS,
        Cursor::Move => IDC_SIZEALL,
        Cursor::SizeWe => IDC_SIZEWE,
        Cursor::SizeNs => IDC_SIZENS,
        Cursor::SizeNwse => IDC_SIZENWSE,
        Cursor::SizeNesw => IDC_SIZENESW,
    };
    // SAFETY: shared system cursor.
    unsafe { LoadCursorW(None, n).unwrap_or_default() }
}

unsafe extern "system" fn proc_(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: the pointer is set right after creation and cleared before the host is dropped.
    unsafe {
        let Some(host) = (GetWindowLongPtrW(h, GWLP_USERDATA) as *const Host).as_ref() else {
            return DefWindowProcW(h, m, w, l);
        };
        match m {
            WM_ERASEBKGND => return LRESULT(1),
            WM_DESTROY => {
                PostQuitMessage(0);
                return LRESULT(0);
            }
            WM_SETCURSOR if (l.0 & 0xffff) as u32 == HTCLIENT => {
                SetCursor(Some(load_cursor(host.cursor.get())));
                return LRESULT(1);
            }
            WM_GETMINMAXINFO if host.style == Style::Normal => {
                let s = win::scale_of(h);
                (*(l.0 as *mut MINMAXINFO)).ptMinTrackSize =
                    POINT { x: (host.min.0 * s) as i32, y: (host.min.1 * s) as i32 };
                return LRESULT(0);
            }
            WM_DPICHANGED if host.style != Style::Toast => {
                let r: Rect = (*(l.0 as *const RECT)).into();
                _ = SetWindowPos(h, None, r.x, r.y, r.w, r.h, SWP_NOZORDER | SWP_NOACTIVATE);
                _ = InvalidateRect(Some(h), None, false);
                return LRESULT(0);
            }
            WM_GETOBJECT if host.style != Style::Pin => {
                if let Some(r) = crate::uia::get_object(h, w, l) {
                    return r;
                }
            }
            _ => {}
        }
        // Modal dialogs opened by a view re-enter this procedure. RefCell refuses the second
        // borrow, so those messages get default handling instead of aliasing the view.
        let Ok(mut g) = host.inner.try_borrow_mut() else {
            if m == WM_PAINT {
                _ = ValidateRect(Some(h), None);
                return LRESULT(0);
            }
            if m == WM_CLOSE {
                return LRESULT(0);
            }
            return DefWindowProcW(h, m, w, l);
        };
        let i = &mut *g;
        if let Some(r) = i.view.message(h, m, w, l) {
            return r;
        }
        let scale = win::scale_of(h);
        let pt = |l: LPARAM| {
            let (x, y) = win::lparam_point(l);
            (x as f32 / scale, y as f32 / scale)
        };
        // Button transitions are painted synchronously: a press and release arriving in the same
        // batch must be seen as two events.
        let mut now = false;
        let mut soon = false;
        i.st.input.shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
        i.st.input.ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
        i.st.input.alt = GetKeyState(VK_MENU.0 as i32) < 0;
        match m {
            WM_PAINT => {
                _ = ValidateRect(Some(h), None);
                i.paint(h, host);
                i.view.after(h);
                return LRESULT(0);
            }
            WM_SIZE => soon = true,
            WM_MOUSEMOVE => {
                i.st.input.mouse = pt(l);
                if !i.tracking {
                    let mut t = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: h,
                        dwHoverTime: 0,
                    };
                    i.tracking = TrackMouseEvent(&mut t).is_ok();
                }
                soon = true;
            }
            WM_MOUSELEAVE => {
                i.tracking = false;
                if !i.st.input.down {
                    i.st.input.mouse = (-1e4, -1e4);
                }
                soon = true;
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                let (t, p) = (GetMessageTime() as u32, win::lparam_point(l));
                let near = (p.0 - i.last_click.1.0).abs() < 5 && (p.1 - i.last_click.1.1).abs() < 5;
                i.st.input.double = near && t.wrapping_sub(i.last_click.0) < GetDoubleClickTime();
                i.last_click = (if i.st.input.double { 0 } else { t }, p);
                i.st.input.mouse = pt(l);
                i.st.input.down = true;
                i.st.input.pressed = true;
                SetCapture(h);
                now = true;
            }
            WM_LBUTTONUP => {
                i.st.input.mouse = pt(l);
                i.st.input.down = false;
                i.st.input.released = true;
                _ = ReleaseCapture();
                now = true;
            }
            WM_CAPTURECHANGED | WM_CANCELMODE => {
                i.st.input.down = false;
                soon = true;
            }
            WM_RBUTTONDOWN => {
                i.st.input.mouse = pt(l);
                i.st.input.right_pressed = true;
                now = true;
            }
            WM_MOUSEWHEEL => {
                i.st.input.wheel += ((w.0 >> 16) as u16 as i16) as f32 / 120.0;
                let mut p = POINT { x: win::lparam_point(l).0, y: win::lparam_point(l).1 };
                _ = ScreenToClient(h, &mut p);
                i.st.input.mouse = (p.x as f32 / scale, p.y as f32 / scale);
                soon = true;
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let k = VIRTUAL_KEY(w.0 as u16);
                i.st.input.keys.push(k);
                now = true;
                // Leave Alt+F4, Alt+Space and friends to Windows unless a shortcut is being recorded.
                if m == WM_SYSKEYDOWN && !i.st.recording {
                    i.st.input.keys.pop();
                    drop(g);
                    return DefWindowProcW(h, m, w, l);
                }
            }
            // Print Screen only ever produces a key-up message.
            WM_KEYUP | WM_SYSKEYUP if w.0 as u16 == VK_SNAPSHOT.0 => {
                i.st.input.keys.push(VK_SNAPSHOT);
                now = true;
            }
            WM_CHAR => {
                if let Some(c) = char::from_u32(w.0 as u32).filter(|c| !c.is_control()) {
                    i.st.input.chars.push(c);
                    now = true;
                }
            }
            WM_IME_STARTCOMPOSITION => {
                // Place the candidate window near the pointer's last click, where text is edited.
                let c = ImmGetContext(h);
                let p = i.st.input.mouse;
                let f = COMPOSITIONFORM {
                    dwStyle: CFS_POINT,
                    ptCurrentPos: POINT { x: (p.0 * scale) as i32, y: (p.1 * scale) as i32 },
                    ..Default::default()
                };
                _ = ImmSetCompositionWindow(c, &f);
                _ = ImmReleaseContext(h, c);
                drop(g);
                return DefWindowProcW(h, m, w, l);
            }
            WM_TIMER if w.0 == TIMER_ANIM => soon = true,
            WM_INVOKE => {
                i.st.invoke = w.0 as Id;
                now = true;
            }
            WM_SETTINGCHANGE | WM_THEMECHANGED | WM_SYSCOLORCHANGE => {
                drop(g);
                decorate(h, host.style, host);
                _ = InvalidateRect(Some(h), None, false);
                return DefWindowProcW(h, m, w, l);
            }
            WM_CLOSE => {
                if i.view.closing(h) {
                    drop(g);
                    _ = DestroyWindow(h);
                }
                return LRESULT(0);
            }
            _ => {
                drop(g);
                return DefWindowProcW(h, m, w, l);
            }
        }
        drop(g);
        if soon || now {
            _ = InvalidateRect(Some(h), None, false);
        }
        if now {
            _ = UpdateWindow(h);
        }
        LRESULT(0)
    }
}

/// Applies a theme change made inside the running window.
pub fn refresh_theme(h: HWND) {
    // SAFETY: posts to our own window.
    unsafe { _ = PostMessageW(Some(h), WM_THEMECHANGED, WPARAM(0), LPARAM(0)) };
}

/// Draws a view without a window. Used by the QA tool to review the interface.
pub fn snapshot(view: &mut dyn View, size: (f32, f32), scale: f32, mouse: (f32, f32)) -> Result<crate::image::Image> {
    let (w, h) = ((size.0 * scale) as i32, (size.1 * scale) as i32);
    let dib = Dib::new(w, h)?;
    let rt = DcTarget::new()?;
    let t = view.theme().unwrap_or(theme::DARK);
    let mut st = UiState::default();
    st.input.mouse = mouse;
    // Several passes let layouts that depend on the previous frame settle.
    for _ in 0..3 {
        rt.draw(&dib, Rect::new(0, 0, w, h), scale, |p| {
            p.clear(t.bg);
            let mut ui = Ui::begin(p, t, &mut st);
            view.frame(&mut ui, size);
            ui.end();
        })?;
        std::thread::sleep(std::time::Duration::from_millis(60));
    }
    let mut px = dib.bytes().to_vec();
    px.chunks_exact_mut(4).for_each(|p| p[3] = 255);
    Ok(crate::image::Image { w: w as u32, h: h as u32, px })
}
