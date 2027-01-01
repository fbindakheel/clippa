use crate::config::ThemeChoice;
use crate::gfx::Color;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

#[derive(Clone, Copy)]
pub struct Theme {
    pub dark: bool,
    pub bg: Color,
    pub side: Color,
    pub card: Color,
    pub hover: Color,
    pub press: Color,
    pub border: Color,
    pub text: Color,
    pub dim: Color,
    /// For thin elements and text on the background.
    pub accent: Color,
    /// For filled controls carrying `on_accent` text.
    pub fill: Color,
    pub on_accent: Color,
    pub ok: Color,
    pub warn: Color,
}
pub const DARK: Theme = Theme {
    dark: true,
    bg: Color::hex(0x0D0D0F),
    side: Color::hex(0x131316),
    card: Color::hex(0x18181B),
    hover: Color::hex(0x232327),
    press: Color::hex(0x2C2C31),
    border: Color::hex(0x2A2A2F),
    text: Color::hex(0xF1F1F3),
    dim: Color::hex(0xA1A1AA),
    accent: Color::hex(0xF2555A),
    fill: Color::hex(0xC9353A),
    on_accent: Color::hex(0xFFFFFF),
    ok: Color::hex(0x58C48A),
    warn: Color::hex(0xE8B04B),
};
pub const LIGHT: Theme = Theme {
    dark: false,
    bg: Color::hex(0xF7F7F8),
    side: Color::hex(0xEFEFF1),
    card: Color::hex(0xFFFFFF),
    hover: Color::hex(0xEAEAED),
    press: Color::hex(0xDFDFE3),
    border: Color::hex(0xDCDCE1),
    text: Color::hex(0x19191C),
    dim: Color::hex(0x5D5D67),
    accent: Color::hex(0xC5282E),
    fill: Color::hex(0xC9353A),
    on_accent: Color::hex(0xFFFFFF),
    ok: Color::hex(0x1E7A4A),
    warn: Color::hex(0x8A5A00),
};

pub fn system_is_dark() -> bool {
    let (mut v, mut n) = (1u32, 4u32);
    // SAFETY: reads one DWORD into a matching buffer.
    unsafe {
        _ = RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as _),
            Some(&mut n),
        );
    }
    v == 0
}

fn high_contrast() -> Option<Theme> {
    let mut h = HIGHCONTRASTW { cbSize: size_of::<HIGHCONTRASTW>() as u32, ..Default::default() };
    // SAFETY: cbSize matches the structure.
    unsafe {
        SystemParametersInfoW(SPI_GETHIGHCONTRAST, h.cbSize, Some(&mut h as *mut _ as _), Default::default()).ok()?;
        if !h.dwFlags.contains(HCF_HIGHCONTRASTON) {
            return None;
        }
        let s = |i| {
            let c = GetSysColor(i);
            Color::hex(((c & 255) << 16) | (c & 0xff00) | (c >> 16 & 255))
        };
        let (bg, fg, hi, hit) = (s(COLOR_WINDOW), s(COLOR_WINDOWTEXT), s(COLOR_HIGHLIGHT), s(COLOR_HIGHLIGHTTEXT));
        Some(Theme {
            dark: bg.luminance() < 0.5,
            bg,
            side: bg,
            card: bg,
            hover: bg.mix(fg, 0.2),
            press: bg.mix(fg, 0.3),
            border: fg,
            text: fg,
            dim: fg,
            accent: hi,
            fill: hi,
            on_accent: hit,
            ok: fg,
            warn: fg,
        })
    }
}

pub fn resolve(c: ThemeChoice) -> Theme {
    if let Some(t) = high_contrast() {
        return t;
    }
    match c {
        ThemeChoice::Dark => DARK,
        ThemeChoice::Light => LIGHT,
        ThemeChoice::System => {
            if system_is_dark() {
                DARK
            } else {
                LIGHT
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ratio(a: Color, b: Color) -> f32 {
        let (x, y) = (a.luminance() + 0.05, b.luminance() + 0.05);
        x.max(y) / x.min(y)
    }
    #[test]
    fn text_meets_wcag_aa() {
        for t in [DARK, LIGHT] {
            for bg in [t.bg, t.side, t.card, t.hover] {
                for fg in [t.text, t.dim, t.accent] {
                    assert!(ratio(fg, bg) >= 4.5, "{:x} on {:x}: {}", fg.to_hex(), bg.to_hex(), ratio(fg, bg));
                }
            }
            assert!(ratio(t.on_accent, t.fill) >= 4.5);
        }
    }
}
