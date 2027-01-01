# Test results for v0.1.0-alpha

Run on the computer described in [PERFORMANCE.md](PERFORMANCE.md).

## Passed

- 3,000 screenshot copies alternating with 3,000 text copies: no failures (private clipboard).
- 1,000 complete captures through the real program, pixel-checked, copying off; 1,000 in-process desktop captures with no
  handle, GDI or memory growth; 12 overlapping captures.
- 300 copies while three processes kept locking the clipboard.
- Clipboard locked for 4 s: bounded, holder named, retry works. Newer text is never overwritten.
- Hung clipboard owner: refused without locking, explicit retry works.
- Helper killed 120 times: the clipboard never stayed locked.
- Data remains after Clippa exits; pasted exactly by WinForms and WPF test programs.
- Region, freeform, window, monitor, full-screen, all-monitor and repeat capture, pixel-exact, including negative
  coordinates and a region across two monitors. Cancel, adjust, covered window.
- Worker killed; second instance; *simulated* Explorer restart, resume and display-change messages.
- Preview, editor and settings windows; a settings change through UI Automation.
- Silent install, upgrade over a running copy, uninstall while running.

## Known problems

- Text recognition missed a row of digits ("4111 1111 1111 1111") in the sample image.
- The first overlay after a quiet period can take longer than 100 ms.
- The freeform test needs the real mouse to stay still, because both feed the same window.

## Not tested

HDR monitors, a real 4K monitor, mixed scaling, real sleep/hibernate, unplugging a monitor, a real Explorer restart,
24-hour run, games and exclusive full screen, protected content, Instant Replay, OBS, pasting into browsers, Discord,
Office or Notepad, screen readers in real use, pressing Win+Shift+S on a real keyboard with the override on, history and
pin in live use, Windows 10.
