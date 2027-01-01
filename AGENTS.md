# Working on Clippa

Rules that protect the person whose computer you are on:

- **Never open the real clipboard in a test.** Clipboard suites run on a private window station
  (`clippa-qa clip …`). Everything else runs with `CLIPPA_BLOCK_CLIPBOARD` set, which makes opening a clipboard fail.
  Set it yourself before starting `clippa.exe` by hand. Test windows are real, and a person can click their buttons.
- Kill every window a test opened, including after a failed check.
- Do not change Windows settings, end other programs, or make the repository public.

Code:

- The resident process (`resident.rs`) must not load Direct2D, COM or a GPU driver, and must not poll.
- Only `ClipboardGuard` opens the clipboard, and only the helper process writes to it.
- Every `unsafe` block has a `SAFETY` comment; clippy enforces it in the library and the app.
- Before a commit: `cargo fmt`, `cargo clippy --all-targets -- -D warnings`, `cargo test --lib`.
- After touching clipboard code: `clippa-qa clip alternate 1000`, `clip faults`, `clip hung`, `clip blocked`.
- After touching capture or UI code: `clippa-qa e2e` and `clippa-qa windows DIR`. They take over the screen briefly.
- Use `--profile fast` to iterate. Published numbers come from `--release`.
