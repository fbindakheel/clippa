//! Settings, stored as a small INI file. Nothing is written unless the user changes something.
use crate::win;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::*;
use windows::core::GUID;

pub trait Value: Sized {
    fn parse(s: &str) -> Option<Self>;
    fn show(&self) -> String;
}
impl Value for bool {
    fn parse(s: &str) -> Option<bool> {
        match s {
            "true" | "1" | "yes" => Some(true),
            "false" | "0" | "no" => Some(false),
            _ => None,
        }
    }
    fn show(&self) -> String {
        self.to_string()
    }
}
impl Value for i32 {
    fn parse(s: &str) -> Option<i32> {
        s.parse().ok()
    }
    fn show(&self) -> String {
        self.to_string()
    }
}
impl Value for String {
    fn parse(s: &str) -> Option<String> {
        Some(s.into())
    }
    fn show(&self) -> String {
        self.replace(['\r', '\n'], " ")
    }
}

macro_rules! choice {
    ($n:ident { $($v:ident = $s:literal),* $(,)? }) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum $n { $($v),* }
        impl $n {
            pub const ALL: &'static [$n] = &[$($n::$v),*];
            pub const NAMES: &'static [&'static str] = &[$($s),*];
        }
        impl Value for $n {
            fn parse(s: &str) -> Option<$n> {
                $n::NAMES.iter().position(|n| n.eq_ignore_ascii_case(s)).map(|i| $n::ALL[i])
            }
            fn show(&self) -> String { $n::NAMES[*self as usize].into() }
        }
    };
}
choice!(ThemeChoice { System = "System", Dark = "Dark", Light = "Light" });
choice!(FileFormat { Png = "PNG", Jpeg = "JPEG", Webp = "WebP", Bmp = "BMP" });
impl FileFormat {
    pub fn codec(self) -> crate::codec::Format {
        crate::codec::Format::ALL[self as usize]
    }
}

pub const MOD_ALT: u8 = 1;
pub const MOD_CTRL: u8 = 2;
pub const MOD_SHIFT: u8 = 4;
pub const MOD_WIN: u8 = 8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Hotkey {
    pub mods: u8,
    pub vk: u16,
}
const KEY_NAMES: &[(&str, u16)] = &[
    ("PrtSc", 0x2C),
    ("Space", 0x20),
    ("Tab", 9),
    ("Enter", 13),
    ("Esc", 27),
    ("Backspace", 8),
    ("PageUp", 0x21),
    ("PageDown", 0x22),
    ("End", 0x23),
    ("Home", 0x24),
    ("Left", 0x25),
    ("Up", 0x26),
    ("Right", 0x27),
    ("Down", 0x28),
    ("Insert", 0x2D),
    ("Delete", 0x2E),
    ("Pause", 0x13),
    ("ScrollLock", 0x91),
    (";", 0xBA),
    ("=", 0xBB),
    (",", 0xBC),
    ("-", 0xBD),
    (".", 0xBE),
    ("/", 0xBF),
    ("`", 0xC0),
    ("[", 0xDB),
    ("\\", 0xDC),
    ("]", 0xDD),
    ("'", 0xDE),
];
impl Hotkey {
    pub const fn new(mods: u8, vk: u16) -> Hotkey {
        Hotkey { mods, vk }
    }
    pub const NONE: Hotkey = Hotkey::new(0, 0);
    pub fn is_none(&self) -> bool {
        self.vk == 0
    }
    /// A bare letter or digit would make that key unusable everywhere else.
    pub fn is_sensible(&self) -> bool {
        self.is_none() || self.mods & !MOD_SHIFT != 0 || matches!(self.vk, 0x2C | 0x13 | 0x91 | 0x70..=0x87)
    }
}
impl Value for Hotkey {
    fn parse(s: &str) -> Option<Hotkey> {
        if s.is_empty() || s.eq_ignore_ascii_case("none") {
            return Some(Hotkey::NONE);
        }
        let mut h = Hotkey::NONE;
        for part in s.split('+').map(str::trim) {
            match part.to_ascii_lowercase().as_str() {
                "alt" => h.mods |= MOD_ALT,
                "ctrl" => h.mods |= MOD_CTRL,
                "shift" => h.mods |= MOD_SHIFT,
                "win" => h.mods |= MOD_WIN,
                l => {
                    h.vk = if let Some(k) = KEY_NAMES.iter().find(|k| k.0.eq_ignore_ascii_case(part)) {
                        k.1
                    } else if part.len() == 1 && part.as_bytes()[0].is_ascii_alphanumeric() {
                        part.to_ascii_uppercase().as_bytes()[0] as u16
                    } else {
                        let n: u16 = l.strip_prefix('f')?.parse().ok()?;
                        if !(1..=24).contains(&n) {
                            return None;
                        }
                        0x6F + n
                    }
                }
            }
        }
        (h.vk != 0).then_some(h)
    }
    fn show(&self) -> String {
        if self.is_none() {
            return "None".into();
        }
        let mut s = String::new();
        for (m, n) in [(MOD_WIN, "Win+"), (MOD_CTRL, "Ctrl+"), (MOD_ALT, "Alt+"), (MOD_SHIFT, "Shift+")] {
            if self.mods & m != 0 {
                s += n;
            }
        }
        if let Some(k) = KEY_NAMES.iter().find(|k| k.1 == self.vk) {
            s += k.0;
        } else if (0x70..=0x87).contains(&self.vk) {
            s += &format!("F{}", self.vk - 0x6F);
        } else {
            s.push(char::from_u32(self.vk as u32).filter(|c| c.is_ascii_alphanumeric()).unwrap_or('?'));
        }
        s
    }
}

macro_rules! settings {
    ($($name:ident : $t:ty = $def:expr;)*) => {
        #[derive(Clone, Debug, PartialEq)]
        pub struct Config { $(pub $name: $t),* }
        impl Default for Config {
            fn default() -> Self { Config { $($name: $def),* } }
        }
        impl Config {
            fn set(&mut self, key: &str, val: &str) {
                match key {
                    $(stringify!($name) => if let Some(v) = <$t as Value>::parse(val) { self.$name = v; },)*
                    _ => {}
                }
            }
            pub fn to_text(&self) -> String {
                let mut s = String::from("; Clippa settings\n");
                $(s += &format!("{}={}\n", stringify!($name), self.$name.show());)*
                s
            }
        }
    };
}
settings! {
    theme: ThemeChoice = ThemeChoice::System;
    animations: bool = true;
    // Capture
    adjust_before_copy: bool = false;
    show_loupe: bool = true;
    show_guides: bool = true;
    dim_percent: i32 = 45;
    include_cursor: bool = false;
    capture_sound: bool = false;
    delay_seconds: i32 = 3;
    // Shortcuts
    key_region: Hotkey = Hotkey::new(MOD_WIN | MOD_SHIFT, b'S' as u16);
    key_region_alt: Hotkey = Hotkey::new(0, 0x2C);
    key_active_window: Hotkey = Hotkey::new(MOD_ALT, 0x2C);
    key_fullscreen: Hotkey = Hotkey::new(MOD_CTRL, 0x2C);
    key_repeat: Hotkey = Hotkey::new(MOD_CTRL | MOD_SHIFT, 0x2C);
    key_window: Hotkey = Hotkey::NONE;
    key_monitor: Hotkey = Hotkey::NONE;
    key_all: Hotkey = Hotkey::NONE;
    key_freeform: Hotkey = Hotkey::NONE;
    key_delayed: Hotkey = Hotkey::NONE;
    key_ocr: Hotkey = Hotkey::NONE;
    override_reserved: bool = false;
    // Clipboard
    auto_copy: bool = true;
    keep_out_of_history: bool = false;
    keep_out_of_cloud: bool = true;
    // Saving
    auto_save: bool = false;
    save_folder: String = String::new();
    file_pattern: String = "Clippa {yyyy}-{MM}-{dd} {HH}{mm}{ss}".into();
    file_format: FileFormat = FileFormat::Png;
    jpeg_quality: i32 = 90;
    // Preview
    show_preview: bool = true;
    preview_seconds: i32 = 5;
    // Editor
    open_editor: bool = false;
    editor_color: i32 = 0xE5484D;
    editor_stroke: i32 = 4;
    // History
    history: bool = false;
    history_items: i32 = 50;
    history_days: i32 = 30;
    // Diagnostics
    log: bool = false;
}

pub struct Paths {
    pub dir: PathBuf,
    pub portable: bool,
}
/// Portable mode: a `clippa.ini` next to the executable keeps all data there.
pub fn paths() -> &'static Paths {
    static P: OnceLock<Paths> = OnceLock::new();
    P.get_or_init(|| {
        let exe = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)).unwrap_or_default();
        if exe.join("clippa.ini").exists() {
            return Paths { dir: exe, portable: true };
        }
        Paths { dir: known_folder(&FOLDERID_LocalAppData).join("Clippa"), portable: false }
    })
}
pub fn known_folder(id: &GUID) -> PathBuf {
    // SAFETY: the returned string is copied and then freed with the documented allocator.
    unsafe {
        match SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None) {
            Ok(p) => {
                let s = p.to_string().unwrap_or_default();
                CoTaskMemFree(Some(p.0 as _));
                PathBuf::from(s)
            }
            Err(_) => std::env::temp_dir(),
        }
    }
}
/// Names kernel objects and windows so a portable copy does not collide with an installed one.
pub fn instance_key() -> &'static str {
    static K: OnceLock<String> = OnceLock::new();
    K.get_or_init(|| {
        let p = paths();
        if !p.portable {
            return "main".into();
        }
        let h = p
            .dir
            .to_string_lossy()
            .to_lowercase()
            .bytes()
            .fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
        format!("{h:x}")
    })
}

impl Config {
    pub fn parse(text: &str) -> Config {
        let mut c = Config::default();
        for l in text.trim_start_matches('\u{feff}').lines() {
            let l = l.trim();
            if l.starts_with([';', '[', '#']) {
                continue;
            }
            if let Some((k, v)) = l.split_once('=') {
                c.set(k.trim(), v.trim());
            }
        }
        c.dim_percent = c.dim_percent.clamp(0, 80);
        c.delay_seconds = c.delay_seconds.clamp(1, 30);
        c.preview_seconds = c.preview_seconds.clamp(2, 30);
        c.jpeg_quality = c.jpeg_quality.clamp(10, 100);
        c.history_items = c.history_items.clamp(1, 1000);
        c.history_days = c.history_days.clamp(1, 365);
        c.editor_stroke = c.editor_stroke.clamp(1, 40);
        c
    }
    pub fn load() -> Config {
        Config::parse(&std::fs::read_to_string(paths().dir.join("clippa.ini")).unwrap_or_default())
    }
    pub fn save(&self) -> std::io::Result<()> {
        write_atomic(&paths().dir.join("clippa.ini"), self.to_text().as_bytes())
    }
    pub fn folder(&self) -> PathBuf {
        if self.save_folder.trim().is_empty() {
            known_folder(&FOLDERID_Pictures).join("Clippa")
        } else {
            PathBuf::from(self.save_folder.trim())
        }
    }
    pub fn privacy(&self) -> crate::clipboard::Privacy {
        crate::clipboard::Privacy { exclude_history: self.keep_out_of_history, exclude_cloud: self.keep_out_of_cloud }
    }
}

/// Write to a sibling and rename, so a crash never leaves a half-written file.
pub fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    std::fs::write(&tmp, data)?;
    std::fs::rename(&tmp, path).inspect_err(|_| _ = std::fs::remove_file(&tmp))
}

pub fn load_last_region() -> Option<win::Rect> {
    let s = std::fs::read_to_string(paths().dir.join("last-region.txt")).ok()?;
    let v: Vec<i32> = s.split_whitespace().filter_map(|x| x.parse().ok()).collect();
    match v[..] {
        [x, y, w, h] if w > 0 && h > 0 => Some(win::Rect::new(x, y, w, h)),
        _ => None,
    }
}
pub fn save_last_region(r: win::Rect) {
    _ = write_atomic(&paths().dir.join("last-region.txt"), format!("{} {} {} {}", r.x, r.y, r.w, r.h).as_bytes());
}

/// Optional local log: timings and errors only, never screen or clipboard contents.
pub fn log(cfg: &Config, line: &str) {
    if !cfg.log {
        return;
    }
    use std::io::Write;
    let p = paths().dir.join("clippa.log");
    if std::fs::metadata(&p).is_ok_and(|m| m.len() > 1_000_000) {
        _ = std::fs::rename(&p, p.with_extension("old.log"));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
        // SAFETY: no preconditions.
        let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        _ = f.write_all(
            format!(
                "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03} [{}] {line}\n",
                t.wYear,
                t.wMonth,
                t.wDay,
                t.wHour,
                t.wMinute,
                t.wSecond,
                t.wMilliseconds,
                std::process::id()
            )
            .as_bytes(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hotkeys_round_trip() {
        for s in ["Win+Shift+S", "PrtSc", "Ctrl+Alt+F12", "Alt+PrtSc", "Ctrl+Shift+/", "None"] {
            assert_eq!(Hotkey::parse(s).unwrap().show(), s);
        }
        for bad in ["Ctrl+", "Foo", "F99", "Ctrl"] {
            assert!(Hotkey::parse(bad).is_none(), "{bad}");
        }
        assert!(!Hotkey::parse("S").unwrap().is_sensible());
        assert!(!Hotkey::parse("Shift+S").unwrap().is_sensible());
        assert!(Hotkey::parse("F9").unwrap().is_sensible());
    }
    #[test]
    fn config_survives_round_trip_and_garbage() {
        let mut c = Config { dim_percent: 30, save_folder: "D:\\a=b".into(), ..Default::default() };
        c.key_ocr = Hotkey::parse("Ctrl+Shift+T").unwrap();
        assert_eq!(Config::parse(&c.to_text()), c);
        let g = Config::parse("dim_percent=9999\nhistory=maybe\n===\nkey_region=zzz\nunknown=1");
        assert_eq!(g, Config { dim_percent: 80, ..Default::default() });
        assert!(!Config::default().history, "history must be opt-in");
    }
}
