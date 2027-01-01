//! Clipboard engine.
//!
//! Rules this module enforces:
//! * All data is rendered and copied into movable global memory *before* the clipboard is opened.
//! * `OpenClipboard` is only reachable through [`ClipboardGuard`], whose `Drop` closes it.
//! * Memory is owned by [`GlobalBuf`] until `SetClipboardData` succeeds, and by Windows afterwards.
//! * No delayed rendering, so nothing depends on Clippa staying alive.
//! * Retries are bounded, and stop the moment anyone else changes the clipboard.
//! * `EmptyClipboard` synchronously notifies the previous owner. Measured on Windows 11: a hung
//!   owner blocks the caller for 5 s *while it holds the system-wide lock*. So the owner is probed
//!   before opening, and an automatic copy never proceeds against an unresponsive one.
//! * The write runs in a helper process. Should it stall anyway, it can be killed, which makes
//!   Windows release the lock; a thread in the capture process could not be.
use crate::codec;
use crate::image::Image;
use crate::win::{self, Child, Handle, now_us};
use std::marker::PhantomData;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use windows::Win32::Foundation::*;
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

pub const CF_UNICODETEXT: u32 = 13;
pub const CF_DIB: u32 = 8;
pub const CF_DIBV5: u32 = 17;
pub const PNG_FORMAT: &str = "PNG";

/// Proof that this thread has the clipboard open. Not `Send`: the opening thread must close it.
pub struct ClipboardGuard(PhantomData<*const ()>);
impl ClipboardGuard {
    pub fn try_open(owner: HWND) -> Result<ClipboardGuard> {
        // SAFETY: owner is a live window of this thread; the guard closes on every path.
        unsafe { OpenClipboard(Some(owner))? };
        OPEN_SINCE.store(now_us(), Ordering::Release);
        Ok(ClipboardGuard(PhantomData))
    }
    pub fn empty(&self) -> Result<()> {
        // SAFETY: the clipboard is open by construction.
        unsafe { EmptyClipboard() }
    }
}
impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        // SAFETY: paired with the successful OpenClipboard in try_open.
        unsafe { _ = CloseClipboard() };
        OPEN_SINCE.store(0, Ordering::Release);
    }
}

/// Movable global memory that Clippa still owns.
pub struct GlobalBuf(HGLOBAL);
impl GlobalBuf {
    pub fn new(data: &[u8]) -> Result<GlobalBuf> {
        // SAFETY: the block is at least data.len() bytes and is locked for the copy only.
        unsafe {
            let b = GlobalBuf(GlobalAlloc(GMEM_MOVEABLE, data.len().max(1))?);
            let p = GlobalLock(b.0) as *mut u8;
            if p.is_null() {
                return Err(Error::from_thread());
            }
            std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
            _ = GlobalUnlock(b.0);
            Ok(b)
        }
    }
    /// Hands the block to Windows. On failure it is still ours and is freed by `Drop`.
    fn transfer(self, _open: &ClipboardGuard, format: u32) -> Result<()> {
        // SAFETY: after success the system owns the block, so our destructor must not run.
        unsafe { SetClipboardData(format, Some(HANDLE(self.0.0)))? };
        std::mem::forget(self);
        Ok(())
    }
}
impl Drop for GlobalBuf {
    fn drop(&mut self) {
        // SAFETY: only reached while we still own the block.
        unsafe { _ = GlobalFree(Some(self.0)) }
    }
}

#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Pending = 0,
    Ok = 1,
    /// Another application kept the clipboard open for the whole retry window.
    Busy = 2,
    /// Something newer was copied first. Overwriting it automatically would lose the user's data.
    Superseded = 3,
    Failed = 4,
    /// The helper stopped responding and was terminated, releasing the clipboard.
    TimedOut = 5,
    /// The application that owns the current contents is not responding. Replacing them would
    /// freeze the clipboard for every application for about 5 s, so only the user may ask for it.
    OwnerHung = 6,
}
impl Status {
    fn from_u32(v: u32) -> Status {
        match v {
            1 => Status::Ok,
            2 => Status::Busy,
            3 => Status::Superseded,
            4 => Status::Failed,
            5 => Status::TimedOut,
            6 => Status::OwnerHung,
            _ => Status::Pending,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Report {
    pub status: Status,
    pub attempts: u32,
    /// Process that blocked us, when Windows can name it.
    pub holder: Option<String>,
    pub held_us: u32,
    pub total_us: u64,
    pub hresult: u32,
}

/// How long automatic retries may run before the user is offered a manual one.
pub const RETRY_WINDOW_MS: u32 = 1500;
#[derive(Clone, Copy, Debug)]
pub struct Retry {
    pub window_ms: u32,
    /// Write even if the current owner is hung. Only set when the user presses Retry.
    pub force: bool,
}
pub const AUTO: Retry = Retry {
    window_ms: RETRY_WINDOW_MS,
    force: false,
};
pub const FORCED: Retry = Retry {
    window_ms: RETRY_WINDOW_MS,
    force: true,
};
/// Extra time the helper gets for process start and the write itself before it is killed.
const HELPER_GRACE_MS: u32 = 2500;
/// Added when the user explicitly asks to write past a hung owner (Windows waits 5 s for it).
const FORCE_GRACE_MS: u32 = 6000;
/// How long the previous owner may take to answer a no-op message. Healthy ones take microseconds.
const OWNER_PROBE_MS: u32 = 60;

/// Returns the owner's process id if it does not answer messages. Called without the lock held.
fn unresponsive_owner() -> Option<u32> {
    // SAFETY: WM_NULL has no effect on the receiver; the timeout bounds the call.
    unsafe {
        let owner = GetClipboardOwner().ok()?;
        SetLastError(WIN32_ERROR(0));
        let ok = SendMessageTimeoutW(
            owner,
            WM_NULL,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            OWNER_PROBE_MS,
            None,
        );
        // Elevated owners refuse the probe and vanished ones have no window: neither blocks us.
        if ok.0 != 0
            || matches!(
                GetLastError(),
                ERROR_ACCESS_DENIED | ERROR_INVALID_WINDOW_HANDLE
            )
        {
            return None;
        }
        Some(win::window_pid(owner))
    }
}

pub fn sequence() -> u32 {
    // SAFETY: no preconditions.
    unsafe { GetClipboardSequenceNumber() }
}

/// Process that currently has the clipboard open.
pub fn holder() -> Option<(u32, String)> {
    // SAFETY: the window may die at any moment; window_pid copes.
    let hwnd = unsafe { GetOpenClipboardWindow() }.ok()?;
    let pid = win::window_pid(hwnd);
    Some((
        pid,
        win::process_name(pid).unwrap_or_else(|| format!("process {pid}")),
    ))
}

pub fn format_id(name: &str) -> u32 {
    let n = win::wide(name);
    // SAFETY: NUL-terminated.
    unsafe { RegisterClipboardFormatW(PCWSTR(n.as_ptr())) }
}

struct Written {
    status: Status,
    attempts: u32,
    holder_pid: u32,
    held_us: u32,
    hresult: u32,
}

/// Opens with bounded backoff, verifies nobody copied something newer, then replaces the contents.
fn publish(
    owner: HWND,
    bufs: Vec<(u32, GlobalBuf)>,
    baseline: u32,
    window_ms: u32,
    force: bool,
) -> Written {
    let start = now_us();
    let mut out = Written {
        status: Status::Busy,
        attempts: 0,
        holder_pid: 0,
        held_us: 0,
        hresult: 0,
    };
    let mut delay = 2u64;
    let mut bufs = Some(bufs);
    loop {
        if sequence() != baseline {
            out.status = Status::Superseded;
            return out;
        }
        out.attempts += 1;
        let hung = if force { None } else { unresponsive_owner() };
        if let Some(pid) = hung {
            out.status = Status::OwnerHung;
            out.holder_pid = pid;
        } else {
            out.status = Status::Busy;
        }
        if hung.is_none() {
            match ClipboardGuard::try_open(owner) {
                Ok(guard) => {
                    let t = now_us();
                    // Re-check now that nobody else can write.
                    if sequence() != baseline {
                        out.status = Status::Superseded;
                        return out;
                    }
                    let r = guard.empty().and_then(|_| {
                        let mut any = false;
                        let mut err = None;
                        for (f, b) in bufs.take().into_iter().flatten() {
                            match b.transfer(&guard, f) {
                                Ok(()) => any = true,
                                Err(e) => err = Some(e),
                            }
                        }
                        if any {
                            Ok(())
                        } else {
                            Err(err.unwrap_or_else(|| E_FAIL.into()))
                        }
                    });
                    drop(guard);
                    out.held_us = (now_us() - t) as u32;
                    out.status = match r {
                        Ok(()) => Status::Ok,
                        Err(e) => {
                            out.hresult = e.code().0 as u32;
                            Status::Failed
                        }
                    };
                    return out;
                }
                Err(e) => {
                    out.hresult = e.code().0 as u32;
                    if let Some((pid, _)) = holder() {
                        out.holder_pid = pid;
                    }
                }
            }
        }
        if now_us() - start + delay * 1000 > window_ms as u64 * 1000 {
            return out;
        }
        std::thread::sleep(Duration::from_millis(delay));
        delay = (delay * 2).min(100);
    }
}

// ---- Shared-memory hand-off to the helper process ----

const MAGIC: u32 = 0x4150_4c43; // "CLPA"
const MAX_ITEMS: usize = 6;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Item {
    format: u32,
    _pad: u32,
    offset: u64,
    len: u64,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Header {
    magic: u32,
    size: u32,
    baseline: u32,
    window_ms: u32,
    force: u32,
    count: u32,
    status: u32,
    attempts: u32,
    holder_pid: u32,
    held_us: u32,
    hresult: u32,
    total: u64,
    items: [Item; MAX_ITEMS],
}

struct View(MEMORY_MAPPED_VIEW_ADDRESS);
impl View {
    fn map(h: HANDLE) -> Result<View> {
        // SAFETY: maps the entire section read/write.
        let v = unsafe { MapViewOfFile(h, FILE_MAP_ALL_ACCESS, 0, 0, 0) };
        if v.Value.is_null() {
            Err(Error::from_thread())
        } else {
            Ok(View(v))
        }
    }
    fn base(&self) -> *mut u8 {
        self.0.Value as *mut u8
    }
}
impl Drop for View {
    fn drop(&mut self) {
        // SAFETY: mapped in `map`, unmapped once.
        unsafe { _ = UnmapViewOfFile(self.0) }
    }
}

/// One clipboard format whose bytes are produced directly into shared memory.
pub struct Entry<'a> {
    pub format: u32,
    pub len: usize,
    pub write: Box<dyn FnOnce(&mut [u8]) + 'a>,
}
impl<'a> Entry<'a> {
    pub fn bytes(format: u32, data: impl AsRef<[u8]> + 'a) -> Entry<'a> {
        Entry {
            format,
            len: data.as_ref().len(),
            write: Box::new(move |d| d.copy_from_slice(data.as_ref())),
        }
    }
}

/// Writes `entries` through the helper. `baseline` is the clipboard sequence number at the moment
/// the user asked for the copy. Never blocks longer than the retry window plus a fixed grace.
pub fn write_isolated(
    exe: &str,
    entries: Vec<Entry>,
    baseline: u32,
    retry: Retry,
    desktop: Option<&str>,
) -> Report {
    let t0 = now_us();
    let mut rep = Report {
        status: Status::Failed,
        attempts: 0,
        holder: None,
        held_us: 0,
        total_us: 0,
        hresult: 0,
    };
    match start_helper(exe, entries, baseline, retry, desktop) {
        Ok((child, view, _section)) => {
            let done = child.wait(
                retry.window_ms + HELPER_GRACE_MS + if retry.force { FORCE_GRACE_MS } else { 0 },
            );
            if done.is_none() {
                // Identify who stalled us before the kill releases the lock.
                // SAFETY: any return value is acceptable; the process name lookup tolerates stale handles.
                let owner = unsafe { GetClipboardOwner() }
                    .map(win::window_pid)
                    .unwrap_or(0);
                child.kill();
                rep.status = Status::TimedOut;
                rep.holder = win::process_name(owner);
            } else {
                // SAFETY: the helper has exited, so this process is the only user of the mapping.
                let h = unsafe { (view.base() as *const Header).read() };
                rep.status = match Status::from_u32(h.status) {
                    Status::Pending => Status::Failed,
                    s => s,
                };
                rep.attempts = h.attempts;
                rep.held_us = h.held_us;
                rep.hresult = h.hresult;
                if h.holder_pid != 0 {
                    rep.holder = win::process_name(h.holder_pid);
                }
            }
        }
        Err(e) => rep.hresult = e.code().0 as u32,
    }
    rep.total_us = now_us() - t0;
    rep
}

fn start_helper(
    exe: &str,
    entries: Vec<Entry>,
    baseline: u32,
    retry: Retry,
    desktop: Option<&str>,
) -> Result<(Child, View, Handle)> {
    assert!(entries.len() <= MAX_ITEMS);
    let align = |n: usize| n.next_multiple_of(64);
    let total = entries
        .iter()
        .fold(align(size_of::<Header>()), |a, e| a + align(e.len));
    // SAFETY: the section is pagefile-backed and unnamed, so only the inheriting child can see it.
    unsafe {
        let sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            bInheritHandle: true.into(),
            ..Default::default()
        };
        let section = Handle(CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            Some(&sa),
            PAGE_READWRITE,
            (total as u64 >> 32) as u32,
            total as u32,
            None,
        )?);
        let view = View::map(section.0)?;
        let mut h = Header {
            magic: MAGIC,
            size: size_of::<Header>() as u32,
            baseline,
            window_ms: retry.window_ms,
            force: retry.force as u32,
            count: entries.len() as u32,
            total: total as u64,
            ..Default::default()
        };
        let mut off = align(size_of::<Header>());
        for (i, e) in entries.into_iter().enumerate() {
            h.items[i] = Item {
                format: e.format,
                _pad: 0,
                offset: off as u64,
                len: e.len as u64,
            };
            (e.write)(std::slice::from_raw_parts_mut(view.base().add(off), e.len));
            off += align(e.len);
        }
        (view.base() as *mut Header).write(h);
        let child = win::spawn(
            exe,
            &format!("--clipboard-helper {}", section.0.0 as usize),
            &[section.0],
            desktop,
        )?;
        Ok((child, view, section))
    }
}

/// Microsecond timestamp at which the clipboard was opened, or 0 while it is closed.
static OPEN_SINCE: AtomicU64 = AtomicU64::new(0);
/// Hard cap on holding the lock. A 4K screenshot needs about 15 ms.
const MAX_HOLD_MS: u64 = 750;

/// An owner can answer the probe and still hang inside its WM_DESTROYCLIPBOARD handler. Only the
/// opening thread may close the clipboard, so the way out is to end this process.
fn start_watchdog(header: usize) {
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_millis(50));
            let t = OPEN_SINCE.load(Ordering::Acquire);
            if t != 0 && now_us().saturating_sub(t) > MAX_HOLD_MS * 1000 {
                // SAFETY: the mapping lives until process exit, and the main thread is blocked
                // in user32, so nothing else writes the header.
                unsafe {
                    let hp = header as *mut Header;
                    let owner = GetClipboardOwner().map(win::window_pid).unwrap_or(0);
                    (*hp).holder_pid = owner;
                    (*hp).status = Status::TimedOut as u32;
                    _ = TerminateProcess(GetCurrentProcess(), 8);
                }
            }
        }
    });
}

/// Entry point of the helper process.
pub fn helper_main(arg: &str) -> i32 {
    let Ok(raw) = arg.parse::<usize>() else {
        return 2;
    };
    let section = Handle(HANDLE(raw as *mut _));
    let Ok(view) = View::map(section.0) else {
        return 3;
    };
    // SAFETY: the parent wrote a complete header before creating us and does not touch the
    // section until we exit. Offsets are bounds-checked before use.
    unsafe {
        let hp = view.base() as *mut Header;
        let h = hp.read();
        if h.magic != MAGIC
            || h.size as usize != size_of::<Header>()
            || h.count as usize > MAX_ITEMS
        {
            return 4;
        }
        let mut bufs = Vec::new();
        for it in &h.items[..h.count as usize] {
            if it.offset.checked_add(it.len).is_none_or(|e| e > h.total) {
                return 5;
            }
            let src =
                std::slice::from_raw_parts(view.base().add(it.offset as usize), it.len as usize);
            match GlobalBuf::new(src) {
                Ok(b) => bufs.push((it.format, b)),
                Err(e) => {
                    (*hp).status = Status::Failed as u32;
                    (*hp).hresult = e.code().0 as u32;
                    return 6;
                }
            }
        }
        // A real window must own the clipboard: with a null owner, SetClipboardData fails after
        // EmptyClipboard. It disappears with this process, leaving no owner to hang others.
        let owner = match CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            None,
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(win::hinst()),
            None,
        ) {
            Ok(w) => w,
            Err(e) => {
                (*hp).status = Status::Failed as u32;
                (*hp).hresult = e.code().0 as u32;
                return 7;
            }
        };
        if h.force == 0 {
            start_watchdog(hp as usize);
        }
        let w = publish(owner, bufs, h.baseline, h.window_ms, h.force != 0);
        _ = DestroyWindow(owner);
        (*hp).attempts = w.attempts;
        (*hp).holder_pid = w.holder_pid;
        (*hp).held_us = w.held_us;
        (*hp).hresult = w.hresult;
        (*hp).status = w.status as u32;
        (w.status != Status::Ok) as i32
    }
}

// ---- Payloads ----

pub const DIBV5_HEADER: usize = 124;

/// Serialises a bottom-up 32-bit CF_DIBV5. Windows derives CF_DIB and CF_BITMAP from it.
pub fn write_dibv5(img: &Image, opaque: bool, out: &mut [u8]) {
    let (head, body) = out.split_at_mut(DIBV5_HEADER);
    head.fill(0);
    let mut put = |o: usize, v: u32| head[o..o + 4].copy_from_slice(&v.to_le_bytes());
    put(0, DIBV5_HEADER as u32);
    put(4, img.w);
    put(8, img.h);
    put(12, 1 | (32 << 16));
    // BI_RGB for opaque images avoids consumers that misplace pixels after BI_BITFIELDS headers.
    put(16, if opaque { 0 } else { 3 });
    put(20, (img.stride() * img.h as usize) as u32);
    put(24, 3780);
    put(28, 3780);
    if !opaque {
        put(40, 0x00ff_0000);
        put(44, 0x0000_ff00);
        put(48, 0x0000_00ff);
        put(52, 0xff00_0000);
    }
    put(56, 0x7352_4742); // LCS_sRGB
    put(108, 4); // LCS_GM_IMAGES
    for (d, s) in body
        .chunks_exact_mut(img.stride())
        .zip(img.px.chunks_exact(img.stride()).rev())
    {
        d.copy_from_slice(s);
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Privacy {
    pub exclude_history: bool,
    pub exclude_cloud: bool,
}

pub struct CopyTiming {
    pub encode_us: u64,
}

pub fn copy_image_with(
    exe: &str,
    img: &Image,
    baseline: u32,
    privacy: Privacy,
    retry: Retry,
    desktop: Option<&str>,
) -> (Report, CopyTiming) {
    let t = now_us();
    let opaque = img.is_opaque();
    let png = codec::encode_png(img, true);
    let timing = CopyTiming {
        encode_us: now_us() - t,
    };
    let mut e = vec![];
    if let Ok(png) = &png {
        e.push(Entry::bytes(format_id(PNG_FORMAT), png));
    }
    e.push(Entry {
        format: CF_DIBV5,
        len: DIBV5_HEADER + img.px.len(),
        write: Box::new(move |d| write_dibv5(img, opaque, d)),
    });
    push_privacy(&mut e, privacy);
    (write_isolated(exe, e, baseline, retry, desktop), timing)
}

fn push_privacy(e: &mut Vec<Entry>, p: Privacy) {
    // Documented opt-out formats: a DWORD of zero means "no".
    if p.exclude_history {
        e.push(Entry::bytes(
            format_id("CanIncludeInClipboardHistory"),
            [0u8; 4],
        ));
    }
    if p.exclude_cloud {
        e.push(Entry::bytes(
            format_id("CanUploadToCloudClipboard"),
            [0u8; 4],
        ));
    }
}

pub fn copy_image(img: &Image, baseline: u32, privacy: Privacy, retry: Retry) -> Report {
    copy_image_with(&win::exe_path(), img, baseline, privacy, retry, None).0
}

pub fn text_bytes(s: &str) -> Vec<u8> {
    win::wide(s).iter().flat_map(|c| c.to_le_bytes()).collect()
}

pub fn copy_text(s: &str, baseline: u32, privacy: Privacy) -> Report {
    let mut e = vec![Entry::bytes(CF_UNICODETEXT, text_bytes(s))];
    push_privacy(&mut e, privacy);
    write_isolated(&win::exe_path(), e, baseline, AUTO, None)
}

/// Reads one format. Only used for text fields the user pastes into, and by the test harness.
pub fn read_format(owner: HWND, format: u32) -> Option<Vec<u8>> {
    let _g = (0..20).find_map(|i| {
        ClipboardGuard::try_open(owner).ok().or_else(|| {
            std::thread::sleep(Duration::from_millis(1 + i));
            None
        })
    })?;
    // SAFETY: the handle belongs to the clipboard and stays valid while the guard is alive.
    unsafe {
        let h = HGLOBAL(GetClipboardData(format).ok()?.0);
        let n = GlobalSize(h);
        let p = GlobalLock(h) as *const u8;
        if p.is_null() {
            return None;
        }
        let v = std::slice::from_raw_parts(p, n).to_vec();
        _ = GlobalUnlock(h);
        Some(v)
    }
}

pub fn read_text(owner: HWND) -> Option<String> {
    let b = read_format(owner, CF_UNICODETEXT)?;
    let w: Vec<u16> = b
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    Some(win::from_wide(&w))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dibv5_layout() {
        let img = crate::image::tests::noise(3, 2, 1);
        let mut b = vec![0xAA; DIBV5_HEADER + img.px.len()];
        write_dibv5(&img, true, &mut b);
        assert_eq!(&b[..4], &124u32.to_le_bytes());
        assert_eq!(&b[14..16], &32u16.to_le_bytes());
        // Bottom-up: the last source row comes first.
        assert_eq!(&b[124..136], &img.px[12..24]);
        assert!(b[60..108].iter().all(|&x| x == 0));
    }
    #[test]
    fn text_is_nul_terminated_utf16() {
        assert_eq!(text_bytes("é"), [0xe9, 0, 0, 0]);
    }
}
