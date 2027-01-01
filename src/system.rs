//! Small integrations: autostart, sound, OCR, update check.
use crate::image::Image;
use crate::win;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;
use windows::Win32::Foundation::*;
use windows::Win32::Media::Audio::*;
use windows::Win32::Networking::WinHttp::*;
use windows::Win32::System::Registry::*;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
use windows::core::*;

// ---- Autostart: the per-user Run key, visible and controllable in Task Manager ----

const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const APPROVED: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run");
const NAME: PCWSTR = w!("Clippa");

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Autostart {
    Off,
    On,
    /// Registered, but switched off in Task Manager or Settings. We respect that.
    DisabledByUser,
    /// Registered for another copy of Clippa.
    OtherPath,
}
pub fn autostart() -> Autostart {
    // SAFETY: buffer sizes are passed alongside the pointers.
    unsafe {
        let mut b = [0u16; 1024];
        let mut n = size_of_val(&b) as u32;
        if RegGetValueW(HKEY_CURRENT_USER, RUN, NAME, RRF_RT_REG_SZ, None, Some(b.as_mut_ptr() as _), Some(&mut n))
            .is_err()
        {
            return Autostart::Off;
        }
        let mut f = [0u8; 12];
        let mut n = 12;
        if RegGetValueW(
            HKEY_CURRENT_USER,
            APPROVED,
            NAME,
            RRF_RT_REG_BINARY,
            None,
            Some(f.as_mut_ptr() as _),
            Some(&mut n),
        )
        .is_ok()
            && f[0] & 1 == 1
        {
            return Autostart::DisabledByUser;
        }
        if win::from_wide(&b).to_lowercase().contains(&win::exe_path().to_lowercase()) {
            Autostart::On
        } else {
            Autostart::OtherPath
        }
    }
}
pub fn set_autostart(on: bool) -> Result<()> {
    // SAFETY: the value is NUL-terminated UTF-16 and its byte length is exact.
    unsafe {
        if on {
            let v = win::wide(format!("\"{}\" --background", win::exe_path()));
            RegSetKeyValueW(HKEY_CURRENT_USER, RUN, NAME, REG_SZ.0, Some(v.as_ptr() as _), (v.len() * 2) as u32).ok()
        } else {
            match RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, NAME) {
                ERROR_FILE_NOT_FOUND => Ok(()),
                e => e.ok(),
            }
        }
    }
}
/// The Windows 11 option that lets Print Screen open Snipping Tool. Read only; `None` if unset.
pub fn printscreen_opens_snipping() -> Option<bool> {
    let (mut v, mut n) = (0u32, 4u32);
    // SAFETY: one DWORD into a matching buffer.
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Control Panel\\Keyboard"),
            w!("PrintScreenKeyForSnippingEnabled"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut _ as _),
            Some(&mut n),
        )
    };
    r.is_ok().then_some(v != 0)
}

// ---- Sound ----

/// A short synthesised shutter tick; no audio file ships with the application.
pub fn play_shutter() {
    std::thread::spawn(|| {
        const RATE: u32 = 22050;
        let mut pcm: Vec<u8> = vec![];
        let mut s = 0x1234_5678u32;
        for i in 0..RATE / 9 {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            let t = i as f32 / RATE as f32;
            let hit = |at: f32| if t < at { 0.0 } else { (-(t - at) * 130.0).exp() };
            let v = ((s & 0xffff) as f32 / 32768.0 - 1.0) * (hit(0.0) * 0.16 + hit(0.055) * 0.11);
            pcm.extend_from_slice(&((v * 32767.0) as i16).to_le_bytes());
        }
        let mut w = Vec::from(*b"RIFF");
        w.extend_from_slice(&(36 + pcm.len() as u32).to_le_bytes());
        w.extend_from_slice(b"WAVEfmt ");
        for v in [16u32, 1 | (1 << 16), RATE, RATE * 2, 2 | (16 << 16)] {
            w.extend_from_slice(&v.to_le_bytes());
        }
        w.extend_from_slice(b"data");
        w.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
        w.extend_from_slice(&pcm);
        // SAFETY: synchronous playback, so the buffer stays alive for the whole call.
        unsafe { _ = PlaySoundW(PCWSTR(w.as_ptr() as _), None, SND_MEMORY | SND_SYNC | SND_NODEFAULT) };
    });
}

// ---- OCR: the recogniser built into Windows, entirely on this machine ----

pub fn ocr(img: &Image) -> std::result::Result<String, String> {
    let img = img.clone();
    std::thread::spawn(move || {
        // SAFETY: a fresh thread, so a multithreaded apartment can always be entered.
        unsafe { _ = RoInitialize(RO_INIT_MULTITHREADED) };
        run_ocr(img).map_err(|e| e.message())
    })
    .join()
    .unwrap_or_else(|_| Err("Text recognition failed.".into()))
}
fn run_ocr(mut img: Image) -> Result<String> {
    let eng = OcrEngine::TryCreateFromUserProfileLanguages()
        .map_err(|_| Error::new(E_FAIL, "No OCR language is installed. Add one in Settings › Time & language."))?;
    let max = OcrEngine::MaxImageDimension()?;
    let long = img.w.max(img.h);
    if long > max {
        let k = max as f32 / long as f32;
        img = img.resize((img.w as f32 * k) as u32, (img.h as f32 * k) as u32);
    } else if long < 1400 && long * 2 <= max {
        // Screen text is small for a recogniser trained on documents.
        img = img.resize(img.w * 2, img.h * 2);
    }
    // The engine rejects very thin images.
    if img.w < 50 || img.h < 50 {
        let mut c = Image::new(img.w.max(50), img.h.max(50));
        let bg = img.pixel(0, 0).unwrap_or([255; 4]);
        c.fill(c.bounds(), bg);
        c.blit(&img, 0, 0);
        img = c;
    }
    let w = DataWriter::new()?;
    w.WriteBytes(&img.px)?;
    let bmp =
        SoftwareBitmap::CreateCopyFromBuffer(&w.DetachBuffer()?, BitmapPixelFormat::Bgra8, img.w as i32, img.h as i32)?;
    let res = eng.RecognizeAsync(&bmp)?.join()?;
    let mut out = String::new();
    for l in res.Lines()? {
        if !out.is_empty() {
            out += "\r\n";
        }
        out += &l.Text()?.to_string_lossy();
    }
    Ok(out)
}

// ---- Update check: only when the user presses the button ----

pub const RELEASES_URL: &str = "https://github.com/fbindakheel/clippa/releases";
pub enum Update {
    Current,
    Available(String),
    /// The repository is private, so an anonymous request cannot see its releases.
    NotPublic,
}
struct Net(*mut core::ffi::c_void);
impl Drop for Net {
    fn drop(&mut self) {
        // SAFETY: closes a handle returned by WinHTTP exactly once.
        unsafe { _ = WinHttpCloseHandle(self.0) }
    }
}
fn net(h: *mut core::ffi::c_void) -> Result<Net> {
    if h.is_null() { Err(Error::from_thread()) } else { Ok(Net(h)) }
}
pub fn check_update() -> std::result::Result<Update, String> {
    // SAFETY: handles are closed by `Net`; buffers are passed with their sizes.
    let body = unsafe {
        (|| -> Result<(u32, Vec<u8>)> {
            let s = net(WinHttpOpen(w!("Clippa"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, None, None, 0))?;
            _ = WinHttpSetTimeouts(s.0, 5000, 5000, 5000, 8000);
            let c = net(WinHttpConnect(s.0, w!("api.github.com"), INTERNET_DEFAULT_HTTPS_PORT, 0))?;
            let r = net(WinHttpOpenRequest(
                c.0,
                w!("GET"),
                w!("/repos/fbindakheel/clippa/releases?per_page=1"),
                None,
                None,
                std::ptr::null(),
                WINHTTP_FLAG_SECURE,
            ))?;
            WinHttpSendRequest(r.0, None, None, 0, 0, 0)?;
            WinHttpReceiveResponse(r.0, std::ptr::null_mut())?;
            let (mut code, mut n) = (0u32, 4u32);
            WinHttpQueryHeaders(
                r.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                None,
                Some(&mut code as *mut _ as _),
                &mut n,
                std::ptr::null_mut(),
            )?;
            let mut v = vec![];
            let mut b = [0u8; 8192];
            while v.len() < 1 << 20 {
                let mut got = 0;
                WinHttpReadData(r.0, b.as_mut_ptr() as _, b.len() as u32, &mut got)?;
                if got == 0 {
                    break;
                }
                v.extend_from_slice(&b[..got as usize]);
            }
            Ok((code, v))
        })()
    }
    .map_err(|e| format!("Could not reach GitHub ({}).", e.message()))?;
    match body {
        (200, b) => Ok(match tag_name(&String::from_utf8_lossy(&b)) {
            Some(t) if t.trim_start_matches('v') != env!("CARGO_PKG_VERSION") => Update::Available(t),
            Some(_) => Update::Current,
            None => Update::NotPublic,
        }),
        (404, _) => Ok(Update::NotPublic),
        (c, _) => Err(format!("GitHub answered with status {c}.")),
    }
}
fn tag_name(json: &str) -> Option<String> {
    let s = json.split_once("\"tag_name\"")?.1.split_once('"')?.1;
    Some(s.split_once('"')?.0.to_string()).filter(|t| t.len() < 40)
}

#[cfg(test)]
mod tests {
    #[test]
    fn finds_tag() {
        assert_eq!(super::tag_name(r#"[{"id":1,"tag_name": "v0.2.0","x":1}]"#).as_deref(), Some("v0.2.0"));
        assert_eq!(super::tag_name("[]"), None);
    }
}
