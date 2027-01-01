//! Settings window. Changes apply immediately: saved to disk, then the resident process reloads.
use crate::config::{self, Config, FileFormat, Hotkey, ThemeChoice, Value};
use crate::gfx::*;
use crate::host::{self, Options, Style, View};
use crate::resident::{self, SLOTS, slot_keys};
use crate::system::{self, Autostart, Update};
use crate::theme::{self, Theme};
use crate::ui::{Kind, Ui, glyph, id};
use crate::{capture, clipboard, output, win};
use std::sync::mpsc;
use windows::Win32::Foundation::*;
use windows::Win32::System::ProcessStatus::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

const PAGES: [(&str, &str, char); 10] = [
    ("general", "General", glyph::SETTINGS),
    ("capture", "Capture", glyph::CAMERA),
    ("shortcuts", "Keyboard shortcuts", glyph::KEYBOARD),
    ("clipboard", "Clipboard", glyph::CLIPBOARD),
    ("editor", "Editor", glyph::EDIT),
    ("history", "Screenshot history", glyph::HISTORY),
    ("appearance", "Appearance", glyph::PALETTE),
    ("performance", "Performance", glyph::SPEED),
    ("diagnostics", "Diagnostics", glyph::PULSE),
    ("about", "About and updates", glyph::INFO),
];

enum Job {
    Browse,
    OpenFolder,
    History,
    ClearHistory,
    Report,
    Update,
    Url(&'static str),
}
pub struct Settings {
    cfg: Config,
    page: usize,
    hwnd: HWND,
    content_h: f32,
    auto: Autostart,
    failed: u32,
    running: bool,
    suspended: bool,
    changed: bool,
    jobs: Vec<Job>,
    diag: Vec<(String, String)>,
    perf: Vec<(String, String)>,
    update: Option<String>,
    rx: Option<mpsc::Receiver<String>>,
    error: Option<String>,
}

/// Vertical layout cursor for setting rows.
struct Flow {
    x: f32,
    y: f32,
    w: f32,
}
impl Flow {
    fn head(&mut self, ui: &mut Ui, s: &str) {
        self.y += 10.0;
        ui.label(s, rf(self.x + 2.0, self.y, self.w, 22.0), 12.5, SEMIBOLD, ui.t.dim);
        self.y += 28.0;
    }
    /// Card with title and description; returns the area for the control.
    fn row(&mut self, ui: &mut Ui, title: &str, desc: &str, control: f32) -> RectF {
        let t = ui.t;
        let tw = self.w - control - 44.0;
        let dh = if desc.is_empty() { 0.0 } else { fx().measure(desc, 12.0, REGULAR, tw).1 };
        let h = if desc.is_empty() { 46.0 } else { (34.0 + dh + 12.0).max(56.0) };
        let r = rf(self.x, self.y, self.w, h);
        ui.p.rrect(r, 8.0, t.card);
        ui.p.outline(r, 8.0, t.border, 1.0);
        if desc.is_empty() {
            ui.label(title, rf(r.x + 16.0, r.y, tw, h), 13.5, REGULAR, t.text);
        } else {
            ui.label(title, rf(r.x + 16.0, r.y + 10.0, tw, 20.0), 13.5, REGULAR, t.text);
            ui.p.para(desc, rf(r.x + 16.0, r.y + 32.0, tw, dh + 2.0), 12.0, t.dim);
        }
        self.y += h + 6.0;
        rf(r.r() - control - 16.0, r.y + (h - 32.0) / 2.0, control, 32.0)
    }
    fn toggle(&mut self, ui: &mut Ui, title: &str, desc: &str, v: &mut bool) -> bool {
        let r = self.row(ui, title, desc, 44.0);
        ui.toggle(title, r, v)
    }
    #[allow(clippy::too_many_arguments)]
    fn slider(&mut self, ui: &mut Ui, title: &str, desc: &str, v: &mut i32, lo: i32, hi: i32, unit: &str) -> bool {
        let r = self.row(ui, title, desc, 230.0);
        ui.p.text(&format!("{v}{unit}"), rf(r.r() - 62.0, r.y, 62.0, r.h), 12.5, REGULAR, ui.t.dim, Align::Right);
        ui.slider(title, rf(r.x, r.y, r.w - 66.0, r.h), v, lo, hi)
    }
    fn note(&mut self, ui: &mut Ui, icon: char, c: Color, s: &str) {
        let t = ui.t;
        let h = fx().measure(s, 12.5, REGULAR, self.w - 62.0).1 + 22.0;
        let r = rf(self.x, self.y, self.w, h);
        ui.p.rrect(r, 8.0, c.a(0.10));
        ui.p.outline(r, 8.0, c.a(0.35), 1.0);
        ui.p.icon(icon, rf(r.x + 14.0, r.y + 9.0, 18.0, 20.0), 14.0, c);
        ui.p.para(s, rf(r.x + 44.0, r.y + 11.0, r.w - 62.0, h), 12.5, t.text);
        self.y += h + 6.0;
    }
    fn pair(&mut self, ui: &mut Ui, k: &str, v: &str) {
        let t = ui.t;
        let h = (fx().measure(v, 12.5, REGULAR, self.w - 250.0).1 + 14.0).max(32.0);
        ui.label(k, rf(self.x + 16.0, self.y, 210.0, 32.0), 12.5, REGULAR, t.dim);
        ui.p.para(v, rf(self.x + 234.0, self.y + 7.0, self.w - 250.0, h), 12.5, t.text);
        self.y += h;
        ui.p.rect(rf(self.x + 16.0, self.y, self.w - 32.0, 1.0), t.border.a(0.6));
        self.y += 1.0;
    }
}

impl Settings {
    pub fn new(cfg: Config, page: usize) -> Settings {
        let mut s = Settings {
            cfg,
            page: page.min(PAGES.len() - 1),
            hwnd: HWND::default(),
            content_h: 0.0,
            auto: system::autostart(),
            failed: 0,
            running: false,
            suspended: false,
            changed: false,
            jobs: vec![],
            diag: vec![],
            perf: vec![],
            update: None,
            rx: None,
            error: None,
        };
        s.refresh();
        s.enter();
        s
    }
    fn refresh(&mut self) {
        self.running = false;
        self.failed = 0;
        if let Some(h) = resident::find() {
            let mut r = 0usize;
            // SAFETY: bounded query of our own resident window.
            self.running = unsafe {
                SendMessageTimeoutW(
                    h,
                    resident::WM_QUERY_FAILED,
                    WPARAM(0),
                    LPARAM(0),
                    SMTO_ABORTIFHUNG,
                    200,
                    Some(&mut r),
                )
            }
            .0 != 0;
            self.failed = r as u32;
        }
    }
    fn enter(&mut self) {
        match PAGES[self.page].0 {
            "diagnostics" => self.diag = diagnostics(&self.cfg, self.running.then_some(self.failed)),
            "performance" => self.perf = performance(),
            "general" => self.auto = system::autostart(),
            _ => {}
        }
    }
    fn general(&mut self, ui: &mut Ui, f: &mut Flow) {
        if !self.running {
            f.note(
                ui,
                glyph::WARNING,
                ui.t.warn,
                "Clippa is not running in the background, so shortcuts are off. Start clippa.exe to turn them on.",
            );
        }
        let mut on = self.auto == Autostart::On;
        let d = match self.auto {
            Autostart::DisabledByUser => "Turned off in Task Manager or Windows Settings. Turn it back on there.",
            Autostart::OtherPath => "Another copy of Clippa is registered. Turning this on switches to this copy.",
            _ => "Runs quietly in the notification area.",
        };
        if f.toggle(ui, "Start with Windows", d, &mut on) && self.auto != Autostart::DisabledByUser {
            if let Err(e) = system::set_autostart(on) {
                self.error = Some(format!("Autostart could not be changed: {}", e.message()));
            }
            self.auto = system::autostart();
        }
        f.head(ui, "After a capture");
        self.changed |= f.toggle(
            ui,
            "Show a preview",
            "A small notice with quick actions. It never takes focus and never appears in screenshots.",
            &mut self.cfg.show_preview,
        );
        if self.cfg.show_preview {
            self.changed |= f.slider(ui, "Hide the preview after", "", &mut self.cfg.preview_seconds, 2, 30, " s");
        }
        self.changed |= f.toggle(ui, "Play a sound", "", &mut self.cfg.capture_sound);
        f.head(ui, "Saving");
        self.changed |=
            f.toggle(ui, "Save every screenshot", "Writes a file in addition to copying.", &mut self.cfg.auto_save);
        let folder = self.cfg.folder().display().to_string();
        let r = f.row(ui, "Folder", &folder, 190.0);
        if ui.button("Browse…", rf(r.x, r.y, 90.0, 32.0), None, Kind::Normal) {
            self.jobs.push(Job::Browse);
        }
        if ui.button("Open", rf(r.x + 98.0, r.y, 92.0, 32.0), None, Kind::Normal) {
            self.jobs.push(Job::OpenFolder);
        }
        let t =
            SYSTEMTIME { wYear: 2027, wMonth: 1, wDay: 31, wHour: 14, wMinute: 5, wSecond: 9, ..Default::default() };
        let ext = self.cfg.file_format.codec().ext();
        let d = format!(
            "Example: {}.{ext}\nAvailable: {{yyyy}} {{MM}} {{dd}} {{HH}} {{mm}} {{ss}} {{ms}} {{mode}} {{w}} {{h}}",
            output::expand(&self.cfg.file_pattern, &t, "region", 1280, 720)
        );
        let r = f.row(ui, "File name", &d, 250.0);
        self.changed |= ui.text_field("File name pattern", r, &mut self.cfg.file_pattern, "Screenshot");
        let r = f.row(ui, "Format", "", 260.0);
        let mut i = self.cfg.file_format as usize;
        if ui.segmented("Format", r, FileFormat::NAMES, &mut i) {
            self.cfg.file_format = FileFormat::ALL[i];
            self.changed = true;
        }
        if self.cfg.file_format == FileFormat::Jpeg {
            self.changed |= f.slider(ui, "JPEG quality", "", &mut self.cfg.jpeg_quality, 10, 100, "%");
        }
    }
    fn capture(&mut self, ui: &mut Ui, f: &mut Flow) {
        let c = &mut self.cfg;
        f.head(ui, "Selecting");
        self.changed |= f.toggle(ui, "Adjust before copying", "Keeps the selection open with handles until you press Enter. When off, releasing the mouse copies at once; hold Shift to adjust just that one.", &mut c.adjust_before_copy);
        self.changed |= f.toggle(
            ui,
            "Magnifier",
            "Shows enlarged pixels, coordinates and color at the pointer.",
            &mut c.show_loupe,
        );
        self.changed |= f.toggle(ui, "Guide lines", "", &mut c.show_guides);
        self.changed |= f.slider(ui, "Dim the screen", "", &mut c.dim_percent, 0, 80, "%");
        f.head(ui, "Picture");
        self.changed |= f.toggle(ui, "Include the mouse pointer", "", &mut c.include_cursor);
        self.changed |= f.slider(ui, "Delayed capture waits", "", &mut c.delay_seconds, 1, 30, " s");
    }
    fn shortcuts(&mut self, ui: &mut Ui, f: &mut Flow) {
        if self.failed & 1 == 1 && self.cfg.key_region.show() == "Win+Shift+S" {
            f.note(ui, glyph::WARNING, ui.t.warn, "Windows reserves Win+Shift+S for Snipping Tool, so Clippa cannot register it the normal way. Use Print Screen or another shortcut, or turn on the option below to let Clippa answer it while it is running.");
        }
        let r = f.toggle(
            ui,
            "Use reserved shortcuts",
            "Lets Clippa answer a shortcut that Windows keeps for itself, such as Win+Shift+S. This watches key presses for that one combination only; nothing is recorded and no system setting is changed. Some anti-cheat software dislikes keyboard hooks, so leave it off if a game complains.",
            &mut self.cfg.override_reserved,
        );
        self.changed |= r;
        if system::printscreen_opens_snipping() != Some(false)
            && [self.cfg.key_region, self.cfg.key_region_alt].iter().any(|k| k.show() == "PrtSc")
        {
            let r = f.row(ui, "Print Screen and Snipping Tool", "If Print Screen still opens Snipping Tool, turn off “Use the Print screen key to open screen capture” in Windows.", 130.0);
            if ui.button("Open setting", r, None, Kind::Normal) {
                self.jobs.push(Job::Url("ms-settings:easeofaccess-keyboard"));
            }
        }
        f.head(ui, "Shortcuts");
        let mut keys = slot_keys(&self.cfg);
        for i in 0..SLOTS.len() {
            let taken = self.failed >> i & 1 == 1 && !keys[i].is_none();
            let dup = !keys[i].is_none() && keys[..i].contains(&keys[i]);
            let d = if dup {
                "Already used above."
            } else if taken {
                "In use by Windows or another app. Pick a different one."
            } else {
                ""
            };
            let r = f.row(ui, SLOTS[i].0, d, 190.0);
            if taken || dup {
                ui.p.icon(glyph::WARNING, rf(r.x - 26.0, r.y, 20.0, r.h), 14.0, ui.t.warn);
            }
            if ui.hotkey_field(SLOTS[i].0, r, &mut keys[i]) {
                let c = &mut self.cfg;
                *[
                    &mut c.key_region,
                    &mut c.key_region_alt,
                    &mut c.key_active_window,
                    &mut c.key_fullscreen,
                    &mut c.key_repeat,
                    &mut c.key_window,
                    &mut c.key_monitor,
                    &mut c.key_all,
                    &mut c.key_freeform,
                    &mut c.key_delayed,
                    &mut c.key_ocr,
                ][i] = keys[i];
                self.changed = true;
            }
        }
        f.note(ui, glyph::INFO, ui.t.dim, "Click a shortcut and press the new keys. Backspace clears it. While selecting: Enter confirms, Esc cancels, Ctrl+C copies, Ctrl+S saves, arrows move by one pixel.");
        if ui.button("Restore defaults", rf(f.x, f.y + 4.0, 140.0, 32.0), None, Kind::Normal) {
            let d = Config::default();
            let c = &mut self.cfg;
            (c.key_region, c.key_region_alt, c.key_active_window, c.key_fullscreen, c.key_repeat) =
                (d.key_region, d.key_region_alt, d.key_active_window, d.key_fullscreen, d.key_repeat);
            (c.key_window, c.key_monitor, c.key_all, c.key_freeform, c.key_delayed, c.key_ocr) =
                (Hotkey::NONE, Hotkey::NONE, Hotkey::NONE, Hotkey::NONE, Hotkey::NONE, Hotkey::NONE);
            self.changed = true;
        }
        f.y += 44.0;
    }
    fn clipboard(&mut self, ui: &mut Ui, f: &mut Flow) {
        let c = &mut self.cfg;
        self.changed |= f.toggle(
            ui,
            "Copy every screenshot",
            "As PNG and bitmap, so it pastes into any app, even after Clippa closes.",
            &mut c.auto_copy,
        );
        f.head(ui, "Privacy");
        self.changed |= f.toggle(
            ui,
            "Keep screenshots off the cloud clipboard",
            "Windows will not sync them to your other devices.",
            &mut c.keep_out_of_cloud,
        );
        self.changed |= f.toggle(
            ui,
            "Keep screenshots out of clipboard history",
            "They will not appear in Win+V.",
            &mut c.keep_out_of_history,
        );
        f.head(ui, "How Clippa treats the clipboard");
        f.note(ui, glyph::INFO, ui.t.dim, "The picture is fully prepared first, then the clipboard is opened for a few milliseconds by a separate process that ends right after. If another app is holding the clipboard, Clippa retries for 1.5 seconds, never overwrites something you copied later, and keeps the screenshot so you can retry or save it.");
    }
    fn editor(&mut self, ui: &mut Ui, f: &mut Flow) {
        self.changed |= f.toggle(
            ui,
            "Open the editor after each capture",
            "The screenshot goes to the editor instead of the clipboard preview.",
            &mut self.cfg.open_editor,
        );
        self.changed |= f.slider(
            ui,
            "Default thickness",
            "The editor also remembers your last color and thickness.",
            &mut self.cfg.editor_stroke,
            1,
            24,
            " px",
        );
        f.note(ui, glyph::INFO, ui.t.dim, "To hide passwords or personal data, use Redact. It replaces the pixels for good. Blur and pixelate are for looks: with enough effort, text under them can sometimes be guessed.");
    }
    fn history(&mut self, ui: &mut Ui, f: &mut Flow) {
        self.changed |= f.toggle(
            ui,
            "Keep a history",
            "Off by default. Screenshots are stored as PNG files in your user folder, only on this PC.",
            &mut self.cfg.history,
        );
        if self.cfg.history {
            self.changed |= f.slider(ui, "Keep at most", "", &mut self.cfg.history_items, 5, 500, "");
            self.changed |= f.slider(ui, "Delete after", "", &mut self.cfg.history_days, 1, 365, " days");
        }
        if ui.button("Open history", rf(f.x, f.y + 6.0, 140.0, 32.0), Some(glyph::HISTORY), Kind::Normal) {
            self.jobs.push(Job::History);
        }
        if ui.button("Delete all", rf(f.x + 148.0, f.y + 6.0, 120.0, 32.0), Some(glyph::DELETE), Kind::Danger) {
            self.jobs.push(Job::ClearHistory);
        }
        f.y += 46.0;
    }
    fn appearance(&mut self, ui: &mut Ui, f: &mut Flow) {
        let r = f.row(ui, "Theme", "Windows high contrast themes are always respected.", 270.0);
        let mut i = self.cfg.theme as usize;
        if ui.segmented("Theme", r, ThemeChoice::NAMES, &mut i) {
            self.cfg.theme = ThemeChoice::ALL[i];
            self.changed = true;
            if !self.hwnd.is_invalid() {
                host::refresh_theme(self.hwnd);
            }
        }
        if f.toggle(ui, "Animations", "Also off when Windows animation effects are off.", &mut self.cfg.animations) {
            self.changed = true;
            ui.st.animations = self.cfg.animations && host::animations_enabled();
        }
    }
    fn performance(&mut self, ui: &mut Ui, f: &mut Flow) {
        f.head(ui, "Background process, right now");
        for (k, v) in self.perf.clone() {
            f.pair(ui, &k, &v);
        }
        f.y += 10.0;
        if ui.button("Refresh", rf(f.x, f.y, 110.0, 32.0), Some(glyph::RETRY), Kind::Normal) {
            self.perf = performance();
        }
        f.y += 44.0;
        f.note(ui, glyph::INFO, ui.t.dim, "Only the tray icon and shortcuts stay in memory. Each capture, the editor and this window run as separate processes that give everything back to Windows when they close. Nothing runs on a timer while idle, and there is nothing to tune.");
    }
    fn diagnostics(&mut self, ui: &mut Ui, f: &mut Flow) {
        for (k, v) in self.diag.clone() {
            f.pair(ui, &k, &v);
        }
        f.y += 10.0;
        if ui.button("Refresh", rf(f.x, f.y, 110.0, 32.0), Some(glyph::RETRY), Kind::Normal) {
            self.refresh();
            self.diag = diagnostics(&self.cfg, self.running.then_some(self.failed));
        }
        if ui.button("Copy report", rf(f.x + 118.0, f.y, 130.0, 32.0), Some(glyph::COPY), Kind::Normal) {
            self.jobs.push(Job::Report);
        }
        f.y += 44.0;
        self.changed |= f.toggle(
            ui,
            "Write a local log",
            "Timings and errors only. Never screen or clipboard contents, and never sent anywhere.",
            &mut self.cfg.log,
        );
    }
    fn about(&mut self, ui: &mut Ui, f: &mut Flow) {
        let t = ui.t;
        ui.p.text("Clippa", rf(f.x + 2.0, f.y, 200.0, 36.0), 24.0, SEMIBOLD, t.text, Align::Left);
        ui.label(
            &format!("Version {}", env!("CARGO_PKG_VERSION")),
            rf(f.x + 2.0, f.y + 34.0, 300.0, 22.0),
            13.0,
            REGULAR,
            t.dim,
        );
        f.y += 70.0;
        let d = self.update.clone().unwrap_or(
            "Clippa goes online only when you press this button. It contacts github.com and sends nothing about you."
                .into(),
        );
        let r = f.row(ui, "Updates", &d, 150.0);
        if ui.button(if self.rx.is_some() { "Checking…" } else { "Check for updates" }, r, None, Kind::Normal)
            && self.rx.is_none()
        {
            self.jobs.push(Job::Update);
        }
        let r = f.row(ui, "Releases", "Download new versions and read what changed.", 150.0);
        if ui.button("Open GitHub", r, None, Kind::Normal) {
            self.jobs.push(Job::Url(system::RELEASES_URL));
        }
        f.note(ui, glyph::INFO, t.dim, "Everything happens on this PC: no telemetry, no account, no uploads. This alpha is not code-signed, so Windows SmartScreen may warn when you first run it.");
    }
}

impl View for Settings {
    fn theme(&self) -> Option<Theme> {
        Some(theme::resolve(self.cfg.theme))
    }
    fn frame(&mut self, ui: &mut Ui, (w, h): (f32, f32)) {
        let t = ui.t;
        let side = 216.0;
        ui.p.rect(rf(0.0, 0.0, side, h), t.side);
        ui.p.rect(rf(side - 1.0, 0.0, 1.0, h), t.border);
        let mut y = 14.0;
        for (i, (_, name, g)) in PAGES.into_iter().enumerate() {
            let r = rf(10.0, y, side - 20.0, 34.0);
            let on = i == self.page;
            let wid = id(name) ^ 0x51de;
            let (click, hover, _) = ui.behave(wid, r, None);
            let k = ui.ease(
                wid,
                if on {
                    1.0
                } else if hover {
                    0.55
                } else {
                    0.0
                },
            );
            ui.p.rrect(r, 6.0, t.press.a(k));
            if on {
                ui.p.rrect(rf(r.x, r.y + 9.0, 3.0, 16.0), 1.5, t.accent);
            }
            if ui.st.focus == wid && ui.st.show_focus {
                ui.p.outline(r, 6.0, t.text, 1.5);
            }
            ui.p.icon(g, rf(r.x + 12.0, r.y, 18.0, 34.0), 15.0, if on { t.text } else { t.dim });
            ui.label(
                name,
                rf(r.x + 42.0, r.y, r.w - 46.0, 34.0),
                13.0,
                if on { SEMIBOLD } else { REGULAR },
                if on { t.text } else { t.dim },
            );
            if let Some(n) = ui.st.nodes.last_mut() {
                (n.id, n.role, n.on, n.rect) = (wid, crate::ui::Role::Button, on, r);
            }
            if click && !on {
                self.page = i;
                self.error = None;
                ui.reset_scroll("content");
                self.refresh();
                self.enter();
            }
            y += 37.0;
        }
        let view = rf(side, 0.0, w - side, h);
        let sy = ui.begin_scroll("content", view, self.content_h);
        let cw = (view.w - 56.0).min(760.0);
        let mut f = Flow { x: side + 28.0, y: 22.0 - sy, w: cw };
        ui.p.text(PAGES[self.page].1, rf(f.x, f.y, f.w, 34.0), 22.0, SEMIBOLD, t.text, Align::Left);
        f.y += 48.0;
        if let Some(e) = self.error.clone() {
            f.note(ui, glyph::WARNING, t.warn, &e);
        }
        match self.page {
            0 => self.general(ui, &mut f),
            1 => self.capture(ui, &mut f),
            2 => self.shortcuts(ui, &mut f),
            3 => self.clipboard(ui, &mut f),
            4 => self.editor(ui, &mut f),
            5 => self.history(ui, &mut f),
            6 => self.appearance(ui, &mut f),
            7 => self.performance(ui, &mut f),
            8 => self.diagnostics(ui, &mut f),
            _ => self.about(ui, &mut f),
        }
        ui.end_scroll();
        let ch = f.y + sy + 24.0;
        if (ch - self.content_h).abs() > 0.5 {
            self.content_h = ch;
            ui.st.repaint = true;
        }
        // Registered shortcuts never reach a window, so free them while one is being recorded.
        if ui.st.recording != self.suspended {
            self.suspended = ui.st.recording;
            notify(resident::WM_SUSPEND, self.suspended as usize);
            if !self.suspended {
                self.refresh();
            }
        }
    }
    fn after(&mut self, h: HWND) {
        self.hwnd = h;
        if std::mem::take(&mut self.changed) {
            match self.cfg.save() {
                Ok(()) => notify(resident::WM_RELOAD, 0),
                Err(e) => self.error = Some(format!("Settings could not be saved: {e}")),
            }
            self.refresh();
        }
        let mut repaint = false;
        if let Some(s) = self.rx.as_ref().and_then(|r| r.try_recv().ok()) {
            self.rx = None;
            self.update = Some(s);
            repaint = true;
        }
        for j in std::mem::take(&mut self.jobs) {
            repaint = true;
            match j {
                Job::Browse => {
                    if let Some(p) = output::pick_open(h, true) {
                        self.cfg.save_folder = p.display().to_string();
                        self.changed = true;
                    }
                }
                Job::OpenFolder => {
                    let p = self.cfg.folder();
                    _ = std::fs::create_dir_all(&p);
                    output::open(&p);
                }
                Job::History => _ = win::spawn_self("--history"),
                Job::ClearHistory => {
                    let n = output::history_list();
                    let q = win::wide(format!(
                        "Delete all {} screenshots in the history? They go to the Recycle Bin.",
                        n.len()
                    ));
                    if n.is_empty()
                        // SAFETY: modal question owned by our window; the strings outlive the call.
                        || unsafe {
                            MessageBoxW(
                                Some(h),
                                PCWSTR(q.as_ptr()),
                                w!("Clippa"),
                                MB_OKCANCEL | MB_ICONWARNING | MB_DEFBUTTON2,
                            )
                        } == IDOK
                    {
                        n.iter().for_each(|p| _ = output::recycle(p));
                    }
                }
                Job::Report => {
                    let t: String = self.diag.iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect();
                    _ = clipboard::copy_text(
                        &format!("Clippa {}\r\n{t}", env!("CARGO_PKG_VERSION")),
                        clipboard::sequence(),
                        self.cfg.privacy(),
                    );
                }
                Job::Url(u) => output::open(u),
                Job::Update => {
                    let (tx, rx) = mpsc::channel();
                    self.rx = Some(rx);
                    std::thread::spawn(move || {
                        _ = tx.send(match system::check_update() {
                            Ok(Update::Current) => "You have the latest version.".into(),
                            Ok(Update::Available(v)) => format!("{v} is available. Open GitHub to download it."),
                            Ok(Update::NotPublic) => "No public release found. While the repository is private, check for updates on GitHub after signing in.".into(),
                            Err(e) => e,
                        })
                    });
                }
            }
        }
        // SAFETY: timer and repaint on our own window; the timer runs only while a check is pending.
        unsafe {
            if self.rx.is_some() {
                SetTimer(Some(h), 0x72, 150, None);
            }
            if repaint {
                _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(h), None, false);
            }
        }
    }
    fn message(&mut self, h: HWND, m: u32, w: WPARAM, _: LPARAM) -> Option<LRESULT> {
        if m == WM_TIMER && w.0 == 0x72 {
            // SAFETY: our own timer and window.
            unsafe {
                _ = KillTimer(Some(h), 0x72);
                _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(h), None, false);
            }
            return Some(LRESULT(0));
        }
        None
    }
    fn closing(&mut self, _: HWND) -> bool {
        if self.suspended {
            notify(resident::WM_SUSPEND, 0);
        }
        true
    }
}

fn notify(msg: u32, w: usize) {
    if let Some(h) = resident::find() {
        // SAFETY: private message to our own resident window, without waiting.
        unsafe { _ = PostMessageW(Some(h), msg, WPARAM(w), LPARAM(0)) };
    }
}

fn mb(v: usize) -> String {
    format!("{:.1} MB", v as f64 / 1048576.0)
}
pub struct Usage {
    pub private_ws: usize,
    pub commit: usize,
    pub peak_ws: usize,
    pub handles: u32,
    pub cpu_ms: u64,
}
pub fn usage(pid: u32) -> Option<Usage> {
    // SAFETY: the handle is owned; the counters structure has the size passed.
    unsafe {
        let p = win::Handle(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ, false, pid).ok()?);
        let mut c = PROCESS_MEMORY_COUNTERS_EX2::default();
        GetProcessMemoryInfo(p.0, &mut c as *mut _ as *mut PROCESS_MEMORY_COUNTERS, size_of_val(&c) as u32).ok()?;
        let mut n = 0;
        _ = GetProcessHandleCount(p.0, &mut n);
        let (mut a, mut b, mut k, mut u) = Default::default();
        _ = GetProcessTimes(p.0, &mut a, &mut b, &mut k, &mut u);
        let ms = |f: FILETIME| ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) / 10_000;
        Some(Usage {
            private_ws: c.PrivateWorkingSetSize,
            commit: c.PrivateUsage,
            peak_ws: c.PeakWorkingSetSize,
            handles: n,
            cpu_ms: ms(k) + ms(u),
        })
    }
}
fn performance() -> Vec<(String, String)> {
    let Some(u) = resident::find().and_then(|h| usage(win::window_pid(h))) else {
        return vec![("Status".into(), "Not running".into())];
    };
    vec![
        ("Memory in use (private)".into(), mb(u.private_ws)),
        ("Committed memory".into(), mb(u.commit)),
        ("Peak working set".into(), mb(u.peak_ws)),
        ("CPU time since start".into(), format!("{} ms", u.cpu_ms)),
        ("Open handles".into(), u.handles.to_string()),
    ]
}
pub fn diagnostics(cfg: &Config, failed: Option<u32>) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = vec![];
    v.push((
        "Clipboard open right now".into(),
        clipboard::holder().map_or("No".into(), |(pid, n)| format!("Yes, by {n} (process {pid})")),
    ));
    // SAFETY: a stale handle only yields an unknown process.
    let owner = unsafe { windows::Win32::System::DataExchange::GetClipboardOwner() }
        .ok()
        .map(win::window_pid)
        .filter(|p| *p != 0);
    v.push((
        "Contents supplied by".into(),
        owner.map_or("No running app".into(), |p| win::process_name(p).unwrap_or(format!("process {p}"))),
    ));
    for (i, k) in slot_keys(cfg).iter().enumerate().filter(|x| !x.1.is_none()) {
        v.push((
            SLOTS[i].0.into(),
            format!(
                "{}  {}",
                k.show(),
                match failed {
                    None => "off, Clippa is not running in the background",
                    Some(f) if f >> i & 1 == 1 => "unavailable, reserved by Windows or another app",
                    _ => "active",
                }
            ),
        ));
    }
    v.push((
        "Print Screen opens Snipping Tool".into(),
        match system::printscreen_opens_snipping() {
            Some(true) => "On in Windows settings",
            Some(false) => "Off in Windows settings",
            None => "Windows default",
        }
        .into(),
    ));
    for m in capture::monitors() {
        v.push((
            m.device.trim_start_matches("\\\\.\\").to_string(),
            format!(
                "{} × {} at {}, {}, {:.0}% scale, {}",
                m.rect.w,
                m.rect.h,
                m.rect.x,
                m.rect.y,
                m.scale * 100.0,
                m.hdr_white.map_or("SDR, captured with GDI".into(), |w| format!(
                    "HDR, SDR white {:.0} nits, captured with DXGI",
                    w * 80.0
                ))
            ),
        ));
    }
    v.push(("Settings folder".into(), config::paths().dir.display().to_string()));
    v
}

pub fn run(page: Option<&str>) -> i32 {
    // One settings window is enough.
    // SAFETY: plain window lookups on our own class.
    unsafe {
        if let Ok(h) = FindWindowW(w!("ClippaSettings"), None) {
            _ = ShowWindow(h, SW_RESTORE);
            _ = SetForegroundWindow(h);
            return 0;
        }
    }
    let cfg = Config::load();
    let page = page.and_then(|p| PAGES.iter().position(|x| x.0 == p)).unwrap_or(0);
    let v = Settings::new(cfg.clone(), page);
    let o = Options {
        title: "Clippa settings",
        class: w!("ClippaSettings"),
        size: (940.0, 660.0),
        min: (780.0, 440.0),
        style: Style::Normal,
        at: None,
        gpu: false,
    };
    match host::run(Box::new(v), &cfg, o) {
        Ok(()) => 0,
        Err(e) => {
            win::error_box(&format!("Settings could not open.\n{}", e.message()));
            1
        }
    }
}
