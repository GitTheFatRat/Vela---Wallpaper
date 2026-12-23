# Vela

Vela is a desktop wallpaper runner for Windows 10 and Windows 11, written in Rust. It renders videos, WGSL shaders, and still or animated images behind desktop icons without embedding a WebView.

## Features (v1)

- **Native video playback:** Zero-copy Media Foundation + D3D11 NV12 playback inside `vela-engine.exe` with HLSL post-processing (BT.709/BT.601, brightness/contrast/saturation, fit modes, CAS sharpness), plus lazy `ffmpeg` + `wgpu` fallback (`DX12 -> Vulkan -> GL -> DX12 WARP`).
- **Media types:** MP4/MKV/WebM/MOV videos, PNG/JPG/GIF/WebP images, and WGSL shaders.
- **Multi-monitor & efficiency:** Per-monitor independent swapchains for mixed refresh rates and DPI scales, Adaptive FPS, Soft/Deep Pause (fullscreen, maximized, process blacklist, battery/Battery Saver), Crash Guard Safe Mode, and `BELOW_NORMAL_PRIORITY_CLASS`.
- **Desktop integration:** Win32 `WorkerW` attachment (Win 10 & Win 11 24H2+), `TaskbarCreated` recovery, System Tray (`Open Vela`, `Pause/Resume`, `Next`, `Restore Windows Wallpaper`, `Quit`), optional Start with Windows, and single-instance Named Pipe IPC (`\\.\pipe\vela-engine`).
- **Control panel (`vela-ui.exe`):** `egui` UI that exits cleanly to free RAM when closed; local library with cached thumbnails and `.vela` package import/export, playlists with custom rotation intervals and schedules, Dark/Light theme, EN/VI localization, redacted System Report export, and cache cleanup.
- **Boost FPS & addons:** On-demand GitHub Releases resolver with `SHA-256` verification (or explicit consent), portable isolation, and offline FPS interpolation (`2x`, `4x`, `60`, `120`, `144`, or custom target FPS) via `ffmpeg` + `rife-ncnn-vulkan` with optional CAS/unsharp sharpening.

Not included in v1:
- Web/HTML/JS wallpapers or embedded WebView engines.
- Real-time AI frame interpolation during live playback.
- Audio playback backend (volume slider is stored for future use and marked unavailable in UI).
- Cloud gallery, user accounts, audio visualizer, 2.5D parallax, or Linux backends.

## Repository Layout

```text
vela/
├── crates/
│   ├── vela-core/      # Config, HardwareProbe, .vela parser, library, playlists, Boost, IPC, i18n
│   ├── vela-engine/    # Background daemon, WorkerW, MF+D3D11 zero-copy, wgpu fallback, tray
│   └── vela-ui/        # On-demand egui control panel over Named Pipe IPC
├── locales/            # en.toml and vi.toml (100% key parity)
├── scripts/            # package-portable.ps1
└── docs/               # Architecture, spec, coding rules, design, QA bug log, manual checklist
```

## Build & Package

```powershell
cargo test --workspace --no-fail-fast
cargo build --release --workspace
.\scripts\package-portable.ps1
```

Portable mode activates when `portable.flag` exists next to the executables or `storage.portable_mode = true`. In portable mode, Vela keeps all data under the executable directory and does not scan host `PATH` for `ffmpeg`/`rife-ncnn-vulkan`.

## RTSS / MSI Afterburner

If you run RivaTuner Statistics Server (RTSS) or MSI Afterburner, add both `vela-engine.exe` and `vela-ui.exe` to RTSS and set `Application detection level = None` so OSD overlays do not hook the wallpaper or control panel swapchains.

## License

TODO.
