//! The always-on part: tray icon, shortcuts, and starting short-lived worker processes.
//! Nothing here loads Direct2D, COM or the GPU driver, and nothing polls.
use crate::config::{self, Config, Hotkey, MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_WIN, Value};
use crate::win::{self, Child, Handle, now_us};
use crate::worker::{EXIT_BUSY, EXIT_CANCELLED, EXIT_OK};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use windows::Win32::Foundation::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

const WM_TRAY: u32 = WM_APP + 1;
pub const WM_RELOAD: u32 = WM_APP + 2;
/// wparam 1 releases all shortcuts while the settings window records one; 0 restores them.
pub const WM_SUSPEND: u32 = WM_APP + 3;
pub const WM_OPEN_SETTINGS: u32 = WM_APP + 4;
/// Answers with a bit mask of shortcuts that could not be registered.
pub const WM_QUERY_FAILED: u32 = WM_APP + 5;
pub const WM_QUIT_APP: u32 = WM_APP + 6;

/// Shortcut slots in registration order, with the worker arguments they start.
pub const SLOTS: [(&str, &str); 11] = [
    ("Region", "--capture region"),
    ("Region (second shortcut)", "--capture region"),
    ("Active window", "--capture active"),
    ("Full screen", "--capture fullscreen"),
    ("Repeat last region", "--capture repeat"),
    ("Choose a window", "--capture window"),
    ("Choose a screen", "--capture monitor"),
    ("All screens", "--capture all"),
    ("Freeform", "--capture freeform"),
    ("Delayed region", "--capture region --delay"),
    ("Copy text from screen", "--capture region --ocr"),
];
pub fn slot_keys(c: &Config) -> [Hotkey; 11] {
    [
        c.key_region,
        c.key_region_alt,
        c.key_active_window,
        c.key_fullscreen,
        c.key_repeat,
        c.key_window,
        c.key_monitor,
        c.key_all,
        c.key_freeform,
        c.key_delayed,
        c.key_ocr,
    ]
}
/// Unassigned virtual key used to turn a hooked shortcut into a normal WM_HOTKEY, which also gives
/// this process the right to hand the foreground to the overlay.
const RELAY_VK: u16 = 0xE8;
const RELAY_BASE: i32 = 100;

pub fn class_name() -> Vec<u16> {
    win::wide(format!("ClippaResident-{}", config::instance_key()))
}
pub fn find() -> Option<HWND> {
    // SAFETY: NUL-terminated class name.
    unsafe { FindWindowW(PCWSTR(class_name().as_ptr()), None).ok().filter(|h| !h.is_invalid()) }
}

struct Resident {
    hwnd: HWND,
    cfg: Config,
    paused: bool,
    suspended: bool,
    failed: u32,
    hook: Option<HHOOK>,
    children: Vec<Child>,
    icon: HICON,
}

// The low-level hook callback has no context argument.
static HOOK_KEY: AtomicU32 = AtomicU32::new(0);
static HOOK_DOWN: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn hook_proc(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: for code >= 0, l points to a KBDLLHOOKSTRUCT. The work done here takes microseconds.
    unsafe {
        if code >= 0 {
            let k = &*(l.0 as *const KBDLLHOOKSTRUCT);
            let want = HOOK_KEY.load(Ordering::Relaxed);
            let (vk, mods) = (want & 0xffff, (want >> 16) as u8);
            if k.vkCode == vk && vk != 0 && !k.flags.contains(LLKHF_INJECTED) {
                if matches!(w.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN) {
                    if async_mods() == mods {
                        if !HOOK_DOWN.swap(true, Ordering::Relaxed) {
                            tap(RELAY_VK);
                        }
                        return LRESULT(1);
                    }
                } else if HOOK_DOWN.swap(false, Ordering::Relaxed) {
                    return LRESULT(1);
                }
            }
        }
        CallNextHookEx(None, code, w, l)
    }
}
fn async_mods() -> u8 {
    // SAFETY: no preconditions.
    let d = |k: VIRTUAL_KEY| unsafe { GetAsyncKeyState(k.0 as i32) } < 0;
    (if d(VK_MENU) { MOD_ALT } else { 0 })
        | (if d(VK_CONTROL) { MOD_CTRL } else { 0 })
        | (if d(VK_SHIFT) { MOD_SHIFT } else { 0 })
        | (if d(VK_LWIN) || d(VK_RWIN) { MOD_WIN } else { 0 })
}
fn tap(vk: u16) {
    let k = |f| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), dwFlags: f, ..Default::default() } },
    };
    // SAFETY: two complete INPUT structures.
    unsafe { SendInput(&[k(KEYBD_EVENT_FLAGS(0)), k(KEYEVENTF_KEYUP)], size_of::<INPUT>() as i32) };
}
fn register(h: HWND, id: i32, k: Hotkey) -> bool {
    // Our modifier bits equal the Win32 MOD_* values.
    // SAFETY: registers on our own window.
    unsafe { RegisterHotKey(Some(h), id, HOT_KEY_MODIFIERS(k.mods as u32) | MOD_NOREPEAT, k.vk as u32).is_ok() }
}
/// Can this shortcut be registered right now? Used by the settings window.
pub fn is_free(h: HWND, k: Hotkey) -> bool {
    let ok = register(h, 900, k);
    // SAFETY: removes only the probe registration.
    unsafe { _ = UnregisterHotKey(Some(h), 900) };
    ok
}

impl Resident {
    fn keys_off(&mut self) {
        // SAFETY: unregistering an unused id is harmless; the hook handle is ours.
        unsafe {
            for i in 0..SLOTS.len() as i32 {
                _ = UnregisterHotKey(Some(self.hwnd), i);
                _ = UnregisterHotKey(Some(self.hwnd), RELAY_BASE + i);
            }
            if let Some(h) = self.hook.take() {
                _ = UnhookWindowsHookEx(h);
            }
        }
        HOOK_KEY.store(0, Ordering::Relaxed);
    }
    fn keys_on(&mut self) {
        self.keys_off();
        self.failed = 0;
        if self.paused || self.suspended {
            return;
        }
        for (i, k) in slot_keys(&self.cfg).into_iter().enumerate().filter(|x| !x.1.is_none()) {
            if register(self.hwnd, i as i32, k) {
                continue;
            }
            // Opt-in only: intercept the first reserved shortcut instead of giving up on it.
            if self.cfg.override_reserved
                && self.hook.is_none()
                && register(self.hwnd, RELAY_BASE + i as i32, Hotkey::new(k.mods, RELAY_VK))
            {
                HOOK_KEY.store((k.mods as u32) << 16 | k.vk as u32, Ordering::Relaxed);
                // SAFETY: the callback lives in this executable for the life of the process.
                self.hook = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), Some(win::hinst()), 0).ok() };
                if self.hook.is_some() {
                    continue;
                }
            }
            self.failed |= 1 << i;
        }
        config::log(
            &self.cfg,
            &format!("shortcuts registered, failed mask {:#b}, hook {}", self.failed, self.hook.is_some()),
        );
    }
    fn nid(&self) -> NOTIFYICONDATAW {
        let mut n = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP,
            uCallbackMessage: WM_TRAY,
            hIcon: self.icon,
            ..Default::default()
        };
        let tip = if self.paused { "Clippa (shortcuts paused)" } else { "Clippa" };
        copy_wide(&mut n.szTip, tip);
        n.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        n
    }
    fn tray(&self) {
        let n = self.nid();
        // SAFETY: fully initialised structure. Modify first, add if the icon is gone.
        unsafe {
            if !Shell_NotifyIconW(NIM_MODIFY, &n).as_bool() {
                _ = Shell_NotifyIconW(NIM_ADD, &n);
                _ = Shell_NotifyIconW(NIM_SETVERSION, &n);
            }
        }
    }
    fn balloon(&self, title: &str, text: &str) {
        let mut n = self.nid();
        n.uFlags |= NIF_INFO;
        n.dwInfoFlags = NIIF_WARNING | NIIF_NOSOUND;
        copy_wide(&mut n.szInfoTitle, title);
        copy_wide(&mut n.szInfo, text);
        // SAFETY: as above.
        unsafe { _ = Shell_NotifyIconW(NIM_MODIFY, &n) };
    }
    fn start(&mut self, args: &str) {
        let mut a = args.to_string();
        if a.ends_with("--delay") {
            a += &format!(" {}", self.cfg.delay_seconds);
        }
        if a.starts_with("--capture") {
            a += &format!(" --t0 {}", now_us());
        }
        match win::spawn_self(&a) {
            Ok(c) => {
                // SAFETY: passes on the foreground right we got from the shortcut or click.
                unsafe { _ = AllowSetForegroundWindow(c.pid) };
                self.children.push(c);
            }
            Err(e) => self.balloon("Clippa could not start a capture", &e.message()),
        }
    }
    /// Called when a worker's process handle becomes signalled.
    fn reap(&mut self, i: usize) {
        let c = self.children.swap_remove(i);
        let code = c.wait(0).unwrap_or(0) as i32;
        if ![EXIT_OK, EXIT_CANCELLED, EXIT_BUSY, 1].contains(&code) {
            config::log(&self.cfg, &format!("worker {} ended with code {code:#x}", c.pid));
            self.balloon(
                "A capture ended unexpectedly",
                "Nothing else is affected. You can take another screenshot right away.",
            );
        }
    }
    fn menu(&mut self) {
        let k = |h: Hotkey, s: &str| win::wide(if h.is_none() { s.to_string() } else { format!("{s}\t{}", h.show()) });
        let c = &self.cfg;
        let region = if self.failed & 1 == 0 && !c.key_region.is_none() { c.key_region } else { c.key_region_alt };
        let delay = format!("Region in {} seconds", c.delay_seconds);
        let items: Vec<(usize, Vec<u16>)> = vec![
            (1, k(region, "Capture region")),
            (2, k(c.key_window, "Capture window")),
            (3, k(c.key_fullscreen, "Capture full screen")),
            (4, k(c.key_all, "Capture all screens")),
            (5, k(c.key_freeform, "Capture freeform")),
            (6, k(c.key_repeat, "Repeat last region")),
            (7, k(c.key_delayed, &delay)),
            (8, k(c.key_ocr, "Copy text from screen")),
            (0, vec![]),
            (9, win::wide("Open image…")),
            (10, win::wide("History")),
            (0, vec![]),
            (11, win::wide("Pause shortcuts")),
            (12, win::wide("Settings")),
            (13, win::wide("Restart")),
            (14, win::wide("Exit")),
        ];
        let p = crate::capture::cursor_pos();
        // SAFETY: menu strings outlive the menu; foreground plus the trailing null message is the
        // documented way to make tray menus close correctly.
        let cmd = unsafe {
            let Ok(m) = CreatePopupMenu() else { return };
            for (i, s) in &items {
                if *i == 0 {
                    _ = AppendMenuW(m, MF_SEPARATOR, 0, None);
                } else {
                    let f = if *i == 11 && self.paused { MF_CHECKED } else { MENU_ITEM_FLAGS(0) };
                    _ = AppendMenuW(m, MF_STRING | f, *i, PCWSTR(s.as_ptr()));
                }
            }
            _ = SetMenuDefaultItem(m, 1, 0);
            _ = SetForegroundWindow(self.hwnd);
            let c =
                TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, p.0, p.1, None, self.hwnd, None);
            _ = PostMessageW(Some(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            _ = DestroyMenu(m);
            c.0
        };
        match cmd {
            1 => self.start(SLOTS[0].1),
            2 => self.start(SLOTS[5].1),
            3 => self.start(SLOTS[3].1),
            4 => self.start(SLOTS[7].1),
            5 => self.start(SLOTS[8].1),
            6 => self.start(SLOTS[4].1),
            7 => self.start(SLOTS[9].1),
            8 => self.start(SLOTS[10].1),
            9 => self.start("--open"),
            10 => self.start("--history"),
            11 => {
                self.paused = !self.paused;
                self.keys_on();
                self.tray();
            }
            12 => self.start("--settings"),
            13 => {
                RESTART.store(true, Ordering::Relaxed);
                self.quit();
            }
            14 => self.quit(),
            _ => {}
        }
    }
    fn quit(&mut self) {
        self.keys_off();
        // SAFETY: removes our icon, then ends our loop.
        unsafe {
            _ = Shell_NotifyIconW(NIM_DELETE, &self.nid());
            PostQuitMessage(0);
        }
    }
}
static RESTART: AtomicBool = AtomicBool::new(false);

fn copy_wide(dst: &mut [u16], s: &str) {
    let n = dst.len() - 1;
    let mut w: Vec<u16> = s.encode_utf16().take(n).collect();
    w.push(0);
    dst[..w.len()].copy_from_slice(&w);
}

unsafe extern "system" fn proc_(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: state is attached for the whole loop. The tray menu pumps messages while `menu` holds
    // a reference, so nested messages that touch the state are postponed until it closes.
    unsafe {
        // The menu loop runs inside `menu(&mut self)`. Until it returns, no second reference to the
        // state may be created: state changes are re-posted, everything else gets default handling.
        if IN_MENU.load(Ordering::Relaxed) {
            let ours =
                matches!(m, WM_HOTKEY | WM_TRAY | WM_RELOAD | WM_SUSPEND | WM_OPEN_SETTINGS | WM_QUIT_APP | WM_CLOSE);
            if ours || m == TASKBAR_CREATED.load(Ordering::Relaxed) {
                _ = EndMenu();
                _ = PostMessageW(Some(h), m, w, l);
                return LRESULT(0);
            }
            return DefWindowProcW(h, m, w, l);
        }
        let Some(r) = win::window_state::<Resident>(h) else { return DefWindowProcW(h, m, w, l) };
        match m {
            WM_HOTKEY => {
                let i = w.0 as i32;
                let i = if i >= RELAY_BASE { i - RELAY_BASE } else { i } as usize;
                if let Some(s) = SLOTS.get(i) {
                    r.start(s.1);
                }
            }
            WM_TRAY => match (l.0 & 0xffff) as u32 {
                WM_CONTEXTMENU => {
                    IN_MENU.store(true, Ordering::Relaxed);
                    r.menu();
                    IN_MENU.store(false, Ordering::Relaxed);
                }
                x if x == NIN_SELECT || x == NIN_SELECT | NINF_KEY => r.start(SLOTS[0].1),
                _ => {}
            },
            WM_RELOAD => {
                r.cfg = Config::load();
                r.keys_on();
                r.tray();
            }
            WM_SUSPEND => {
                r.suspended = w.0 == 1;
                r.keys_on();
            }
            WM_OPEN_SETTINGS => r.start("--settings"),
            WM_QUERY_FAILED => return LRESULT(r.failed as isize),
            WM_QUIT_APP => r.quit(),
            WM_POWERBROADCAST => {
                if w.0 as u32 == PBT_APMRESUMEAUTOMATIC {
                    // Windows drops low-level hooks that time out, which can happen around sleep.
                    r.keys_on();
                    r.tray();
                }
                return LRESULT(1);
            }
            WM_ENDSESSION if w.0 != 0 => r.quit(),
            WM_CLOSE => r.quit(),
            _ if m == TASKBAR_CREATED.load(Ordering::Relaxed) => r.tray(),
            _ => return DefWindowProcW(h, m, w, l),
        }
        LRESULT(0)
    }
}
static IN_MENU: AtomicBool = AtomicBool::new(false);
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(u32::MAX);

pub fn run(background: bool) -> i32 {
    let first_run = !config::paths().dir.join("clippa.ini").exists();
    let n = win::wide(format!("Local\\Clippa-{}", config::instance_key()));
    // SAFETY: the mutex is held until exit; `r` is boxed and outlives the window and its loop.
    unsafe {
        let mutex = Handle(match CreateMutexW(None, true, PCWSTR(n.as_ptr())) {
            Ok(h) => h,
            Err(_) => return 1,
        });
        // A restart may still be finishing in the old process.
        if GetLastError() == ERROR_ALREADY_EXISTS
            && WaitForSingleObject(mutex.0, if background { 3000 } else { 0 }) == WAIT_TIMEOUT
        {
            if let Some(h) = find().filter(|_| !background) {
                _ = AllowSetForegroundWindow(win::window_pid(h));
                _ = PostMessageW(Some(h), WM_OPEN_SETTINGS, WPARAM(0), LPARAM(0));
            }
            return 0;
        }
        let class = class_name();
        win::register_class(PCWSTR(class.as_ptr()), Some(proc_), IDC_ARROW, Default::default());
        // A hidden top-level window: message-only windows do not receive broadcasts such as
        // TaskbarCreated or power notifications.
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            PCWSTR(class.as_ptr()),
            w!("Clippa"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(win::hinst()),
            None,
        ) else {
            return 1;
        };
        TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Ordering::Relaxed);
        let size = GetSystemMetrics(SM_CXSMICON);
        let icon = LoadImageW(Some(win::hinst()), PCWSTR(1 as _), IMAGE_ICON, size, size, LR_DEFAULTCOLOR)
            .map(|h| HICON(h.0))
            .unwrap_or_default();
        let mut r = Box::new(Resident {
            hwnd,
            cfg: Config::load(),
            paused: false,
            suspended: false,
            failed: 0,
            hook: None,
            children: vec![],
            icon,
        });
        win::attach_state(hwnd, &mut *r);
        r.tray();
        r.keys_on();
        if first_run {
            _ = r.cfg.save();
        }
        if first_run || !background {
            r.start("--settings");
        }
        let mut m = MSG::default();
        'outer: loop {
            let hs: Vec<HANDLE> = r.children.iter().take(60).map(|c| c.process.0).collect();
            let w = MsgWaitForMultipleObjects(Some(&hs), false, INFINITE, QS_ALLINPUT);
            let i = w.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
            if i < hs.len() {
                r.reap(i);
                continue;
            }
            while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                if m.message == WM_QUIT {
                    break 'outer;
                }
                _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        }
        win::detach_state(hwnd);
        _ = DestroyWindow(hwnd);
        _ = DestroyIcon(r.icon);
        _ = ReleaseMutex(mutex.0);
        drop(mutex);
        if RESTART.load(Ordering::Relaxed) {
            _ = win::spawn_self("--background");
        }
    }
    0
}
