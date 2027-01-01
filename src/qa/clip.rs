use clippa::clipboard::*;
use clippa::image::Image;
use clippa::win::{self, Child, Handle, now_us};
use std::fmt::Write as _;
use std::time::Duration;
use windows::Win32::Foundation::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::StationsAndDesktops::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

const PRIV: Privacy = Privacy { exclude_history: false, exclude_cloud: true };

fn clippa_exe() -> String {
    win::exe_path().replace("clippa-qa.exe", "clippa.exe")
}
fn sleep(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

/// Re-runs this program on an isolated window station and relays its report.
pub fn launch(args: &[&str]) -> i32 {
    unsafe {
        // One station per logon is available, so suites are serialised.
        let m = Handle(CreateMutexW(None, false, w!("Local\\ClippaQaClipboard")).unwrap());
        WaitForSingleObject(m.0, INFINITE);
        let st = CreateWindowStationW(None, 0, 0x37f, None).expect("window station");
        let mut b = [0u16; 128];
        GetUserObjectInformationW(HANDLE(st.0), UOI_NAME, Some(b.as_mut_ptr() as _), 256, None).unwrap();
        let name = win::from_wide(&b);
        let old = GetProcessWindowStation().unwrap();
        SetProcessWindowStation(st).unwrap();
        let desk = CreateDesktopW(w!("ClippaQA"), None, None, DESKTOP_CONTROL_FLAGS(0), 0x1ff, None).expect("desktop");
        SetProcessWindowStation(old).unwrap();
        let out = std::env::temp_dir().join(format!("clippa-qa-{}.txt", std::process::id()));
        let c = win::spawn(
            &win::exe_path(),
            &format!("clip-inner \"{}\" {}", out.display(), args.join(" ")),
            &[],
            Some(&format!("{name}\\ClippaQA")),
        )
        .unwrap();
        let code = c.wait(570_000);
        if code.is_none() {
            c.kill();
        }
        print!("{}", std::fs::read_to_string(&out).unwrap_or_default());
        _ = std::fs::remove_file(out);
        _ = CloseDesktop(desk);
        _ = CloseWindowStation(st);
        _ = ReleaseMutex(m.0);
        code.unwrap_or(99) as i32
    }
}

pub fn require_private_station() {
    let mut b = [0u16; 128];
    unsafe {
        let st = GetProcessWindowStation().unwrap();
        GetUserObjectInformationW(HANDLE(st.0), UOI_NAME, Some(b.as_mut_ptr() as _), 256, None).unwrap();
    }
    assert!(!win::from_wide(&b).eq_ignore_ascii_case("WinSta0"), "refusing to touch the user's clipboard");
}

/// The switch that protects the user's clipboard during on-screen tests.
fn blocked(t: &mut T) {
    let img = noise(300, 200, 7);
    t.put_text("must survive");
    let s0 = sequence();
    unsafe { std::env::set_var(BLOCK_ENV, "1") };
    let a = t.copy(&img).status;
    let b = t.copy_w(&img, FORCED).status;
    let s1 = sequence();
    unsafe { std::env::remove_var(BLOCK_ENV) };
    let text = read_text(t.owner);
    let ok = a != Status::Ok && b != Status::Ok && s0 == s1 && text.as_deref() == Some("must survive");
    t.check(
        "blocked: automatic and button copies cannot reach the clipboard",
        ok,
        format!("{a:?}, {b:?}, sequence {s0}→{s1}, text {text:?}"),
    );
    let c = t.copy(&img).status;
    t.check(
        "blocked: control, same copy works without the switch",
        c == Status::Ok && sequence() != s1,
        format!("{c:?}"),
    );
}

struct T {
    owner: HWND,
    log: String,
    fails: u32,
    exe: String,
}
impl T {
    fn check(&mut self, name: &str, ok: bool, detail: String) {
        if !ok {
            self.fails += 1;
        }
        _ = writeln!(self.log, "[{}] {name}: {detail}", if ok { "PASS" } else { "FAIL" });
    }
    fn copy(&self, img: &Image) -> Report {
        self.copy_w(img, AUTO)
    }
    fn copy_w(&self, img: &Image, retry: Retry) -> Report {
        copy_image_with(&self.exe, img, sequence(), PRIV, retry, None).0
    }
    /// Plays an unrelated application copying text with plain Win32 calls.
    fn put_text(&self, s: &str) -> bool {
        // A short-lived owner window: this harness does not pump messages while it waits, and a
        // non-pumping owner is precisely the hung application simulated elsewhere.
        let w = msg_window(w!("STATIC"));
        let ok = self.put_text_as(w, s);
        unsafe { _ = DestroyWindow(w) };
        ok
    }
    fn put_text_as(&self, owner: HWND, s: &str) -> bool {
        for i in 0..200 {
            if let Ok(g) = ClipboardGuard::try_open(owner) {
                let ok = g.empty().is_ok();
                let b = std::mem::ManuallyDrop::new(global(&text_bytes(s)));
                let r = unsafe { SetClipboardData(CF_UNICODETEXT, Some(HANDLE(b.0))) }.is_ok();
                return ok && r;
            }
            sleep(1 + i / 20);
        }
        false
    }
    fn png(&self) -> Option<Image> {
        let b = read_format(self.owner, format_id(PNG_FORMAT))?;
        decode_png(&b)
    }
}
fn msg_window(class: PCWSTR) -> HWND {
    unsafe {
        CreateWindowExW(
            Default::default(),
            class,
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
        )
        .unwrap()
    }
}
fn global(d: &[u8]) -> HGLOBAL {
    use windows::Win32::System::Memory::*;
    unsafe {
        let h = GlobalAlloc(GMEM_MOVEABLE, d.len()).unwrap();
        std::ptr::copy_nonoverlapping(d.as_ptr(), GlobalLock(h) as *mut u8, d.len());
        _ = GlobalUnlock(h);
        h
    }
}
pub fn decode_png(b: &[u8]) -> Option<Image> {
    let mut r = png::Decoder::new(std::io::Cursor::new(b)).read_info().ok()?;
    let mut v = vec![0; r.output_buffer_size()?];
    let i = r.next_frame(&mut v).ok()?;
    let n = i.color_type.samples();
    let px = v[..i.buffer_size()]
        .chunks_exact(n)
        .flat_map(|p| [p[2], p[1], p[0], if n == 4 { p[3] } else { 255 }])
        .collect();
    Some(Image { w: i.width, h: i.height, px })
}
fn noise(w: u32, h: u32, seed: u32) -> Image {
    let mut s = seed.wrapping_mul(2654435761) | 1;
    let mut i = Image::new(w, h);
    for p in i.px.chunks_exact_mut(4) {
        s ^= s << 13;
        s ^= s >> 17;
        s ^= s << 5;
        p.copy_from_slice(&[s as u8, (s >> 8) as u8, (s >> 16) as u8, 255]);
    }
    i
}
/// Screen-like content: flat areas plus structure, so PNG cost is realistic.
fn screenlike(w: u32, h: u32) -> Image {
    let mut i = Image::new(w, h);
    for (n, p) in i.px.chunks_exact_mut(4).enumerate() {
        let (x, y) = (n as u32 % w, n as u32 / w);
        let text = (y / 9) % 2 == 0 && (x.wrapping_mul(2654435761) ^ (y.wrapping_mul(40503))) >> 29 == 0;
        let v = if text { 220 } else { 24 + ((x / 400 + y / 300) * 7) as u8 };
        p.copy_from_slice(&[v, v, v.saturating_add(4), 255]);
    }
    i
}
pub fn pct(v: &mut [u64], p: f64) -> f64 {
    v.sort_unstable();
    if v.is_empty() { 0.0 } else { v[((v.len() - 1) as f64 * p) as usize] as f64 / 1000.0 }
}
fn spread(v: &mut [u64]) -> String {
    format!("p50 {:.1} / p95 {:.1} / max {:.1} ms", pct(v, 0.5), pct(v, 0.95), pct(v, 1.0))
}

pub fn inner(out: &str, args: &[&str]) -> i32 {
    let owner = unsafe {
        CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            None,
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            None,
            None,
        )
        .unwrap()
    };
    let mut t = T { owner, log: String::new(), fails: 0, exe: clippa_exe() };
    std::panic::set_hook(Box::new({
        let out = out.to_string();
        move |i| _ = std::fs::write(&out, format!("[FAIL] panic {i}\n"))
    }));
    match args {
        ["alternate", n] => alternate(&mut t, n.parse().unwrap()),
        ["contention"] => contention(&mut t),
        ["blocked"] => blocked(&mut t),
        ["faults"] => faults(&mut t),
        ["hung"] => hung(&mut t),
        ["formats"] => formats(&mut t),
        ["latency"] => latency(&mut t),
        _ => {
            blocked(&mut t);
            formats(&mut t);
            latency(&mut t);
            hung(&mut t);
            faults(&mut t);
            contention(&mut t);
            alternate(&mut t, 1000);
        }
    }
    _ = std::fs::write(out, &t.log);
    t.fails.min(100) as i32
}

/// The bug this project exists for: screenshot copies must never break later text copies.
fn alternate(t: &mut T, n: u32) {
    let h0 = handles();
    let (mut bad_img, mut bad_txt) = (0, 0);
    let (mut lat, mut held) = (vec![], vec![]);
    for i in 0..n {
        let img = noise(40 + i % 50, 30 + i % 37, i + 1);
        let r = t.copy(&img);
        lat.push(r.total_us);
        held.push(r.held_us as u64);
        // By now the writer process has exited, so this also proves persistence.
        if r.status != Status::Ok || t.png().is_none_or(|b| b != img) {
            bad_img += 1;
        }
        let s = format!("unrelated text {i}");
        if !t.put_text(&s) || read_text(t.owner).as_deref() != Some(&s) {
            bad_txt += 1;
        }
    }
    t.check(
        &format!("alternate {n} screenshot + {n} text copies"),
        bad_img + bad_txt == 0,
        format!(
            "image failures {bad_img}, text failures {bad_txt}; copy {}; lock held {}",
            spread(&mut lat),
            spread(&mut held)
        ),
    );
    let h1 = handles();
    t.check(
        "no handle growth in the caller",
        h1.0 <= h0.0 + 10 && h1.1 <= h0.1 + 2,
        format!("kernel {}→{}, user {}→{}", h0.0, h1.0, h0.1, h1.1),
    );
}
fn handles() -> (u32, u32) {
    use windows::Win32::System::Threading::*;
    let mut n = 0;
    unsafe {
        _ = GetProcessHandleCount(GetCurrentProcess(), &mut n);
        (n, GetGuiResources(GetCurrentProcess(), GR_USEROBJECTS))
    }
}

fn formats(t: &mut T) {
    let img = noise(123, 77, 5);
    let r = t.copy(&img);
    t.check("copy succeeds", r.status == Status::Ok, format!("{r:?}"));
    let owner = unsafe { GetClipboardOwner() };
    t.check("no owner window is left behind", owner.is_err(), format!("{owner:?}"));
    t.check("PNG matches", t.png().is_some_and(|b| b == img), "pixel-exact".into());
    let v5 = read_format(t.owner, CF_DIBV5).unwrap_or_default();
    let mut want = vec![0; DIBV5_HEADER + img.px.len()];
    write_dibv5(&img, true, &mut want);
    t.check("CF_DIBV5 matches", v5.len() >= want.len() && v5[..want.len()] == want[..], format!("{} bytes", v5.len()));
    let dib = read_format(t.owner, CF_DIB).unwrap_or_default();
    let ok = dib.len() >= 40 + img.px.len() && {
        let st = img.stride();
        (0..img.h as usize).all(|y| {
            let d = &dib[40 + (img.h as usize - 1 - y) * st..][..st];
            d.chunks(4).zip(img.px[y * st..][..st].chunks(4)).all(|(a, b)| a[..3] == b[..3])
        })
    };
    t.check("CF_DIB synthesised by Windows matches", ok, format!("{} bytes", dib.len()));
    // Independent consumers, on this same isolated station.
    let out = std::env::temp_dir().join(format!("clippa-consumer-{}.txt", std::process::id()));
    let script = format!(
        "Add-Type -A System.Windows.Forms,PresentationCore,WindowsBase; $i=[Windows.Forms.Clipboard]::GetImage(); $p=$i.GetPixel(5,7); $w=[Windows.Clipboard]::GetImage(); [IO.File]::WriteAllText('{}', \\\"$($i.Width)x$($i.Height) $($p.R),$($p.G),$($p.B) $($w.PixelWidth)x$($w.PixelHeight)\\\")",
        out.display()
    );
    if let Ok(c) =
        win::spawn("powershell.exe", &format!("-NoProfile -STA -WindowStyle Hidden -Command \"{script}\""), &[], None)
    {
        _ = c.wait(30_000);
    }
    let got = std::fs::read_to_string(&out).unwrap_or_default();
    _ = std::fs::remove_file(out);
    let p = img.pixel(5, 7).unwrap();
    let want = format!("123x77 {},{},{} 123x77", p[2], p[1], p[0]);
    t.check("WinForms and WPF paste the image", got == want, format!("got '{got}', want '{want}'"));
}

fn latency(t: &mut T) {
    for (w, h) in [(800, 600), (1920, 1080), (2560, 1440), (3840, 2160)] {
        let img = screenlike(w, h);
        let (mut tot, mut enc, mut held) = (vec![], vec![], vec![]);
        for _ in 0..15 {
            let t0 = now_us();
            let (r, e) = copy_image_with(&t.exe, &img, sequence(), PRIV, AUTO, None);
            tot.push(now_us() - t0);
            enc.push(e.encode_us);
            held.push(r.held_us as u64);
            if r.status != Status::Ok {
                t.check("latency copy", false, format!("{r:?}"));
            }
        }
        let p95 = pct(&mut tot, 0.95);
        t.check(
            &format!("confirm-to-clipboard {w}x{h}"),
            w > 2560 || p95 < 150.0,
            format!("total {}; PNG {}; lock held {}", spread(&mut tot), spread(&mut enc), spread(&mut held)),
        );
    }
}

fn actor_spawn(args: &str) -> Child {
    let c = win::spawn(&win::exe_path(), &format!("actor {args}"), &[], None).unwrap();
    sleep(250);
    c
}

fn faults(t: &mut T) {
    let img = noise(200, 100, 77);
    // 1. Locked for longer than the retry window.
    let c = actor_spawn("hold 4000");
    let r = t.copy(&img);
    t.check(
        "long external lock is bounded and the holder is named",
        r.status == Status::Busy && r.total_us < 2_500_000 && r.holder.as_deref() == Some("clippa-qa.exe"),
        format!("{r:?}"),
    );
    _ = c.wait(6000);
    let r = t.copy(&img);
    t.check(
        "manual retry works once the lock is gone",
        r.status == Status::Ok && t.png().is_some_and(|b| b == img),
        format!("{:?}", r.status),
    );
    // 2. Someone copies newer text while we are retrying.
    let c = actor_spawn("hold-then-write 600");
    let r = t.copy(&img);
    _ = c.wait(3000);
    let s = read_text(t.owner);
    t.check(
        "newer clipboard data is never overwritten",
        r.status == Status::Superseded && s.as_deref() == Some("newer text"),
        format!("{:?}, clipboard = {s:?}", r.status),
    );
    // 3. A helper killed at arbitrary points must never leave the clipboard locked.
    let (mut stuck, mut killed) = (0, 0);
    let png = clippa::codec::encode_png(&img, true).unwrap();
    for i in 0..120u64 {
        let c = win::spawn(&win::exe_path(), &format!("actor write-slow {}", 1 + i % 7), &[], None).unwrap();
        std::thread::sleep(Duration::from_micros(4000 + (i * 977) % 22000));
        if c.wait(0).is_none() {
            killed += 1;
        }
        c.kill();
        if !t.put_text("after kill") || read_text(t.owner).as_deref() != Some("after kill") {
            stuck += 1;
        }
    }
    _ = png;
    t.check(
        "writer killed mid-operation never locks the clipboard",
        stuck == 0 && killed > 20,
        format!("120 runs, {killed} killed while alive, {stuck} stuck"),
    );
}

fn contention(t: &mut T) {
    let c: Vec<_> = (1..=3).map(|s| actor_spawn(&format!("noisy {s} 60000"))).collect();
    let (mut ok, mut bad, mut att) = (0, 0, 0);
    let mut lat = vec![];
    for i in 0..300 {
        let r = t.copy(&noise(64, 64, i + 1));
        lat.push(r.total_us);
        att = att.max(r.attempts);
        if r.status == Status::Ok { ok += 1 } else { bad += 1 }
    }
    c.iter().for_each(|c| c.kill());
    t.check(
        "300 copies while 3 processes keep locking the clipboard",
        bad == 0,
        format!("{ok} ok, {bad} gave up; most attempts {att}; {}", spread(&mut lat)),
    );
    let good = t.put_text("fine") && read_text(t.owner).as_deref() == Some("fine");
    t.check("text copy works after contention", good, String::new());
}

/// Decides whether an isolated writer is worth it: what happens when the previous owner hangs?
fn hung(t: &mut T) {
    let c = actor_spawn("hung-owner 9000");
    let w = msg_window(w!("STATIC"));
    let t0 = now_us();
    let g = ClipboardGuard::try_open(w);
    let r = format!("{:?}", g.as_ref().map(|g| g.empty()));
    let ms = (now_us() - t0) / 1000;
    drop(g);
    unsafe { _ = DestroyWindow(w) };
    _ = writeln!(t.log, "[INFO] naive in-process EmptyClipboard against a hung owner held the lock for {ms} ms ({r})");
    c.kill();

    let c = actor_spawn("hung-owner 30000");
    let img = noise(50, 50, 4);
    // While Clippa copies, another application must be able to open the clipboard at any time.
    let stop = std::sync::atomic::AtomicBool::new(false);
    let (r, worst) = std::thread::scope(|s| {
        let probe = s.spawn(|| {
            let w = msg_window(w!("STATIC"));
            let (mut worst, mut since) = (0, None);
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                match ClipboardGuard::try_open(w) {
                    Ok(_) => since = None,
                    Err(_) => worst = worst.max(now_us() - *since.get_or_insert(now_us())),
                }
                sleep(1);
            }
            worst / 1000
        });
        let r = t.copy(&img);
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        (r, probe.join().unwrap())
    });
    t.check(
        "automatic copy refuses to freeze the clipboard behind a hung owner",
        r.status == Status::OwnerHung && worst < 100 && r.holder.is_some(),
        format!("{r:?}; longest lock seen by others {worst} ms"),
    );
    let r = t.copy_w(&img, FORCED);
    t.check(
        "explicit retry still gets through",
        r.status == Status::Ok && t.png().is_some_and(|b| b == img),
        format!("{:?} after {} ms", r.status, r.total_us / 1000),
    );
    t.check(
        "and the clipboard is healthy afterwards",
        t.put_text("x") && t.copy(&img).status == Status::Ok,
        String::new(),
    );
    c.kill();

    let c = actor_spawn("handler-hang");
    let t0 = now_us();
    let r = t.copy(&img);
    t.check(
        "owner hanging inside its handler is cut off quickly",
        r.status == Status::TimedOut && now_us() - t0 < 1_300_000,
        format!("{r:?}"),
    );
    c.kill();
    t.check("and text copy works right after", t.put_text("y"), String::new());

    let c = actor_spawn("live-owner");
    let r = t.copy(&img);
    t.check(
        "responsive owner is replaced at the first attempt",
        r.status == Status::Ok && r.attempts == 1,
        format!("{r:?}"),
    );
    c.kill();
}

/// Simulated third-party applications.
pub fn actor(a: &[&str]) -> i32 {
    unsafe extern "system" fn hang(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        unsafe {
            if m == WM_DESTROYCLIPBOARD {
                Sleep(60_000);
            }
            DefWindowProcW(h, m, w, l)
        }
    }
    let owner = unsafe {
        win::register_class(w!("ClippaQaActor"), Some(hang), IDC_ARROW, Default::default());
        CreateWindowExW(
            Default::default(),
            w!("ClippaQaActor"),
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
        )
        .unwrap()
    };
    let t = T { owner, log: String::new(), fails: 0, exe: String::new() };
    match a {
        ["hold", ms] => {
            let _g = ClipboardGuard::try_open(owner).unwrap();
            sleep(ms.parse().unwrap());
        }
        ["hold-then-write", ms] => {
            let g = ClipboardGuard::try_open(owner).unwrap();
            sleep(ms.parse().unwrap());
            _ = g.empty();
            _ = unsafe { SetClipboardData(CF_UNICODETEXT, Some(HANDLE(global(&text_bytes("newer text")).0))) };
        }
        ["write-slow", ms] => {
            if let Ok(g) = ClipboardGuard::try_open(owner) {
                _ = g.empty();
                sleep(ms.parse().unwrap());
                _ = unsafe { SetClipboardData(CF_UNICODETEXT, Some(HANDLE(global(&text_bytes("slow")).0))) };
                sleep(ms.parse().unwrap());
            }
        }
        ["noisy", seed, ms] => {
            let end = now_us() + ms.parse::<u64>().unwrap() * 1000;
            let mut s: u64 = seed.parse().unwrap();
            while now_us() < end {
                s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                if let Ok(_g) = ClipboardGuard::try_open(owner) {
                    sleep((s >> 33) % 12);
                }
                sleep((s >> 40) % 25);
            }
        }
        ["hung-owner", ms] => {
            t.put_text_as(owner, "owned by a hung app");
            sleep(ms.parse().unwrap()); // owns the clipboard, never pumps messages
        }
        ["handler-hang"] => {
            t.put_text_as(owner, "owner whose handler hangs");
            win::message_loop();
        }
        ["live-owner"] => {
            t.put_text_as(msg_window(w!("STATIC")), "owned by a healthy app");
            win::message_loop();
        }
        _ => return 2,
    }
    0
}
