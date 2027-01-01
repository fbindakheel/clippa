# Architecture

One executable plays several roles, each in its own process:

```
clippa.exe (resident: tray, shortcuts)
  └─ clippa.exe --capture …            one capture, overlay, preview; then exits
       └─ clippa.exe --clipboard-helper  writes the clipboard; then exits
```

Settings, editor and history are separate short-lived processes too. Windows reclaims their memory, GPU and GDI
resources on exit, so the resident process stays small and cannot leak them.

## Clipboard

`EmptyClipboard` sends a message to the previous clipboard owner and waits for it. If that program hangs, a simple
screenshot tool freezes *while holding the clipboard*, and copy and paste stops everywhere. We measured about 5 s. So:

1. The worker prepares every format (PNG, CF_DIBV5) in shared memory before the clipboard is touched.
2. The helper checks that the previous owner responds. If not, it does not open the clipboard.
3. It opens with bounded retries, and checks the sequence number so a newer copy is never overwritten.
4. It empties, sets, closes and exits. Nothing is rendered on demand, so data outlives Clippa.
5. A watchdog ends the helper if it holds the clipboard longer than 750 ms. Windows then releases it.
6. On failure the screenshot stays on screen with Retry and Save. Only pressing Retry may wait for a hung owner.

## Capture

GDI `BitBlt` is the default: it needs no session, and a cold DXGI duplication took about 270 ms per monitor against
25–40 ms for GDI. DXGI takes one frame for HDR monitors (tone-mapped to SDR) or when GDI returns only black.
`PrintWindow` covers windows that are partly hidden. Windows.Graphics.Capture was ruled out on design grounds (session
setup, capture border) and was not benchmarked.

## Drawing

Immediate-mode controls on Direct2D. Everything uses the software target, which avoids loading a GPU driver, except the
editor, whose zoom and pan benefit from the GPU. A UI Automation provider exposes the controls to screen readers.
