<div align="center">

<img src="assets/logo.png" width="96" alt="Clippa logo">

# Clippa

**A tiny native screenshot tool for Windows that treats your clipboard with care.**

1 MB program · 1.6 MB idle memory · no telemetry · no account

[**Download**](https://github.com/fbindakheel/clippa/releases/tag/v0.1.0-alpha) ·
[Shortcuts](#shortcuts) ·
[Test results](docs/TESTING.md)

`v0.1.0-alpha` · unsigned · Windows 11 x64

<img src="docs/images/editor.png" width="820" alt="Clippa editor with arrows, shapes, numbered markers, blur, pixelate and redaction on a sample invoice list">

</div>

## Why Clippa

When a program that last used the clipboard freezes, a screenshot tool can freeze **while holding the clipboard**, and
then copy and paste stops working everywhere. In our test, doing it the simple way held the lock for about 5 seconds.

Clippa prepares the picture first, writes it from a separate short-lived process, and does not wait on a frozen program
unless you press Retry. It also never replaces something you copied after taking the screenshot.

<div align="center">
<img src="docs/images/preview.png" width="420" alt="Preview notice saying Copied to clipboard, with quick actions">
<img src="docs/images/preview-retry.png" width="420" alt="Preview notice saying an app is not responding, with Retry and Save">
</div>

## What you can do

| | |
|---|---|
| **Capture** | Region, freeform, window, screen, all screens, active window, delayed, repeat last region |
| **Mark up** | Arrows, boxes, ellipses, pen, highlighter, text, numbered markers |
| **Hide things** | Blur, pixelate, or permanent redaction |
| **Edit** | Crop, resize, rotate, flip, undo and redo, zoom |
| **Use it** | Copy, save as PNG, JPEG, WebP or BMP, pin on top, copy the text out of it |
| **Keep it** | Optional auto save and screenshot history, both off by default |

## Get started

1. Download **`Clippa-0.1.0-alpha-setup-x64.exe`** from the
   [release page](https://github.com/fbindakheel/clippa/releases/tag/v0.1.0-alpha).
2. Run it. It installs for your account only, with no administrator prompt.
3. Press **PrtSc**, drag, and paste.

> [!NOTE]
> The files are not code-signed, so SmartScreen may warn about an unknown publisher. To check a download, run
> `Get-FileHash .\Clippa-0.1.0-alpha-setup-x64.exe` and compare the result with `SHA256SUMS.txt` on the release page.

**Prefer no installer?** Put `Clippa-0.1.0-alpha-portable-x64.exe` in a folder beside an empty file named
`clippa.ini`. Settings then stay in that folder.

## Shortcuts

| Keys | Action |
|---|---|
| `PrtSc` | Capture a region |
| `Alt` + `PrtSc` | Active window |
| `Ctrl` + `PrtSc` | Full screen |
| `Ctrl` + `Shift` + `PrtSc` | Repeat the last region |

While selecting:

| Keys | Action |
|---|---|
| Release the mouse | Copy right away (hold `Shift` to adjust first) |
| `1` `2` `3` `4` | Region, freeform, window, screen (before you start dragging) |
| Arrow keys | Move precisely |
| `Enter` · `Ctrl`+`C` · `Ctrl`+`S` | Confirm · copy · save |
| `Esc` or right-click | Cancel |

The tray icon's menu has every capture mode, including delayed capture. Shortcuts can be changed in Settings.

<details>
<summary><b>Using Win+Shift+S, or PrtSc opens Snipping Tool?</b></summary>

<br>

`Win+Shift+S` belongs to Windows, so Clippa cannot simply register it. Settings offers an opt-in override that uses a
keyboard hook while Clippa runs. If `PrtSc` still opens Snipping Tool, Settings links to the Windows option that
controls it. Clippa never changes Windows settings for you and never removes Snipping Tool.

</details>

## Your privacy

- No telemetry, ads, accounts or uploads.
- The only network request is the update check, and only when you press its button.
- Screenshots are kept off the Windows cloud clipboard by default.
- Text recognition runs on your computer.

<div align="center">
<img src="docs/images/settings.png" width="620" alt="Clippa clipboard settings">
</div>

## Speed and size

Measured on one PC (i7-14700K, RTX 4080, 1440p + 1080p). Yours will differ. [Full numbers](docs/PERFORMANCE.md).

| | Typical | Worst seen |
|---|---|---|
| Overlay appears | 80 ms | 213 ms |
| 1440p screenshot reaches the clipboard | 56 ms | 85 ms |
| Idle CPU | 0 ms over 12 s | |
| Installer | 2.5 MB | |

While you are selecting, the overlay briefly uses about 82 MB across two monitors, then gives it back.

## Alpha status

This is an early release. Not yet tested: pasting into browsers, Discord or Office, HDR, mixed display scaling, real
sleep and wake, games and recording software, and Windows 10. Known issue: text recognition can miss rows of digits.
See the [test report](docs/TESTING.md) and [open issues](https://github.com/fbindakheel/clippa/issues).

## Uninstall

**Settings › Apps › Installed apps › Clippa.** Your screenshots and the settings in `%LOCALAPPDATA%\Clippa` are kept.

## Build from source

Needs Rust 1.96+ and the Visual Studio C++ build tools.

```powershell
cargo build --release
cargo test --lib
powershell -File tools\package.ps1   # installer and checksums; needs Inno Setup in tools\vendor\inno
```

[Architecture](docs/ARCHITECTURE.md) · [Measurements](docs/PERFORMANCE.md) · [Testing](docs/TESTING.md) ·
[Roadmap](docs/ROADMAP.md)

<sub>Screenshots are rendered by the app's test harness using made-up sample data.</sub>
