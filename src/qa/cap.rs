use clippa::capture::*;
use clippa::win::{Rect, now_us};
pub fn pct(v: &mut [u64]) -> String {
    v.sort_unstable();
    let g = |p: f64| v[((v.len() - 1) as f64 * p) as usize] as f64 / 1000.0;
    format!("p50 {:.1} / p95 {:.1} / max {:.1} ms (n={})", g(0.5), g(0.95), g(1.0), v.len())
}
/// Pixels are discarded immediately; nothing of the user's screen is stored or printed.
pub fn bench() -> i32 {
    let m = monitors();
    for x in &m {
        println!("monitor {:?} work {:?} scale {} hdr {:?}", x.rect, x.work, x.scale, x.hdr_white);
    }
    let all = virtual_bounds(&m);
    for (name, r) in
        [("all monitors", all), ("primary", m[0].rect), ("800x600", Rect::new(m[0].rect.x, m[0].rect.y, 800, 600))]
    {
        let mut v: Vec<u64> = (0..60)
            .map(|_| {
                let t = now_us();
                let f = grab(r, &m, false).unwrap();
                assert!(f.dib.w == r.w);
                now_us() - t
            })
            .collect();
        println!("gdi  {name} {}x{}: {}", r.w, r.h, pct(&mut v));
    }
    for x in &m {
        let mut v = vec![];
        let mut err = String::new();
        for _ in 0..10 {
            let t = now_us();
            match duplicate(x) {
                Ok(i) => {
                    assert_eq!((i.w as i32, i.h as i32), (x.rect.w, x.rect.h));
                    v.push(now_us() - t)
                }
                Err(e) => err = e.to_string(),
            }
        }
        println!("dxgi (cold session) {}: {} {err}", x.device, if v.is_empty() { "-".into() } else { pct(&mut v) });
    }
    println!("windows listed: {}", windows().len());
    0
}
/// Sequential captures with resource accounting.
pub fn soak(n: u32) -> i32 {
    use windows::Win32::System::Threading::*;
    let res = || unsafe {
        let mut h = 0;
        _ = GetProcessHandleCount(GetCurrentProcess(), &mut h);
        (h, GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS), mem().0)
    };
    let m = monitors();
    let all = virtual_bounds(&m);
    for _ in 0..5 {
        _ = grab(all, &m, true);
    }
    let a = res();
    let (mut v, mut bad) = (vec![], 0);
    for i in 0..n {
        let t = now_us();
        match grab(all, &m, i % 2 == 0) {
            Ok(f) => {
                let c = f.crop(Rect::new(all.x + (i % 500) as i32, all.y + 300, 640, 480));
                bad += (c.w != 640) as u32
            }
            Err(_) => bad += 1,
        }
        v.push(now_us() - t);
    }
    let b = res();
    let ok = bad == 0 && b.0 <= a.0 + 5 && b.1 <= a.1 + 2 && b.2 < a.2 + 3_000_000;
    println!(
        "[{}] {n} sequential full-desktop captures: {bad} failed; {}; handles {}→{}, GDI {}→{}, private bytes {:.1}→{:.1} MB",
        if ok { "PASS" } else { "FAIL" },
        pct(&mut v),
        a.0,
        b.0,
        a.1,
        b.1,
        a.2 as f64 / 1e6,
        b.2 as f64 / 1e6
    );
    !ok as i32
}
pub fn mem() -> (usize, usize) {
    use windows::Win32::System::{ProcessStatus::*, Threading::GetCurrentProcess};
    let mut c = PROCESS_MEMORY_COUNTERS_EX::default();
    unsafe { _ = GetProcessMemoryInfo(GetCurrentProcess(), &mut c as *mut _ as _, size_of_val(&c) as u32) };
    (c.PrivateUsage, c.PeakWorkingSetSize)
}
