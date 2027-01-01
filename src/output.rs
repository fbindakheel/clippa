//! Saving, filename patterns and the opt-in history folder.
use crate::config::{Config, paths};
use crate::image::Image;
use crate::{codec, win};
use std::io::Write;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::*;
use windows::core::*;

pub fn expand(pattern: &str, t: &SYSTEMTIME, mode: &str, w: u32, h: u32) -> String {
    let s = pattern
        .replace("{yyyy}", &format!("{:04}", t.wYear))
        .replace("{yy}", &format!("{:02}", t.wYear % 100))
        .replace("{MM}", &format!("{:02}", t.wMonth))
        .replace("{dd}", &format!("{:02}", t.wDay))
        .replace("{HH}", &format!("{:02}", t.wHour))
        .replace("{mm}", &format!("{:02}", t.wMinute))
        .replace("{ss}", &format!("{:02}", t.wSecond))
        .replace("{ms}", &format!("{:03}", t.wMilliseconds))
        .replace("{mode}", mode)
        .replace("{w}", &w.to_string())
        .replace("{h}", &h.to_string());
    sanitize(&s)
}

fn sanitize(s: &str) -> String {
    let s: String =
        s.chars().map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { '-' } else { c }).take(180).collect();
    let s = s.trim().trim_end_matches(['.', ' ']).to_string();
    let stem = s.split('.').next().unwrap_or("").to_ascii_uppercase();
    let dev = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")));
    if s.is_empty() {
        "Screenshot".into()
    } else if dev {
        format!("_{s}")
    } else {
        s
    }
}

pub fn file_name(cfg: &Config, img: &Image, mode: &str) -> String {
    // SAFETY: no preconditions.
    let t = unsafe { GetLocalTime() };
    expand(&cfg.file_pattern, &t, mode, img.w, img.h)
}

/// Creates a new file, never replacing an existing one.
pub fn write_unique(dir: &Path, stem: &str, ext: &str, data: &[u8]) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    for n in 1..10_000 {
        let name = if n == 1 { format!("{stem}.{ext}") } else { format!("{stem} ({n}).{ext}") };
        let p = dir.join(name);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&p) {
            Ok(mut f) => {
                return match f.write_all(data) {
                    Ok(()) => Ok(p),
                    Err(e) => {
                        // Do not leave a truncated image behind, for example on a full disk.
                        drop(f);
                        _ = std::fs::remove_file(&p);
                        Err(e)
                    }
                };
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(std::io::ErrorKind::AlreadyExists.into())
}

pub fn save_auto(cfg: &Config, img: &Image, mode: &str) -> std::result::Result<PathBuf, String> {
    let f = cfg.file_format.codec();
    let data = codec::encode(img, f, cfg.jpeg_quality as u32).map_err(|e| e.message())?;
    write_unique(&cfg.folder(), &file_name(cfg, img, mode), f.ext(), &data).map_err(|e| e.to_string())
}

const FILTERS: [(PCWSTR, PCWSTR); 4] = [
    (w!("PNG image"), w!("*.png")),
    (w!("JPEG image"), w!("*.jpg")),
    (w!("WebP image (lossless)"), w!("*.webp")),
    (w!("Bitmap"), w!("*.bmp")),
];

/// Save dialog. `Ok(None)` means the user cancelled.
pub fn save_as(owner: HWND, cfg: &Config, img: &Image, mode: &str) -> std::result::Result<Option<PathBuf>, String> {
    codec::com_init();
    let pick = || -> Result<Option<(PathBuf, codec::Format)>> {
        // SAFETY: standard common item dialog usage; strings outlive the calls.
        unsafe {
            let d: IFileSaveDialog = CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)?;
            let specs = FILTERS.map(|(n, s)| COMDLG_FILTERSPEC { pszName: n, pszSpec: s });
            d.SetFileTypes(&specs)?;
            d.SetFileTypeIndex(cfg.file_format as u32 + 1)?;
            d.SetDefaultExtension(w!("png"))?;
            let n = win::wide(file_name(cfg, img, mode));
            d.SetFileName(PCWSTR(n.as_ptr()))?;
            let folder = cfg.folder();
            let start =
                if folder.is_dir() { folder } else { folder.parent().map(Path::to_path_buf).unwrap_or_default() };
            let f = win::wide(&start);
            if let Ok(i) = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(f.as_ptr()), None) {
                _ = d.SetDefaultFolder(&i);
            }
            if let Err(e) = d.Show(Some(owner)) {
                return if e.code() == ERROR_CANCELLED.to_hresult() { Ok(None) } else { Err(e) };
            }
            let p = item_path(&d.GetResult()?)?;
            let by_filter = codec::Format::ALL[(d.GetFileTypeIndex()?.clamp(1, 4) - 1) as usize];
            let f = p.extension().and_then(|e| codec::Format::from_ext(&e.to_string_lossy())).unwrap_or(by_filter);
            Ok(Some((p, f)))
        }
    };
    let Some((p, f)) = pick().map_err(|e| e.message())? else { return Ok(None) };
    let data = codec::encode(img, f, cfg.jpeg_quality as u32).map_err(|e| e.message())?;
    crate::config::write_atomic(&p, &data).map_err(|e| e.to_string())?;
    Ok(Some(p))
}

unsafe fn item_path(i: &IShellItem) -> Result<PathBuf> {
    // SAFETY: the shell allocates the string; we copy and free it.
    unsafe {
        let s = i.GetDisplayName(SIGDN_FILESYSPATH)?;
        let p = PathBuf::from(s.to_string().unwrap_or_default());
        CoTaskMemFree(Some(s.0 as _));
        Ok(p)
    }
}

pub fn pick_open(owner: HWND, folder: bool) -> Option<PathBuf> {
    codec::com_init();
    // SAFETY: standard common item dialog usage.
    unsafe {
        let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        if folder {
            d.SetOptions(d.GetOptions().ok()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM).ok()?;
        } else {
            let s = [COMDLG_FILTERSPEC {
                pszName: w!("Images"),
                pszSpec: w!("*.png;*.jpg;*.jpeg;*.bmp;*.webp;*.gif;*.tif;*.tiff"),
            }];
            d.SetFileTypes(&s).ok()?;
        }
        d.Show(Some(owner)).ok()?;
        item_path(&d.GetResult().ok()?).ok()
    }
}

/// Opens a file, folder or `ms-settings:` page with its default handler.
pub fn open(target: impl AsRef<std::ffi::OsStr>) {
    let t = win::wide(target);
    // SAFETY: NUL-terminated string outlives the call.
    unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(t.as_ptr()),
            None,
            None,
            windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
        );
    }
}
pub fn reveal(path: &Path) {
    let a = win::wide(format!("/select,\"{}\"", path.display()));
    // SAFETY: as above.
    unsafe {
        ShellExecuteW(
            None,
            None,
            w!("explorer.exe"),
            PCWSTR(a.as_ptr()),
            None,
            windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
        );
    }
}
/// Deletes to the Recycle Bin, so a misclick is recoverable.
pub fn recycle(path: &Path) -> bool {
    let mut from = win::wide(path);
    from.push(0);
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI).0 as u16,
        ..Default::default()
    };
    // SAFETY: pFrom is double-NUL terminated as required.
    unsafe { SHFileOperationW(&mut op) == 0 && !path.exists() }
}

// ---- History (opt-in) ----

pub fn history_dir() -> PathBuf {
    paths().dir.join("History")
}
/// Newest first. Only files Clippa itself named are considered.
pub fn history_list() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(history_dir())
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension().is_some_and(|e| e == "png")
                && p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("clip-"))
        })
        .collect();
    v.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
    v
}
pub fn history_add(cfg: &Config, img: &Image) -> Option<PathBuf> {
    if !cfg.history {
        return None;
    }
    // SAFETY: no preconditions.
    let t = unsafe { GetLocalTime() };
    let name = expand("clip-{yyyy}{MM}{dd}-{HH}{mm}{ss}-{ms}", &t, "", 0, 0);
    let p = write_unique(&history_dir(), &name, "png", &codec::encode_png(img, true).ok()?).ok();
    history_prune(cfg);
    p
}
pub fn history_prune(cfg: &Config) {
    let max_age = std::time::Duration::from_secs(cfg.history_days as u64 * 86400);
    for (i, p) in history_list().into_iter().enumerate() {
        let old =
            std::fs::metadata(&p).and_then(|m| m.modified()).is_ok_and(|m| m.elapsed().is_ok_and(|e| e > max_age));
        if old || i >= cfg.history_items as usize {
            _ = std::fs::remove_file(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn patterns_are_safe_file_names() {
        let t = SYSTEMTIME { wYear: 2027, wMonth: 1, wDay: 2, wHour: 3, wMinute: 4, wSecond: 5, ..Default::default() };
        assert_eq!(
            expand("{yyyy}-{MM}-{dd} {HH}{mm}{ss} {w}x{h} {mode}", &t, "region", 7, 8),
            "2027-01-02 030405 7x8 region"
        );
        assert_eq!(expand("..\\..\\x/y:z", &t, "", 0, 0), "..-..-x-y-z");
        assert_eq!(expand("nul", &t, "", 0, 0), "_nul");
        assert_eq!(expand("  ", &t, "", 0, 0), "Screenshot");
    }
    #[test]
    fn saving_never_overwrites() {
        let d = std::env::temp_dir().join(format!("clippa-out-{}", std::process::id()));
        let a = write_unique(&d, "x", "png", b"1").unwrap();
        let b = write_unique(&d, "x", "png", b"2").unwrap();
        assert!(a != b && std::fs::read(&a).unwrap() == b"1");
        std::fs::remove_dir_all(d).unwrap();
    }
}
