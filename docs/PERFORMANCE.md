# Measurements

Release build, 2027-01-01. Windows 11 Pro 26300, i7-14700K, 32 GB, RTX 4080; 2560×1440 at 280 Hz and 1920×1080, both SDR
at 100 %. Other programs were running and the computer was in use. Reproduce with `clippa-qa`.

| | Target | Measured |
|---|---|---|
| Idle private working set | 5–15 MB | 1.6 MB |
| Idle private commit | | 2.2 MB |
| Resident peak working set | | 13.5 MB |
| Idle CPU | ~0 % | 0 ms of CPU time in 12 s |
| Idle handles | | 161 |
| Overlay visible after trigger | < 100 ms | p50 80, p95 100, **max 213 ms** (n=20) |
| Selection repaint | 3.6 ms per frame at 280 Hz | median 0.9 ms; **first full paint about 16–20 ms** |
| Confirm → clipboard, 800×600 | < 150 ms | p50 24, p95 26 ms |
| Confirm → clipboard, 1920×1080 | < 150 ms | p50 40, p95 42 ms |
| Confirm → clipboard, 2560×1440 | < 150 ms | p50 56, p95 74 ms |
| Confirm → clipboard, 3840×2160 (synthetic image) | < 150 ms | p50 105, p95 128 ms |
| Clipboard held, 4K image | minimal | p50 14, max 21 ms |
| Capture, primary monitor / both | | p50 25 / 40 ms |
| Program / installer size | < 10 MB | 1.0 / 2.5 MB |

Short-lived processes, while open and still:

| | Private working set | Commit | Peak working set | GPU memory | GPU use |
|---|---|---|---|---|---|
| Overlay over both monitors | 82 MB | 84 MB | 130 MB | 0 | 0 % |
| Settings | 9 MB | 12 MB | 37 MB | 0 | 0 % |
| Editor, small image | 44 MB | 104 MB | 84 MB | 30 MB | 0 % |
