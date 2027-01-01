//! One capture, one process: grab, select, copy, preview, exit.
use crate::capture::{self, Frame, WindowInfo};
use crate::clipboard::{self, Report, Retry, Status};
use crate::config::{self, Config};
use crate::image::Image;
use crate::overlay::{self, Action, Mode, Picked, Selection};
use crate::toast::{self, Next};
use crate::win::{self, Handle, Rect, now_us};
use crate::{editor, gfx, output, pin, system};
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::time::Duration;
use windows::Win32::Foundation::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum What {
    Overlay(Mode),
    Fullscreen,
    ActiveWindow,
    All,
    Repeat,
}
impl What {
    pub fn parse(s: &str) -> Option<What> {
        Some(match s {
            "region" => What::Overlay(Mode::Region),
            "freeform" => What::Overlay(Mode::Freeform),
            "window" => What::Overlay(Mode::Window),
            "monitor" => What::Overlay(Mode::Monitor),
            "fullscreen" => What::Fullscreen,
            "active" => What::ActiveWindow,
            "all" => What::All,
            "repeat" => What::Repeat,
            _ => return None,
        })
    }
}

/// Exit codes the resident process understands.
pub const EXIT_OK: i32 = 0;
pub const EXIT_CANCELLED: i32 = 10;
pub const EXIT_BUSY: i32 = 11;

fn overlay_lock() -> Option<Handle> {
    let n = win::wide(format!("Local\\Clippa-overlay-{}", config::instance_key()));
    // SAFETY: valid NUL-terminated name.
    unsafe {
        let h = Handle(CreateMutexW(None, false, PCWSTR(n.as_ptr())).ok()?);
        if WaitForSingleObject(h.0, 0) != WAIT_TIMEOUT {
            return Some(h);
        }
        // Another overlay is open. Normally the shortcut is simply ignored, but one that hangs
        // must not block screenshots for good.
        let w = FindWindowW(overlay::CLASS, None).ok()?;
        if !IsHungAppWindow(w).as_bool() {
            return None;
        }
        let p = Handle(OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, false, win::window_pid(w)).ok()?);
        TerminateProcess(p.0, 12).ok()?;
        WaitForSingleObject(p.0, 2000);
        (WaitForSingleObject(h.0, 500) != WAIT_TIMEOUT).then_some(h)
    }
}

pub fn run(what: What, delay: u32, ocr: bool, t0: Option<u64>) -> i32 {
    let started = now_us();
    let t0 = t0.unwrap_or(started);
    let cfg = Config::load();
    if delay > 0 && !toast::countdown(&cfg, delay) {
        return EXIT_CANCELLED;
    }
    let lock = match what {
        What::Overlay(_) => match overlay_lock() {
            Some(l) => Some(l),
            None => return EXIT_BUSY,
        },
        _ => None,
    };
    if matches!(what, What::Overlay(_)) {
        // Loading text rendering takes as long as grabbing the screen, so do both at once.
        std::thread::spawn(gfx::warm_up);
    }
    let mons = capture::monitors();
    let all = capture::virtual_bounds(&mons);
    // Window geometry must be sampled together with the picture, before anything of ours appears.
    let wins = capture::windows();
    let (area, mode) = match what {
        What::Overlay(_) => (all, "region"),
        What::All => (all, "all"),
        What::Fullscreen => (capture::monitor_at(&mons, capture::cursor_pos()).map_or(all, |m| m.rect), "screen"),
        What::ActiveWindow => match capture::active_window() {
            Some(w) => (w.rect.intersect(&all), "window"),
            None => (capture::monitor_at(&mons, capture::cursor_pos()).map_or(all, |m| m.rect), "screen"),
        },
        What::Repeat => match config::load_last_region().map(|r| r.intersect(&all)).filter(|r| !r.is_empty()) {
            Some(r) => (r, "region"),
            None => return run(What::Overlay(Mode::Region), 0, ocr, Some(t0)),
        },
    };
    let g0 = now_us();
    let frame = match capture::grab(area, &mons, cfg.include_cursor) {
        Ok(f) => f,
        Err(e) => {
            toast::message(&cfg, "The screen could not be captured", &e.message());
            return 1;
        }
    };
    let grabbed = now_us();
    let (img, action, mode, confirmed) = match what {
        What::Overlay(m) => {
            let r = overlay::run(&frame, &mons, &wins, &cfg, m);
            drop(lock);
            let (picked, stats) = match r {
                Ok(r) => r,
                Err(e) => {
                    toast::message(&cfg, "The selection overlay could not open", &e.message());
                    return 1;
                }
            };
            let mut p = stats.paints;
            p.sort_unstable();
            config::log(
                &cfg,
                &format!(
                    "overlay visible={:.1}ms (process start {:.1}, grab {:.1} via {}), paints={} p50={}us p99={}us",
                    (stats.ready_us - t0) as f64 / 1e3,
                    (started - t0) as f64 / 1e3,
                    (grabbed - g0) as f64 / 1e3,
                    frame.backend,
                    p.len(),
                    p.get(p.len() / 2).unwrap_or(&0),
                    p.get(p.len() * 99 / 100).unwrap_or(&0),
                ),
            );
            let Some(p) = picked else { return EXIT_CANCELLED };
            let confirmed = now_us();
            let Some((img, mode)) = extract(&frame, &wins, &p) else { return EXIT_CANCELLED };
            (img, p.action, mode, confirmed)
        }
        _ => (frame.crop(area), Action::Default, mode, grabbed),
    };
    let at = capture::cursor_pos();
    let blank = frame.blank;
    drop(frame);
    drop(wins);
    if img.w == 0 || img.h == 0 {
        return EXIT_CANCELLED;
    }
    if cfg.capture_sound {
        system::play_shutter();
    }
    let action = if ocr {
        Action::Ocr
    } else if action == Action::Default && cfg.open_editor {
        Action::Edit
    } else {
        action
    };
    finish(&cfg, Arc::new(img), action, mode, at, blank, confirmed, t0)
}

fn extract(f: &Frame, wins: &[WindowInfo], p: &Picked) -> Option<(Image, &'static str)> {
    Some(match &p.sel {
        Selection::Region(r) => {
            config::save_last_region(*r);
            (f.crop(*r), "region")
        }
        Selection::Freeform(pts) => {
            let bb = pts.iter().fold(Rect::default(), |a, q| a.union(&Rect::new(q.0, q.1, 1, 1))).intersect(&f.rect());
            let mut i = f.crop(bb);
            let local: Vec<_> = pts.iter().map(|q| (q.0 - bb.x, q.1 - bb.y)).collect();
            i.mask_polygon(&local);
            (i, "freeform")
        }
        Selection::Window(i) => (capture::window_image(f, wins, wins.get(*i)?), "window"),
        Selection::Monitor(r) => (f.crop(*r), "screen"),
        Selection::All => (f.crop(f.rect()), "all"),
    })
}

/// Copies on a separate thread so that nothing on screen waits for the clipboard.
pub fn copy_async(cfg: &Config, img: Arc<Image>, retry: Retry) -> mpsc::Receiver<Report> {
    // Taken now, when the user asked: anything copied later is newer and must win.
    let baseline = clipboard::sequence();
    let privacy = cfg.privacy();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || _ = tx.send(clipboard::copy_image(&img, baseline, privacy, retry)));
    rx
}

#[derive(Default, Clone)]
pub struct Saved {
    pub file: Option<PathBuf>,
    pub history: Option<PathBuf>,
    pub error: Option<String>,
}

#[allow(clippy::too_many_arguments)]
fn finish(
    cfg: &Config,
    img: Arc<Image>,
    action: Action,
    mode: &'static str,
    at: (i32, i32),
    blank: bool,
    confirmed: u64,
    t0: u64,
) -> i32 {
    if action == Action::Ocr {
        return ocr_and_report(cfg, &img, at);
    }
    let copy = (cfg.auto_copy && action == Action::Default) || action == Action::Copy;
    let rx = copy.then(|| copy_async(cfg, img.clone(), clipboard::AUTO));
    // Encoding for disk never delays the clipboard.
    let saver = {
        let (cfg, img) = (cfg.clone(), img.clone());
        std::thread::spawn(move || {
            let mut s = Saved { history: output::history_add(&cfg, &img), ..Default::default() };
            if cfg.auto_save && action != Action::Save {
                match output::save_auto(&cfg, &img, mode) {
                    Ok(p) => s.file = Some(p),
                    Err(e) => s.error = Some(e),
                }
            }
            s
        })
    };
    let first = rx.as_ref().and_then(|r| r.recv_timeout(Duration::from_millis(250)).ok());
    if let Some(r) = &first {
        log_copy(cfg, r, &img, confirmed, t0);
    }
    match action {
        Action::Edit => {
            let s = saver.join().unwrap_or_default();
            return editor::run(cfg, &img, s.file);
        }
        Action::Pin => {
            _ = saver.join();
            return pin::run(cfg, img, at);
        }
        Action::Save => {
            _ = saver.join();
            let r = output::save_as(HWND::default(), cfg, &img, mode);
            return match r {
                Ok(Some(p)) => {
                    toast::message(cfg, "Screenshot saved", &p.display().to_string());
                    EXIT_OK
                }
                Ok(None) => EXIT_CANCELLED,
                Err(e) => {
                    toast::message(cfg, "The screenshot could not be saved", &e);
                    1
                }
            };
        }
        _ => {}
    }
    let pending = if first.is_none() { rx } else { None };
    let bad = first.as_ref().is_some_and(|r| r.status != Status::Ok) || pending.is_some() || blank;
    if cfg.show_preview || bad {
        let next = toast::preview(cfg, img.clone(), mode, at, first, pending, saver, blank);
        return match next {
            Next::Edit(p) => editor::run(cfg, &img, p),
            Next::Pin => pin::run(cfg, img, at),
            Next::Ocr => ocr_and_report(cfg, &img, at),
            Next::None => EXIT_OK,
        };
    }
    if let Ok(Saved { error: Some(e), .. }) = saver.join() {
        toast::message(cfg, "The screenshot could not be saved", &e);
    }
    EXIT_OK
}

pub fn log_copy(cfg: &Config, r: &Report, img: &Image, confirmed: u64, t0: u64) {
    config::log(
        cfg,
        &format!(
            "copy {:?} {}x{} available={:.1}ms after confirm ({:.1}ms after trigger), attempts={}, lock held {}us, holder={:?}, code={:#x}",
            r.status,
            img.w,
            img.h,
            (now_us() - confirmed) as f64 / 1e3,
            (now_us() - t0) as f64 / 1e3,
            r.attempts,
            r.held_us,
            r.holder,
            r.hresult
        ),
    );
}

pub fn ocr_and_report(cfg: &Config, img: &Image, _at: (i32, i32)) -> i32 {
    let baseline = clipboard::sequence();
    let (title, body) = match system::ocr(img) {
        Ok(t) if t.trim().is_empty() => ("No text found".to_string(), "Try selecting a larger area.".to_string()),
        Ok(t) => {
            let r = clipboard::copy_text(&t, baseline, cfg.privacy());
            if r.status == Status::Ok {
                (format!("Copied {} characters of text", t.chars().filter(|c| !c.is_control()).count()), t)
            } else {
                (toast::explain(&r).0, "The recognised text was not copied. Capture it again to retry.".into())
            }
        }
        Err(e) => ("Text recognition is unavailable".into(), e),
    };
    toast::message(cfg, &title, &body);
    EXIT_OK
}
