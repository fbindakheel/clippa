//! Browser for the opt-in screenshot history.
use crate::config::Config;
use crate::gfx::*;
use crate::host::{self, Options, Style, View, WM_TARGET_LOST};
use crate::image::Image;
use crate::theme::{self, Theme};
use crate::ui::{Kind, Ui, glyph, id};
use crate::{clipboard, codec, output, resident, win, worker};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

enum Job {
    Edit(PathBuf),
    Copy(PathBuf),
    Show(PathBuf),
    Delete(PathBuf),
    Enable,
}
pub struct History {
    cfg: Config,
    files: Vec<PathBuf>,
    /// Decoded thumbnails; only for rows that have been visible.
    thumbs: HashMap<PathBuf, Option<Image>>,
    bmps: HashMap<PathBuf, ID2D1Bitmap>,
    want: mpsc::Sender<PathBuf>,
    got: mpsc::Receiver<(PathBuf, Option<Image>)>,
    asked: Vec<PathBuf>,
    jobs: Vec<Job>,
    note: Option<(String, u64)>,
    h: f32,
}
impl History {
    pub fn new(cfg: Config) -> History {
        let (want, rx) = mpsc::channel::<PathBuf>();
        let (tx, got) = mpsc::channel();
        std::thread::spawn(move || {
            for p in rx {
                let i = codec::load(&p, Some(360)).ok();
                if tx.send((p, i)).is_err() {
                    break;
                }
            }
        });
        History {
            cfg,
            files: output::history_list(),
            thumbs: HashMap::new(),
            bmps: HashMap::new(),
            want,
            got,
            asked: vec![],
            jobs: vec![],
            note: None,
            h: 0.0,
        }
    }
}
fn when(p: &std::path::Path) -> String {
    let n = p.file_stem().unwrap_or_default().to_string_lossy().to_string();
    let d: Vec<char> = n.chars().filter(|c| c.is_ascii_digit()).collect();
    if d.len() < 12 {
        return n;
    }
    let s = |a: usize, b: usize| d[a..b].iter().collect::<String>();
    format!("{}-{}-{}  {}:{}", s(0, 4), s(4, 6), s(6, 8), s(8, 10), s(10, 12))
}
impl View for History {
    fn theme(&self) -> Option<Theme> {
        Some(theme::resolve(self.cfg.theme))
    }
    fn frame(&mut self, ui: &mut Ui, (w, h): (f32, f32)) {
        let t = ui.t;
        while let Ok((p, i)) = self.got.try_recv() {
            self.asked.retain(|a| *a != p);
            self.thumbs.insert(p, i);
        }
        ui.p.rect(rf(0.0, 0.0, w, 52.0), t.side);
        ui.p.rect(rf(0.0, 51.0, w, 1.0), t.border);
        let head = match &self.note {
            Some((n, at)) if win::now_us() - at < 3_000_000 => n.clone(),
            _ => format!("{} screenshot{}", self.files.len(), if self.files.len() == 1 { "" } else { "s" }),
        };
        ui.label(&head, rf(20.0, 0.0, w - 40.0, 52.0), 13.5, SEMIBOLD, t.text);
        if self.files.is_empty() {
            let c = rf(w / 2.0 - 210.0, h / 2.0 - 70.0, 420.0, 30.0);
            ui.p.icon(glyph::HISTORY, rf(c.x, c.y - 46.0, c.w, 40.0), 28.0, t.dim);
            let (a, b) = if self.cfg.history {
                ("Nothing here yet", "New screenshots will show up here.")
            } else {
                ("History is off", "Turn it on to keep recent screenshots on this PC.")
            };
            ui.p.text(a, c, 16.0, SEMIBOLD, t.text, Align::Center);
            ui.p.text(b, rf(c.x, c.y + 28.0, c.w, 24.0), 13.0, REGULAR, t.dim, Align::Center);
            if !self.cfg.history
                && ui.button("Turn on history", rf(w / 2.0 - 70.0, c.y + 66.0, 140.0, 32.0), None, Kind::Primary)
            {
                self.jobs.push(Job::Enable);
            }
            return;
        }
        let view = rf(0.0, 52.0, w, h - 52.0);
        let sy = ui.begin_scroll("grid", view, self.h);
        let cols = ((w - 28.0) / 236.0).floor().max(1.0) as usize;
        let cw = (w - 28.0) / cols as f32;
        let ch = 186.0;
        for (i, f) in self.files.clone().into_iter().enumerate() {
            let r =
                rf(14.0 + (i % cols) as f32 * cw, view.y + 14.0 + (i / cols) as f32 * ch - sy, cw - 10.0, ch - 10.0);
            if r.b() < view.y || r.y > view.b() {
                continue;
            }
            let name = when(&f);
            let wid = id(&f.to_string_lossy());
            let inside = ui.mouse_in(r);
            let pic = rf(r.x, r.y, r.w, r.h - 30.0);
            let bar = rf(pic.r() - 108.0, pic.b() - 38.0, 102.0, 32.0);
            let over_bar = inside && bar.has(ui.st.input.mouse);
            let click = !over_bar && ui.behave(wid, pic, None).0;
            ui.p.rrect(r, 8.0, if inside { t.hover } else { t.card });
            ui.p.outline(r, 8.0, if ui.st.focus == wid && ui.st.show_focus { t.text } else { t.border }, 1.0);
            match self.thumbs.get(&f) {
                Some(Some(im)) => {
                    if !self.bmps.contains_key(&f)
                        && let Ok(b) = ui.p.bitmap(im)
                    {
                        self.bmps.insert(f.clone(), b);
                    }
                    if let Some(b) = self.bmps.get(&f) {
                        let a = pic.inset(8.0);
                        let k = (a.w / im.w as f32).min(a.h / im.h as f32).min(1.0);
                        let (dw, dh) = (im.w as f32 * k, im.h as f32 * k);
                        ui.p.image(b, rf(a.x + (a.w - dw) / 2.0, a.y + (a.h - dh) / 2.0, dw, dh), true);
                    }
                }
                Some(None) => ui.p.text("Cannot be read", pic, 12.0, REGULAR, t.dim, Align::Center),
                None => {
                    if !self.asked.contains(&f) {
                        self.asked.push(f.clone());
                        _ = self.want.send(f.clone());
                    }
                }
            }
            ui.label(&name, rf(r.x + 12.0, r.b() - 30.0, r.w - 24.0, 26.0), 12.0, REGULAR, t.dim);
            if inside {
                ui.p.rrect(bar, 7.0, t.card);
                ui.p.outline(bar, 7.0, t.border, 1.0);
                for (n, (tip, g)) in
                    [("Copy", glyph::COPY), ("Show in folder", glyph::FOLDER), ("Delete", glyph::DELETE)]
                        .into_iter()
                        .enumerate()
                {
                    if ui.icon_button(tip, rf(bar.x + 3.0 + n as f32 * 33.0, bar.y + 2.0, 30.0, 28.0), g, false) {
                        self.jobs.push(match n {
                            0 => Job::Copy(f.clone()),
                            1 => Job::Show(f.clone()),
                            _ => Job::Delete(f.clone()),
                        });
                    }
                }
            }
            if click {
                self.jobs.push(Job::Edit(f));
            }
        }
        ui.end_scroll();
        self.h = self.files.len().div_ceil(cols) as f32 * ch + 24.0;
        // Poll for thumbnails only while some are being decoded.
        ui.st.animating |= !self.asked.is_empty();
    }
    fn after(&mut self, h: HWND) {
        for j in std::mem::take(&mut self.jobs) {
            let mut say = None;
            match j {
                Job::Edit(p) => _ = win::spawn_self(&format!("--edit \"{}\"", p.display())),
                Job::Show(p) => output::reveal(&p),
                Job::Copy(p) => match codec::load(&p, None) {
                    Ok(i) => {
                        let r = worker::copy_async(&self.cfg, Arc::new(i), clipboard::FORCED).recv();
                        say = r.ok().map(|r| crate::toast::explain(&r).0);
                    }
                    Err(e) => say = Some(e.message()),
                },
                Job::Delete(p) => {
                    if output::recycle(&p) {
                        self.files.retain(|f| *f != p);
                        say = Some("Moved to the Recycle Bin".into());
                    }
                }
                Job::Enable => {
                    self.cfg = Config::load();
                    self.cfg.history = true;
                    if self.cfg.save().is_ok()
                        && let Some(h) = resident::find()
                    {
                        // SAFETY: private message to our own resident window.
                        unsafe { _ = PostMessageW(Some(h), resident::WM_RELOAD, WPARAM(0), LPARAM(0)) };
                    }
                }
            }
            self.note = say.map(|s| (s, win::now_us()));
            // SAFETY: repaint of our own window.
            unsafe { _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(h), None, false) };
        }
    }
    fn message(&mut self, _: HWND, m: u32, w: WPARAM, _: LPARAM) -> Option<LRESULT> {
        if m == WM_TARGET_LOST {
            self.bmps.clear();
        }
        if m == WM_ACTIVATE && w.0 != 0 {
            self.files = output::history_list();
        }
        None
    }
}
pub fn run() -> i32 {
    let cfg = Config::load();
    output::history_prune(&cfg);
    let o = Options {
        title: "Clippa history",
        class: w!("ClippaHistory"),
        size: (980.0, 660.0),
        min: (520.0, 380.0),
        style: Style::Normal,
        at: None,
        gpu: false,
    };
    host::run(Box::new(History::new(cfg.clone())), &cfg, o).is_err() as i32
}
