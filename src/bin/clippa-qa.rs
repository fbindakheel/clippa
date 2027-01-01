//! Developer-only measurement and regression harness. Not shipped.
//! Clipboard suites run on a private window station, which has its own clipboard, so the
//! clipboard of the signed-in user is never read or written. Every other suite, and every process
//! it starts, is barred from opening a clipboard at all.
#[path = "../qa/cap.rs"]
mod cap;
#[path = "../qa/clip.rs"]
mod clip;
#[path = "../qa/e2e.rs"]
mod e2e;
#[path = "../qa/shots.rs"]
mod shots;

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let s: Vec<&str> = a.iter().map(|s| s.as_str()).collect();
    match s.first() {
        Some(&"clip") => {}
        // These open a clipboard, so they must be on the private station.
        Some(&("clip-inner" | "actor")) => clip::require_private_station(),
        // SAFETY: first statement that matters in main; no other thread exists yet.
        _ => unsafe { std::env::set_var(clippa::clipboard::BLOCK_ENV, "1") },
    }
    let code = match s.as_slice() {
        ["clip", rest @ ..] => clip::launch(rest),
        ["clip-inner", out, rest @ ..] => clip::inner(out, rest),
        ["actor", rest @ ..] => clip::actor(rest),
        ["capture-bench"] => cap::bench(),
        ["capture-soak", n] => cap::soak(n.parse().unwrap()),
        ["shots", dir] => shots::run(dir),
        ["e2e"] => e2e::run(None),
        ["e2e", shots] => e2e::run(Some(shots)),
        ["overlay-latency", n] => e2e::latency(n.parse().unwrap()),
        ["windows", dir] => e2e::windows(dir),
        ["many", n] => e2e::many(n.parse().unwrap()),
        ["ocr"] => {
            let t = clippa::win::now_us();
            match clippa::system::ocr(&shots::sample()) {
                Ok(s) => {
                    let hit =
                        ["Northwind", "Invoice 4472", "Alan Turing", "4111"].iter().filter(|w| s.contains(**w)).count();
                    println!(
                        "[{}] OCR found {hit} of 4 expected strings in {} ms",
                        if hit == 4 { "PASS" } else { "FAIL" },
                        (clippa::win::now_us() - t) / 1000
                    );
                    if hit < 4 {
                        println!("{s}");
                    }
                    (hit < 4) as i32
                }
                Err(e) => {
                    println!("[FAIL] OCR: {e}");
                    1
                }
            }
        }
        ["update"] => {
            println!(
                "{}",
                match clippa::system::check_update() {
                    Ok(clippa::system::Update::NotPublic) =>
                        "[PASS] update check: repository is private, reported as such".to_string(),
                    Ok(clippa::system::Update::Current) => "[PASS] update check: current".into(),
                    Ok(clippa::system::Update::Available(v)) => format!("[PASS] update check: {v}"),
                    Err(e) => format!("[FAIL] {e}"),
                }
            );
            0
        }
        ["resident"] => e2e::resident(),
        _ => {
            eprintln!("usage: clippa-qa clip <all|alternate N|contention|faults|formats|hung>");
            2
        }
    };
    std::process::exit(code);
}
