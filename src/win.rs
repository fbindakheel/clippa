//! Small safe-ish wrappers shared by every role of the executable.
use std::ffi::{OsStr, c_void};
use std::os::windows::ffi::OsStrExt;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Performance::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

pub fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(Some(0)).collect()
}

/// Decodes a possibly NUL-terminated UTF-16 buffer.
pub fn from_wide(s: &[u16]) -> String {
    let n = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    String::from_utf16_lossy(&s[..n])
}

pub fn hinst() -> HINSTANCE {
    // SAFETY: a null name returns the handle of the running executable, which is never unloaded.
    unsafe { GetModuleHandleW(None).unwrap_or_default().into() }
}

/// Owned kernel handle.
pub struct Handle(pub HANDLE);
// SAFETY: kernel handles are process-wide and may be used or closed from any thread.
unsafe impl Send for Handle {}
impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            // SAFETY: we own the handle and drop runs once.
            unsafe { _ = CloseHandle(self.0) }
        }
    }
}

/// Monotonic clock in microseconds, comparable between processes.
pub fn now_us() -> u64 {
    let (mut c, mut f) = (0i64, 0i64);
    // SAFETY: both out pointers are valid; these calls cannot fail on supported Windows versions.
    unsafe {
        _ = QueryPerformanceCounter(&mut c);
        _ = QueryPerformanceFrequency(&mut f);
    }
    (c as u128 * 1_000_000 / f.max(1) as u128) as u64
}

pub fn process_name(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    // SAFETY: the handle is owned by `Handle`; the buffer length is passed with the pointer.
    unsafe {
        let h = Handle(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?);
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        QueryFullProcessImageNameW(h.0, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n).ok()?;
        let p = String::from_utf16_lossy(&buf[..n as usize]);
        Some(p.rsplit('\\').next().unwrap_or(&p).to_string())
    }
}

pub fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0;
    // SAFETY: tolerates stale window handles by returning 0.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

pub struct Child {
    pub process: Handle,
    pub pid: u32,
}
impl Child {
    /// Waits for exit, returning the exit code, or `None` on timeout.
    pub fn wait(&self, ms: u32) -> Option<u32> {
        // SAFETY: the process handle is owned and valid.
        unsafe {
            if WaitForSingleObject(self.process.0, ms) != WAIT_OBJECT_0 {
                return None;
            }
            let mut code = 0;
            GetExitCodeProcess(self.process.0, &mut code).ok()?;
            Some(code)
        }
    }
    pub fn kill(&self) {
        // SAFETY: only ever our own child.
        unsafe {
            _ = TerminateProcess(self.process.0, 0xDEAD);
            _ = WaitForSingleObject(self.process.0, 2000);
        }
    }
}

pub fn exe_path() -> String {
    std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default()
}

/// Starts `exe args`, inheriting only the listed handles.
/// `desktop` selects a window station and desktop (the QA harness uses it to isolate the clipboard).
pub fn spawn(exe: &str, args: &str, inherit: &[HANDLE], desktop: Option<&str>) -> Result<Child> {
    let mut cmd = wide(format!("\"{exe}\" {args}"));
    let mut desk = desktop.map(wide);
    // SAFETY: every pointer handed to CreateProcessW outlives the call; the attribute list is
    // initialised with the size the system asked for and deleted before its storage is dropped.
    unsafe {
        let mut si = STARTUPINFOEXW::default();
        si.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        // Skip the "app starting" cursor: a background helper must not alter the pointer.
        si.StartupInfo.dwFlags = STARTF_FORCEOFFFEEDBACK;
        if let Some(d) = desk.as_mut() {
            si.StartupInfo.lpDesktop = PWSTR(d.as_mut_ptr());
        }
        let mut size = 0;
        _ = InitializeProcThreadAttributeList(None, 1, None, &mut size);
        let mut store = vec![0usize; size.div_ceil(size_of::<usize>())];
        let list = LPPROC_THREAD_ATTRIBUTE_LIST(store.as_mut_ptr() as *mut c_void);
        InitializeProcThreadAttributeList(Some(list), 1, None, &mut size)?;
        if !inherit.is_empty() {
            UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                Some(inherit.as_ptr() as *const c_void),
                size_of_val(inherit),
                None,
                None,
            )?;
        }
        si.lpAttributeList = list;
        let mut pi = PROCESS_INFORMATION::default();
        let r = CreateProcessW(
            None,
            Some(PWSTR(cmd.as_mut_ptr())),
            None,
            None,
            !inherit.is_empty(),
            EXTENDED_STARTUPINFO_PRESENT,
            None,
            None,
            &si.StartupInfo,
            &mut pi,
        );
        DeleteProcThreadAttributeList(list);
        r?;
        drop(Handle(pi.hThread));
        Ok(Child { process: Handle(pi.hProcess), pid: pi.dwProcessId })
    }
}

pub fn spawn_self(args: &str) -> Result<Child> {
    spawn(&exe_path(), args, &[], None)
}

pub fn register_class(name: PCWSTR, proc_: WNDPROC, cursor: PCWSTR, style: WNDCLASS_STYLES) {
    // SAFETY: registering twice fails harmlessly with ERROR_CLASS_ALREADY_EXISTS.
    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style,
            lpfnWndProc: proc_,
            hInstance: hinst(),
            hIcon: LoadIconW(Some(hinst()), PCWSTR(1 as _)).unwrap_or_default(),
            hCursor: LoadCursorW(None, cursor).unwrap_or_default(),
            lpszClassName: name,
            ..Default::default()
        };
        RegisterClassExW(&wc);
    }
}

/// Stores `state` in the window so that [`window_state`] can find it again.
pub fn attach_state<T>(hwnd: HWND, state: &mut T) {
    // SAFETY: GWLP_USERDATA is reserved for the application.
    unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as *mut T as isize) };
}
pub fn detach_state(hwnd: HWND) {
    // SAFETY: clears the slot only.
    unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
}
/// # Safety
/// The pointer must have been stored by [`attach_state`] with the same `T` and still be live.
/// Windows may re-enter a window procedure; callers keep borrows short around calls that do.
pub unsafe fn window_state<'a, T>(hwnd: HWND) -> Option<&'a mut T> {
    // SAFETY: guaranteed by the caller, see above.
    unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut T).as_mut() }
}

pub fn scale_of(hwnd: HWND) -> f32 {
    // SAFETY: returns 0 for an invalid window.
    let d = unsafe { GetDpiForWindow(hwnd) };
    if d == 0 { 1.0 } else { d as f32 / 96.0 }
}

pub fn lparam_point(l: LPARAM) -> (i32, i32) {
    ((l.0 & 0xffff) as u16 as i16 as i32, ((l.0 >> 16) & 0xffff) as u16 as i16 as i32)
}

pub fn message_loop() {
    let mut m = MSG::default();
    // SAFETY: standard blocking loop; `m` is valid for writes.
    unsafe {
        while GetMessageW(&mut m, None, 0, 0).0 > 0 {
            _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    }
}

pub fn error_box(text: &str) {
    let t = wide(text);
    // SAFETY: NUL-terminated buffer outlives the modal call.
    unsafe { MessageBoxW(None, PCWSTR(t.as_ptr()), w!("Clippa"), MB_OK | MB_ICONWARNING) };
}

/// A top-down 32-bit DIB section selected into its own memory DC.
pub struct Dib {
    pub dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    pub w: i32,
    pub h: i32,
}
impl Dib {
    pub fn new(w: i32, h: i32) -> Result<Dib> {
        let (w, h) = (w.max(1), h.max(1));
        // SAFETY: on any failure the objects created so far are released before returning.
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return Err(Error::from_thread());
            }
            let bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            match CreateDIBSection(None, &bi, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(bmp) if !bits.is_null() => {
                    let old = SelectObject(dc, bmp.into());
                    Ok(Dib { dc, bmp, old, bits: bits as *mut u8, w, h })
                }
                r => {
                    _ = DeleteDC(dc);
                    Err(r.err().unwrap_or_else(|| E_OUTOFMEMORY.into()))
                }
            }
        }
    }
    pub fn bytes(&self) -> &[u8] {
        // SAFETY: the section is w*h*4 bytes and lives as long as self. GdiFlush finishes batched writes.
        unsafe {
            _ = GdiFlush();
            std::slice::from_raw_parts(self.bits, (self.w * self.h * 4) as usize)
        }
    }
    pub fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: as above, with exclusive access through &mut self.
        unsafe {
            _ = GdiFlush();
            std::slice::from_raw_parts_mut(self.bits, (self.w * self.h * 4) as usize)
        }
    }
}
impl Drop for Dib {
    fn drop(&mut self) {
        // SAFETY: restores the stock bitmap first so DeleteObject really frees ours.
        unsafe {
            SelectObject(self.dc, self.old);
            _ = DeleteObject(self.bmp.into());
            _ = DeleteDC(self.dc);
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}
impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Rect { x, y, w, h }
    }
    /// Smallest rectangle covering both pixels, inclusive.
    pub fn from_points(a: (i32, i32), b: (i32, i32)) -> Self {
        let (x, y) = (a.0.min(b.0), a.1.min(b.1));
        Rect::new(x, y, (a.0 - b.0).abs() + 1, (a.1 - b.1).abs() + 1)
    }
    pub fn right(&self) -> i32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }
    pub fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }
    pub fn contains(&self, p: (i32, i32)) -> bool {
        p.0 >= self.x && p.1 >= self.y && p.0 < self.right() && p.1 < self.bottom()
    }
    pub fn intersect(&self, o: &Rect) -> Rect {
        let (x, y) = (self.x.max(o.x), self.y.max(o.y));
        let (r, b) = (self.right().min(o.right()), self.bottom().min(o.bottom()));
        Rect::new(x, y, (r - x).max(0), (b - y).max(0))
    }
    pub fn union(&self, o: &Rect) -> Rect {
        if self.is_empty() {
            return *o;
        }
        if o.is_empty() {
            return *self;
        }
        let (x, y) = (self.x.min(o.x), self.y.min(o.y));
        Rect::new(x, y, self.right().max(o.right()) - x, self.bottom().max(o.bottom()) - y)
    }
    pub fn inflate(&self, d: i32) -> Rect {
        Rect::new(self.x - d, self.y - d, self.w + 2 * d, self.h + 2 * d)
    }
    pub fn offset(&self, dx: i32, dy: i32) -> Rect {
        Rect::new(self.x + dx, self.y + dy, self.w, self.h)
    }
}
impl From<RECT> for Rect {
    fn from(r: RECT) -> Self {
        Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top)
    }
}
impl From<Rect> for RECT {
    fn from(r: Rect) -> Self {
        RECT { left: r.x, top: r.y, right: r.right(), bottom: r.bottom() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rect_math_with_negative_origins() {
        let a = Rect::from_points((-5, 3), (-1, 1));
        assert_eq!(a, Rect::new(-5, 1, 5, 3));
        assert!(a.contains((-5, 1)) && !a.contains((0, 1)));
        assert!(a.intersect(&Rect::new(0, 0, 4, 4)).is_empty());
        assert_eq!(a.union(&Rect::new(0, 0, 4, 4)), Rect::new(-5, 0, 9, 4));
    }
    #[test]
    fn lparam_sign_extends() {
        let l = LPARAM((((-7i16) as u16 as isize) << 16) | ((-1920i16) as u16 as isize));
        assert_eq!(lparam_point(l), (-1920, -7));
    }
}
