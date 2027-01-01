#![deny(clippy::undocumented_unsafe_blocks)]
#![windows_subsystem = "windows"]
use clippa::*;

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(dispatch(&a));
}

fn dispatch(a: &[String]) -> i32 {
    let get = |k: &str| a.iter().position(|x| x == k).and_then(|i| a.get(i + 1)).map(|s| s.as_str());
    let has = |k: &str| a.iter().any(|x| x == k);
    match a.first().map(|s| s.as_str()) {
        None => resident::run(false),
        Some("--background") => resident::run(true),
        Some("--clipboard-helper") => clipboard::helper_main(a.get(1).map_or("", |s| s)),
        Some("--capture") => match a.get(1).and_then(|s| worker::What::parse(s)) {
            Some(w) => worker::run(
                w,
                get("--delay").and_then(|s| s.parse().ok()).unwrap_or(0).min(60),
                has("--ocr"),
                get("--t0").and_then(|s| s.parse().ok()),
            ),
            None => usage(),
        },
        Some("--settings") => settings::run(get("--page")),
        Some("--history") => history::run(),
        Some("--open") => editor::open_dialog(),
        Some("--edit") => match a.get(1) {
            Some(p) => editor::open_file(p.as_ref()),
            None => usage(),
        },
        Some("--quit") => {
            if let Some(h) = resident::find() {
                // SAFETY: posts a private message to our own resident window.
                unsafe {
                    _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                        Some(h),
                        resident::WM_QUIT_APP,
                        Default::default(),
                        Default::default(),
                    );
                }
            }
            0
        }
        _ => usage(),
    }
}

fn usage() -> i32 {
    win::error_box(
        "Usage:\n\nclippa\nclippa --capture region|freeform|window|monitor|fullscreen|active|all|repeat [--delay seconds] [--ocr]\nclippa --edit file\nclippa --open\nclippa --history\nclippa --settings\nclippa --quit",
    );
    2
}
