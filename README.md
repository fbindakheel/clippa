# Clippa

A small native screenshot tool for Windows 11 x64, written in Rust on plain Win32 and Direct2D. It waits in the
tray using about 2 MB of memory, and its main job is to get a screenshot onto the clipboard without ever
blocking anyone else's copy and paste.

**Status: `v0.1.0-alpha`, unsigned.** See [what has and has not been tested](docs/TESTING.md).

## Install

1. Download `Clippa-0.1.0-alpha-setup-x64.exe` from the release page and check it against `SHA256SUMS.txt`:
   `Get-FileHash .\Clippa-0.1.0-alpha-setup-x64.exe`
2. Run it. It installs for your account only and does not ask for administrator rights. The file is not
   code-signed, so SmartScreen may warn about an unknown publisher.

**Portable:** put `Clippa-0.1.0-alpha-portable-x64.exe` in a folder with an empty file named `clippa.ini`. Settings
then stay in that folder.

**Uninstall:** Settings › Apps › Installed apps › Clippa. Settings in `%LOCALAPPDATA%\Clippa` and your screenshots
are kept; delete them yourself if you want them gone.

## Shortcuts

| Keys | Action |
|---|---|
| PrtSc, or Win+Shift+S (see below) | Region |
| Alt+PrtSc | Active window |
| Ctrl+PrtSc | Full screen |
| Ctrl+Shift+PrtSc | Repeat last region |
| Esc / Enter / Ctrl+C / Ctrl+S | In the overlay: cancel / confirm / copy / save |

Releasing the mouse copies at once. Hold Shift to adjust the selection first, then press Enter. All shortcuts can be
changed in Settings.

**Win+Shift+S** belongs to Windows, so Clippa cannot simply register it. Settings explains the conflict and offers an
opt-in override, which uses a keyboard hook while Clippa runs. Clippa never changes Windows settings or removes
Snipping Tool. If Print Screen still opens Snipping Tool, Settings links to the Windows option that controls it.

## Features

Region, freeform, window, monitor, all-monitor, delayed and repeat capture; an editor with arrows, shapes, pen,
highlighter, text, numbers, blur, pixelate, permanent redaction, crop, resize and rotate; PNG, JPEG, WebP and BMP; local
text recognition; pin on top; optional history and auto save. No telemetry, accounts or uploads. The only network
request is the update check, and only when you press its button.

## Build

Needs Rust 1.96+ and the Visual Studio C++ build tools.

```
cargo build --release
cargo test --lib
powershell -File tools\package.ps1
```

More: [architecture](docs/ARCHITECTURE.md) · [measurements](docs/PERFORMANCE.md) · [testing](docs/TESTING.md) ·
[roadmap](docs/ROADMAP.md)
