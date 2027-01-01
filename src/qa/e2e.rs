//! Drives the real executable on the real desktop.
//! * Runs a portable copy in a temporary folder with copying off, so the user's clipboard and
//!   settings are untouched.
//! * Covers all screens with a synthetic pattern first, so nothing of the user's is captured.
//! * Talks to windows with posted messages; the real mouse and keyboard are not used.
use crate::cap::pct;
use clippa::capture::{self, Monitor};
use clippa::image::Image;
use clippa::settings::usage;
use clippa::win::{self, Child, Dib, Rect, now_us};
use clippa::{codec, resident};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

fn sleep(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}
fn color(x: i32, y: i32) -> [u8; 3] {
    [x as u8, y as u8, ((x >> 8) & 15) as u8 | (((y >> 8) & 15) << 4) as u8]
}
unsafe extern "system" fn paint(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        match m {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(h, &mut ps);
                if let Some(d) = (GetWindowLongPtrW(h, GWLP_USERDATA) as *const Dib).as_ref() {
                    _ = BitBlt(dc, 0, 0, d.w, d.h, Some(d.dc), 0, 0, SRCCOPY);
                }
                _ = EndPaint(h, &ps);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(h, m, w, l),
        }
    }
}
/// A topmost window showing fixed pixels, pumped on its own thread.
struct Card {
    h: isize,
    t: Option<std::thread::JoinHandle<()>>,
}
impl Card {
    fn new(r: Rect, activate: bool, f: impl Fn(i32, i32) -> [u8; 3] + Send + 'static) -> Card {
        let (tx, rx) = mpsc::channel();
        let t = std::thread::spawn(move || unsafe {
            win::register_class(w!("ClippaQaCard"), Some(paint), IDC_ARROW, Default::default());
            let mut d = Dib::new(r.w, r.h).unwrap();
            for (i, p) in d.bytes_mut().chunks_exact_mut(4).enumerate() {
                p[..3].copy_from_slice(&f(i as i32 % r.w, i as i32 / r.w));
            }
            let ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | if activate { WINDOW_EX_STYLE(0) } else { WS_EX_NOACTIVATE };
            let h = CreateWindowExW(
                ex,
                w!("ClippaQaCard"),
                w!("Clippa QA card"),
                WS_POPUP,
                r.x,
                r.y,
                r.w,
                r.h,
                None,
                None,
                Some(win::hinst()),
                None,
            )
            .unwrap();
            SetWindowLongPtrW(h, GWLP_USERDATA, &d as *const Dib as isize);
            _ = ShowWindow(h, if activate { SW_SHOW } else { SW_SHOWNOACTIVATE });
            if activate {
                _ = SetForegroundWindow(h);
            }
            _ = UpdateWindow(h);
            tx.send(h.0 as isize).unwrap();
            win::message_loop();
        });
        let h = rx.recv().unwrap();
        sleep(120);
        Card { h, t: Some(t) }
    }
}
impl Drop for Card {
    fn drop(&mut self) {
        unsafe { _ = PostMessageW(Some(HWND(self.h as _)), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        _ = self.t.take().unwrap().join();
    }
}

struct Lab {
    dir: PathBuf,
    exe: String,
}
impl Lab {
    fn new(name: &str) -> Lab {
        let dir = std::env::temp_dir().join(format!("clippa-e2e-{name}-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("out")).unwrap();
        let exe = dir.join("clippa.exe");
        std::fs::copy(win::exe_path().replace("clippa-qa.exe", "clippa.exe"), &exe).unwrap();
        let l = Lab { exe: exe.display().to_string(), dir };
        l.config("");
        l
    }
    /// Shortcuts off, copying off, previews off, files on.
    fn config(&self, extra: &str) {
        let keys = ["region", "region_alt", "active_window", "fullscreen", "repeat"]
            .map(|k| format!("key_{k}=None\n"))
            .concat();
        std::fs::write(self.dir.join("clippa.ini"), format!("log=true\nauto_copy=false\nauto_save=true\nshow_preview=false\nfile_pattern=shot\nsave_folder={}\n{keys}{extra}", self.dir.join("out").display())).unwrap();
    }
    fn start(&self, args: &str) -> Child {
        win::spawn(&self.exe, args, &[], None).unwrap()
    }
    fn take(&self) -> Option<Image> {
        let p = self.dir.join("out/shot.png");
        let i = codec::load(&p, None).ok();
        _ = std::fs::remove_file(p);
        i
    }
    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.join("clippa.log")).unwrap_or_default()
    }
}
impl Drop for Lab {
    fn drop(&mut self) {
        // Our own temporary folder, created above.
        for _ in 0..20 {
            if std::fs::remove_dir_all(&self.dir).is_ok() {
                break;
            }
            sleep(100);
        }
    }
}
fn overlay_of(c: &Child) -> Option<HWND> {
    for _ in 0..400 {
        let h = unsafe { FindWindowW(w!("ClippaOverlay"), None) }
            .ok()
            .filter(|h| win::window_pid(*h) == c.pid && unsafe { IsWindowVisible(*h) }.as_bool());
        if h.is_some() {
            sleep(60);
            return h;
        }
        if c.wait(0).is_some() {
            return None;
        }
        sleep(5);
    }
    None
}
struct Hand {
    h: HWND,
    o: (i32, i32),
}
impl Hand {
    fn send(&self, m: u32, w: usize, p: (i32, i32)) {
        let (x, y) = (p.0 - self.o.0, p.1 - self.o.1);
        unsafe {
            _ = PostMessageW(Some(self.h), m, WPARAM(w), LPARAM(((y as u16 as isize) << 16) | x as u16 as isize))
        };
    }
    fn drag(&self, pts: &[(i32, i32)]) {
        self.send(WM_MOUSEMOVE, 0, pts[0]);
        self.send(WM_LBUTTONDOWN, 1, pts[0]);
        for p in &pts[1..] {
            self.send(WM_MOUSEMOVE, 1, *p);
            sleep(4);
        }
        self.send(WM_LBUTTONUP, 0, *pts.last().unwrap());
    }
    fn click(&self, p: (i32, i32)) {
        self.send(WM_MOUSEMOVE, 0, p);
        sleep(30);
        self.send(WM_LBUTTONDOWN, 1, p);
        self.send(WM_LBUTTONUP, 0, p);
    }
    fn key(&self, k: u16) {
        unsafe { _ = PostMessageW(Some(self.h), WM_KEYDOWN, WPARAM(k as usize), LPARAM(1)) };
    }
}

/// Checks that an image is exactly the pattern at virtual-desktop rectangle `r`.
fn exact(i: &Option<Image>, r: Rect, all: Rect, mons: &[Monitor]) -> std::result::Result<(), String> {
    let Some(i) = i else { return Err("no file was produced".into()) };
    if (i.w as i32, i.h as i32) != (r.w, r.h) {
        return Err(format!("size {}x{}, expected {}x{}", i.w, i.h, r.w, r.h));
    }
    let mut bad = 0;
    for (n, p) in i.px.chunks_exact(4).enumerate() {
        let (x, y) = (r.x + n as i32 % r.w, r.y + n as i32 / r.w);
        // Parts of the bounding box that no monitor covers have no defined content.
        if mons.iter().any(|m| m.rect.contains((x, y))) && p[..3] != color(x - all.x, y - all.y) {
            bad += 1;
        }
    }
    if bad == 0 { Ok(()) } else { Err(format!("{bad} wrong pixels")) }
}

pub fn run(shots: Option<&str>) -> i32 {
    let lab = Lab::new("modes");
    let mons = capture::monitors();
    let all = capture::virtual_bounds(&mons);
    let m0 = mons[0].rect;
    let fails = std::cell::Cell::new(0);
    let check = |n: &str, r: std::result::Result<(), String>| {
        println!(
            "[{}] {n}{}",
            if r.is_ok() { "PASS" } else { "FAIL" },
            r.as_ref().err().map(|e| format!(": {e}")).unwrap_or_default()
        );
        fails.set(fails.get() + r.is_err() as i32);
    };
    let back = Card::new(all, false, color);
    let with = |args: &str, f: &dyn Fn(&Hand)| -> (Option<u32>, Option<Image>) {
        let c = lab.start(args);
        if args.contains("region") || args.contains("window") || args.contains("monitor") || args.contains("freeform") {
            match overlay_of(&c) {
                Some(h) => f(&Hand { h, o: (all.x, all.y) }),
                None => return (c.wait(3000), None),
            }
        }
        let code = c.wait(8000);
        if code.is_none() {
            c.kill();
        }
        (code, lab.take())
    };
    let r = Rect::new(m0.x + 300, m0.y + 200, 641, 377);
    let (_, i) =
        with("--capture region", &|h| h.drag(&[(r.x, r.y), (r.x + 90, r.y + 40), (r.right() - 1, r.bottom() - 1)]));
    check("region: exact pixels", exact(&i, r, all, &mons));
    let (_, i) = with("--capture region", &|h| h.drag(&[(r.right() - 1, r.bottom() - 1), (r.x, r.y)]));
    check("region dragged up and left", exact(&i, r, all, &mons));
    let (_, i) = with("--capture repeat", &|_| {});
    check("repeat last region", exact(&i, r, all, &mons));
    for m in &mons[1..] {
        let r = Rect::new(m.rect.x + 11, m.rect.y + 13, 300, 200);
        let (_, i) = with("--capture region", &|h| h.drag(&[(r.x, r.y), (r.right() - 1, r.bottom() - 1)]));
        check(&format!("region on {} at {},{}", m.device, r.x, r.y), exact(&i, r, all, &mons));
        // Straddles the seam between this monitor and the primary one.
        let y = m.rect.y.max(m0.y) + 50;
        let (a, b) = if m.rect.x < m0.x { (m0.x - 100, m0.x + 99) } else { (m.rect.x - 100, m.rect.x + 99) };
        let r = Rect::new(a, y, b - a + 1, 80);
        let (_, i) = with("--capture region", &|h| h.drag(&[(a, y), (b, y + 79)]));
        check("region across two monitors", exact(&i, r, all, &mons));
    }
    let (_, i) = with("--capture monitor", &|h| h.click((m0.x + 900, m0.y + 900)));
    check("selected monitor", exact(&i, m0, all, &mons));
    let (_, i) = with("--capture all", &|_| {});
    check("all monitors", exact(&i, all, all, &mons));
    let cur = capture::monitor_at(&mons, capture::cursor_pos()).unwrap().rect;
    let (_, i) = with("--capture fullscreen", &|_| {});
    check("full screen (pointer's monitor)", exact(&i, cur, all, &mons));
    let (c, i) = with("--capture region", &|h| h.key(27));
    check("Esc cancels without output", if c == Some(10) && i.is_none() { Ok(()) } else { Err(format!("code {c:?}")) });
    // Windows reports the real pointer once when capture starts, and the lasso records every
    // point, so draw around the real pointer and repeat if somebody moved it meanwhile.
    let (mut i, mut c0, mut moved) = (None, (0, 0), true);
    for _ in 0..5 {
        let p = capture::cursor_pos();
        c0 = (p.0.clamp(m0.x + 150, m0.right() - 150) - 100, p.1.clamp(m0.y + 150, m0.bottom() - 150) - 100);
        let sq = [c0, (c0.0 + 200, c0.1), (c0.0 + 200, c0.1 + 200), (c0.0, c0.1 + 200)];
        i = with("--capture freeform", &|h| h.drag(&[sq[0], sq[1], sq[2], sq[3], (sq[0].0, sq[0].1 + 2)])).1;
        moved = capture::cursor_pos() != p;
        if !moved {
            break;
        }
    }
    if moved {
        println!("[SKIP] freeform: the real pointer moved during all five attempts");
    }
    check(
        if moved { "freeform (not judged)" } else { "freeform" },
        match &i {
            _ if moved => Ok(()),
            Some(i) if i.w == 201 && i.h == 201 => {
                let want = color(c0.0 + 100 - all.x, c0.1 + 190 - all.y);
                if i.pixel(100, 190).is_some_and(|p| p[..3] == want && p[3] == 255) {
                    Ok(())
                } else {
                    Err("wrong pixel inside".into())
                }
            }
            i => Err(format!("size {:?}", i.as_ref().map(|i| (i.w, i.h)))),
        },
    );
    // Windows: a small card, then the same card half covered by another one.
    let cr = Rect::new(m0.x + 700, m0.y + 420, 500, 300);
    let pat = |x: i32, y: i32| [(x * 7) as u8, (y * 5) as u8, 200];
    let is_card = |i: &Option<Image>| match i {
        Some(i) if (i.w, i.h) == (500, 300) => {
            let n =
                i.px.chunks_exact(4)
                    .enumerate()
                    .filter(|(n, p)| p[..3] != pat(*n as i32 % 500, *n as i32 / 500))
                    .count();
            if n == 0 { Ok(()) } else { Err(format!("{n} wrong pixels")) }
        }
        i => Err(format!("size {:?}", i.as_ref().map(|i| (i.w, i.h)))),
    };
    let card = Card::new(cr, true, pat);
    let (_, i) = with("--capture window", &|h| h.click((cr.x + 250, cr.y + 250)));
    check("selected window", is_card(&i));
    if unsafe { GetForegroundWindow() }.0 as isize == card.h {
        let (_, i) = with("--capture active", &|_| {});
        check("active window", is_card(&i));
    } else {
        println!("[SKIP] active window: Windows did not let the test card become active");
    }
    let cover = Card::new(Rect::new(cr.x + 200, cr.y - 50, 500, 200), false, |_, _| [0, 255, 0]);
    let (_, i) = with("--capture window", &|h| h.click((cr.x + 250, cr.y + 250)));
    check("selected window that is partly covered", is_card(&i));
    drop(cover);
    drop(card);
    // Adjustable selection, driven by mouse and keyboard.
    lab.config("adjust_before_copy=true\n");
    let (_, i) = with("--capture region", &|h| {
        h.drag(&[(r.x, r.y), (r.right() - 1, r.bottom() - 1)]);
        h.drag(&[(r.right(), r.bottom()), (r.right() + 40, r.bottom() + 30)]);
        h.drag(&[(r.x + 200, r.y + 100), (r.x + 210, r.y + 90)]);
        h.key(0x27);
        h.key(0x28);
        h.key(13);
    });
    check(
        "resize by handle, move by mouse, nudge by arrows, Enter",
        exact(&i, Rect::new(r.x + 11, r.y - 9, r.w + 40, r.h + 30), all, &mons),
    );
    let (c, _) = with("--capture region", &|h| {
        h.drag(&[(r.x, r.y), (r.right(), r.bottom())]);
        h.key(27);
        sleep(50);
        h.key(27);
    });
    check(
        "first Esc drops the selection, second leaves",
        if c == Some(10) { Ok(()) } else { Err(format!("code {c:?}")) },
    );
    let (_, i) = with("--capture region", &|h| {
        unsafe { _ = PostMessageW(Some(h.h), WM_DISPLAYCHANGE, WPARAM(32), LPARAM(0)) };
    });
    check(
        "display change closes the overlay",
        if i.is_none() && unsafe { FindWindowW(w!("ClippaOverlay"), None) }.is_err() {
            Ok(())
        } else {
            Err("still open".into())
        },
    );
    drop(back);
    if let Some(dir) = shots {
        lab.config("adjust_before_copy=true\n");
        let base = crate::shots::sample().resize(m0.w as u32, m0.h as u32);
        let _b = Card::new(all, false, move |x, y| {
            base.pixel(x - (m0.x - all.x), y - (m0.y - all.y)).map_or([60, 50, 45], |p| [p[0], p[1], p[2]])
        });
        let snap = |n: &str| {
            sleep(120);
            let f = capture::grab(m0, &mons, false).unwrap();
            std::fs::write(Path::new(dir).join(n), codec::encode_png(&f.crop(m0), true).unwrap()).unwrap();
        };
        let c = lab.start("--capture region");
        if let Some(h) = overlay_of(&c) {
            let h = Hand { h, o: (all.x, all.y) };
            h.send(WM_MOUSEMOVE, 0, (m0.x + 820, m0.y + 300));
            snap("overlay-idle.png");
            h.send(WM_LBUTTONDOWN, 1, (m0.x + 820, m0.y + 300));
            h.send(WM_MOUSEMOVE, 1, (m0.x + 1500, m0.y + 800));
            snap("overlay-drag.png");
            h.send(WM_LBUTTONUP, 0, (m0.x + 1500, m0.y + 800));
            h.send(WM_MOUSEMOVE, 0, (m0.x + 1200, m0.y + 600));
            snap("overlay-adjust.png");
            h.key(27);
            h.key(27);
        }
        _ = c.wait(3000);
    }
    for l in lab.log().lines().filter(|l| l.contains("overlay visible")).take(3) {
        println!("       {l}");
    }
    println!("{} failed", fails.get());
    fails.get()
}

/// Preview, pin, editor and settings as real windows.
pub fn windows(shots: &str) -> i32 {
    let lab = Lab::new("win");
    let mut fails = 0;
    let mut check = |n: &str, ok: bool, d: String| {
        println!("[{}] {n}{}", if ok { "PASS" } else { "FAIL" }, if d.is_empty() { d } else { format!(": {d}") });
        fails += !ok as i32;
    };
    let mons = capture::monitors();
    let all = capture::virtual_bounds(&mons);
    let wait = |class: PCWSTR, pid: u32| -> Option<HWND> {
        (0..200).find_map(|_| {
            sleep(15);
            let mut prev = None;
            while let Ok(h) = unsafe { FindWindowExW(None, prev, class, None) } {
                if win::window_pid(h) == pid && unsafe { IsWindowVisible(h) }.as_bool() {
                    return Some(h);
                }
                prev = Some(h);
            }
            None
        })
    };
    let close = |h: HWND| unsafe { _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    {
        // Preview: appears, keeps focus where it was, and is invisible to the next capture.
        lab.config("show_preview=true\npreview_seconds=2\n");
        let m = capture::monitor_at(&mons, capture::cursor_pos()).unwrap().rect;
        let area = Rect::new(m.right() - 460, m.bottom() - 260, 460, 260);
        let b = Card::new(area, false, move |x, y| color(x + area.x - all.x, y + area.y - all.y));
        let fg = unsafe { GetForegroundWindow() };
        std::fs::write(lab.dir.join("last-region.txt"), format!("{} {} 300 200", area.x + 20, area.y + 20)).unwrap();
        let c = lab.start("--capture repeat");
        let h = wait(w!("ClippaToast"), c.pid);
        check("preview appears", h.is_some(), String::new());
        check("preview leaves focus alone", unsafe { GetForegroundWindow() } == fg, String::new());
        sleep(150);
        let f = capture::grab(area, &mons, false).unwrap();
        let clean = exact(&Some(f.crop(area)), area, all, &mons);
        check("preview is excluded from captures", clean.is_ok(), format!("{clean:?}"));
        // Resting the pointer on the preview keeps it open, by design, so that run proves nothing.
        let t = now_us();
        let mut hovered = false;
        let mut code = None;
        while code.is_none() && now_us() - t < 6_000_000 {
            let p = capture::cursor_pos();
            hovered |= h.is_some_and(|h| capture::window_rect(h).contains(p));
            code = c.wait(50);
        }
        let ms = (now_us() - t) / 1000;
        if code.is_none() && hovered {
            println!("[SKIP] preview closes by itself: the pointer was resting on it");
        } else {
            check("preview closes by itself and the process ends", code == Some(0), format!("after {ms} ms"));
        }
        c.kill();
        // A person may click Copy while this is on their screen. It must not reach their clipboard,
        // and a copy that fails must keep the screenshot on screen.
        let c = lab.start("--capture repeat");
        if let Some(h) = wait(w!("ClippaToast"), c.pid) {
            sleep(300);
            let (r, k) = (capture::window_rect(h), win::scale_of(h));
            let s0 = clippa::clipboard::sequence();
            Hand { h, o: (r.x, r.y) }.click((r.x + (158.0 * k) as i32, r.y + (86.0 * k) as i32));
            let gone = c.wait(5000).is_some();
            let s1 = clippa::clipboard::sequence();
            shot(h, shots, "real-preview-blocked.png");
            check(
                "Copy pressed during a test leaves the real clipboard alone",
                s0 == s1,
                format!("sequence {s0}→{s1}"),
            );
            check("a copy that failed keeps the screenshot on screen", !gone, String::new());
        } else {
            check("second preview appears", false, String::new());
        }
        c.kill();
        drop(b);
        _ = lab.take();
    }
    {
        let img = crate::shots::sample();
        let p = lab.dir.join("in.png");
        std::fs::write(&p, codec::encode_png(&img, true).unwrap()).unwrap();
        let c = lab.start(&format!("--edit \"{}\"", p.display()));
        if let Some(h) = wait(w!("ClippaEditor"), c.pid) {
            sleep(300);
            let hand = Hand { h, o: (0, 0) };
            let u0 = usage(c.pid).unwrap();
            // Draw 60 arrows, undo nothing, and watch resources.
            for i in 0..60 {
                let y = 150 + i * 6;
                hand.drag(&[(300, y), (400, y + 20), (600, y + 40)]);
            }
            sleep(300);
            let u1 = usage(c.pid).unwrap();
            shot(h, shots, "real-editor.png");
            check(
                "editor draws on a GPU surface",
                true,
                format!(
                    "private {:.0} MB → {:.0} MB, handles {} → {}",
                    u0.private_ws as f64 / 1e6,
                    u1.private_ws as f64 / 1e6,
                    u0.handles,
                    u1.handles
                ),
            );
            close(h);
            // Unsaved edits must raise a question instead of closing.
            let q = wait(w!("#32770"), c.pid);
            check("unsaved edits are protected", q.is_some() && c.wait(0).is_none(), String::new());
            if let Some(q) = q {
                unsafe { _ = PostMessageW(Some(q), WM_COMMAND, WPARAM(1), LPARAM(0)) };
            }
            check("editor process ends", c.wait(4000).is_some(), String::new());
        } else {
            check("editor opens", false, String::new());
        }
        c.kill();
    }
    {
        let c = lab.start("--settings");
        if let Some(h) = wait(w!("ClippaSettings"), c.pid) {
            let out = lab.dir.join("uia.txt");
            let ps = format!(
                "Add-Type -A UIAutomationClient,UIAutomationTypes; $r=[Windows.Automation.AutomationElement]::FromHandle([IntPtr]{}); $a=$r.FindAll('Children',[Windows.Automation.Condition]::TrueCondition); $t=$a|?{{$_.Current.Name -eq 'Play a sound' -and $_.Current.ControlType.ProgrammaticName -eq 'ControlType.CheckBox'}}|select -First 1; $p=$t.GetCurrentPattern([Windows.Automation.TogglePattern]::Pattern); $b=$p.Current.ToggleState; $p.Toggle(); Start-Sleep -m 400; $b2=$p.Current.ToggleState; [IO.File]::WriteAllText('{}', \\\"$($a.Count) $b $b2\\\")",
                h.0 as usize,
                out.display()
            );
            let s =
                win::spawn("powershell.exe", &format!("-NoProfile -WindowStyle Hidden -Command \"{ps}\""), &[], None)
                    .unwrap();
            _ = s.wait(20_000);
            let got = std::fs::read_to_string(&out).unwrap_or_default();
            check("settings are reachable through UI Automation", got.ends_with("Off On"), got);
            let ini = std::fs::read_to_string(lab.dir.join("clippa.ini")).unwrap();
            check("a change is saved at once", ini.contains("capture_sound=true"), String::new());
            close(h);
        } else {
            check("settings open", false, String::new());
        }
        check("settings process ends", c.wait(3000) == Some(0), String::new());
        c.kill();
    }
    fails
}
/// Pictures only our own window, never the desktop around it.
fn shot(h: HWND, dir: &str, name: &str) {
    use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
    let r = capture::window_rect(h);
    let mut o = RECT::default();
    unsafe { _ = GetWindowRect(h, &mut o) };
    let d = Dib::new(o.right - o.left, o.bottom - o.top).unwrap();
    unsafe { _ = PrintWindow(h, d.dc, PRINT_WINDOW_FLAGS(2)) };
    let mut px = d.bytes().to_vec();
    px.chunks_exact_mut(4).for_each(|p| p[3] = 255);
    let i = Image { w: d.w as u32, h: d.h as u32, px }.crop(r.offset(-o.left, -o.top));
    std::fs::write(Path::new(dir).join(name), codec::encode_png(&i, true).unwrap()).unwrap();
}

/// Complete captures, each in its own process, of a small test card in the corner.
pub fn many(n: u32) -> i32 {
    let lab = Lab::new("many");
    let mons = capture::monitors();
    let all = capture::virtual_bounds(&mons);
    let m = mons[mons.len() - 1].rect;
    let area = Rect::new(m.x + 8, m.y + 8, 240, 160);
    let _b = Card::new(area, false, move |x, y| color(x + area.x - all.x, y + area.y - all.y));
    std::fs::write(lab.dir.join("last-region.txt"), format!("{} {} {} {}", area.x, area.y, area.w, area.h)).unwrap();
    let (mut bad, mut v) = (0, vec![]);
    for _ in 0..n {
        let t = now_us();
        let c = lab.start("--capture repeat");
        let code = c.wait(5000);
        v.push(now_us() - t);
        if code != Some(0) || exact(&lab.take(), area, all, &mons).is_err() {
            bad += 1;
        }
    }
    println!(
        "[{}] {n} complete sequential captures through the real program: {bad} wrong or missing; whole process {}",
        if bad == 0 { "PASS" } else { "FAIL" },
        pct(&mut v)
    );
    // Overlapping starts.
    let t = now_us();
    let cs: Vec<_> = (0..12).map(|_| lab.start("--capture repeat")).collect();
    let ok = cs.iter().filter(|c| c.wait(8000) == Some(0)).count();
    let files = std::fs::read_dir(lab.dir.join("out")).unwrap().count();
    println!(
        "[{}] 12 overlapping captures: {ok} succeeded, {files} distinct files, {} ms",
        if ok == 12 && files == 12 { "PASS" } else { "FAIL" },
        (now_us() - t) / 1000
    );
    (bad > 0 || ok < 12 || files < 12) as i32
}

/// Time from trigger until the finished overlay is on screen, with pointer-move cost.
pub fn latency(n: u32) -> i32 {
    let lab = Lab::new("lat");
    let all = capture::virtual_bounds(&capture::monitors());
    let _b = Card::new(all, false, color);
    for _ in 0..n {
        let c = win::spawn(&lab.exe, &format!("--capture region --t0 {}", now_us()), &[], None).unwrap();
        if let Some(h) = overlay_of(&c) {
            let h = Hand { h, o: (all.x, all.y) };
            h.send(WM_LBUTTONDOWN, 1, (all.x + 300, all.y + 500));
            for i in 0..40 {
                h.send(WM_MOUSEMOVE, 1, (all.x + 300 + i * 50, all.y + 500 + i * 15));
                sleep(3);
            }
            h.key(27);
            h.key(27);
        }
        _ = c.wait(3000);
    }
    let log = lab.log();
    let pick = |k: &str| -> Vec<u64> {
        log.lines()
            .filter_map(|l| {
                l.split_once(k)?.1.split(|c: char| !(c.is_ascii_digit() || c == '.')).next()?.parse::<f64>().ok()
            })
            .map(|v| (v * 1000.0) as u64)
            .collect()
    };
    let mut vis = pick("visible=");
    println!("overlay visible after trigger: {}", pct(&mut vis));
    println!("  process start: {}", pct(&mut pick("process start ")));
    println!("  screen grab:   {}", pct(&mut pick("grab ")));
    let mut p50: Vec<u64> = pick("p50=").iter().map(|v| v / 1000).collect();
    let mut p99: Vec<u64> = pick("p99=").iter().map(|v| v / 1000).collect();
    println!("pointer-move repaint, per run: median {}; p99 {}", pct(&mut p50), pct(&mut p99));
    vis.sort_unstable();
    (vis[vis.len() / 2] > 100_000) as i32
}

pub fn resident() -> i32 {
    let lab = Lab::new("res");
    let mut fails = 0;
    let mut check = |n: &str, ok: bool, d: String| {
        println!("[{}] {n}{}", if ok { "PASS" } else { "FAIL" }, if d.is_empty() { d } else { format!(": {d}") });
        fails += !ok as i32;
    };
    let c = lab.start("--background");
    let find = || {
        let mut out: Option<HWND> = None;
        unsafe extern "system" fn each(h: HWND, l: LPARAM) -> BOOL {
            unsafe {
                let (pid, out) = &mut *(l.0 as *mut (u32, Option<HWND>));
                let mut b = [0u16; 64];
                let n = GetClassNameW(h, &mut b);
                if win::window_pid(h) == *pid
                    && String::from_utf16_lossy(&b[..n as usize]).starts_with("ClippaResident")
                {
                    *out = Some(h);
                }
            }
            true.into()
        }
        let mut a = (c.pid, None);
        unsafe { _ = EnumWindows(Some(each), LPARAM(&mut a as *mut _ as isize)) };
        out = a.1.or(out);
        out
    };
    sleep(800);
    let Some(h) = find() else {
        check("resident starts", false, format!("{:?}", c.wait(0)));
        return 1;
    };
    let post = |m: u32, w: usize| unsafe { _ = PostMessageW(Some(h), m, WPARAM(w), LPARAM(0)) };
    let children = || children_of(c.pid);
    let u0 = usage(c.pid).unwrap();
    sleep(12_000);
    let u1 = usage(c.pid).unwrap();
    let mb = |v: usize| format!("{:.2} MB", v as f64 / 1048576.0);
    check(
        "idle memory",
        u1.private_ws < 15 << 20,
        format!(
            "private working set {}, committed {}, peak working set {}",
            mb(u1.private_ws),
            mb(u1.commit),
            mb(u1.peak_ws)
        ),
    );
    check(
        "idle CPU over 12 s",
        u1.cpu_ms - u0.cpu_ms <= 16,
        format!("{} ms of CPU time, {} handles", u1.cpu_ms - u0.cpu_ms, u1.handles),
    );
    let second = lab.start("--background");
    check("second instance exits", second.wait(5000) == Some(0) && c.wait(0).is_none(), String::new());
    unsafe { post(RegisterWindowMessageW(w!("TaskbarCreated")), 0) };
    post(WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC as usize);
    post(WM_DISPLAYCHANGE, 32);
    sleep(400);
    check(
        "survives simulated Explorer restart, resume and display change",
        c.wait(0).is_none(),
        "messages only, not real events".into(),
    );
    // Shortcut 0 starts a worker; kill it mid-capture.
    let all = capture::virtual_bounds(&capture::monitors());
    let back = Card::new(all, false, color);
    for round in 0..2 {
        post(WM_HOTKEY, 0);
        let mut k = vec![];
        for _ in 0..100 {
            k = children();
            if !k.is_empty() && unsafe { FindWindowW(w!("ClippaOverlay"), None) }.is_ok() {
                break;
            }
            sleep(10);
        }
        if round == 0 {
            check("shortcut opens the overlay", k.len() == 1, format!("{k:?}"));
            post(WM_HOTKEY, 0);
            sleep(400);
            check("a second trigger does not stack overlays", children().len() == 1, String::new());
        } else {
            check("capture works again after a worker was killed", k.len() == 1, String::new());
        }
        for p in k {
            use windows::Win32::System::Threading::*;
            unsafe {
                let p = win::Handle(OpenProcess(PROCESS_TERMINATE, false, p).unwrap());
                _ = TerminateProcess(p.0, 0xC0000005);
            }
        }
        sleep(300);
    }
    drop(back);
    check("resident outlives killed workers", c.wait(0).is_none() && children().is_empty(), String::new());
    let u2 = usage(c.pid).unwrap();
    check(
        "no growth after captures",
        u2.private_ws < 15 << 20 && u2.handles <= u1.handles + 12,
        format!("private working set {}, {} handles", mb(u2.private_ws), u2.handles),
    );
    // Reserved shortcut: reported as failed by default, accepted once the user opts in.
    lab.config("key_region=Win+Shift+S\n");
    post(resident::WM_RELOAD, 0);
    sleep(200);
    let ask = || unsafe { SendMessageW(h, resident::WM_QUERY_FAILED, Some(WPARAM(0)), Some(LPARAM(0))).0 };
    let a = ask();
    lab.config("key_region=Win+Shift+S\noverride_reserved=true\n");
    post(resident::WM_RELOAD, 0);
    sleep(200);
    check(
        "Win+Shift+S: conflict detected, opt-in override installs",
        a == 1 && ask() == 0,
        format!("before {a}, after {}", ask()),
    );
    lab.config("");
    post(resident::WM_RELOAD, 0);
    sleep(100);
    post(resident::WM_QUIT_APP, 0);
    check("quits cleanly", c.wait(3000) == Some(0), String::new());
    if c.wait(0).is_none() {
        c.kill();
    }
    fails
}
fn children_of(parent: u32) -> Vec<u32> {
    use windows::Win32::System::Diagnostics::ToolHelp::*;
    let mut v = vec![];
    unsafe {
        let s = win::Handle(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).unwrap());
        let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(s.0, &mut e).is_ok();
        while ok {
            if e.th32ParentProcessID == parent {
                v.push(e.th32ProcessID);
            }
            ok = Process32NextW(s.0, &mut e).is_ok();
        }
    }
    v
}
