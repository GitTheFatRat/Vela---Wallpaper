# Vela — Feature Truth Matrix (End-to-End Runtime Audit)

> Nhật ký kiểm chứng độc lập 10 vòng ("Thật hay Bù nhìn"). Không ghi đè [QA_BUG_LOG.md](QA_BUG_LOG.md).
> **Trạng thái:** Đã hoàn tất Truth Fix Loop (`WAVE 1/4 -> 4/4`) và **Vela v1.1 (`Hướng B + Hướng C`, Wave 1/4 -> 4/4)**. Còn `0` `BROKEN`, `0` `STUB`, `0` `PARTIAL`. Các mục `TRUTH-012`, `016`, `019`, `022` đã được nâng cấp thật ở v1.1 (chi tiết mục 20).

## 1. Hiện trạng Repo, Binary và Baseline

- **VCS:** Không có thư mục `.git` (`Test-Path '.git'` = `False`).
- **Source mới nhất:**
  - `crates/vela-ui/src/thumbnails.rs` — `12/22/2026 12:21:32 PM`
  - `crates/vela-engine/src/platform/windows/taskbar_accent.rs` — `12/22/2026 12:20:34 PM`
  - `crates/vela-ui/src/state.rs`, `crates/vela-engine/src/platform/windows/tray.rs`, `crates/vela-engine/src/daemon.rs` — `12/22/2026 12:20:22 PM`
  - `crates/vela-ui/src/pages/settings.rs`, `crates/vela-ui/src/pages/library.rs`, `crates/vela-ui/src/app.rs` — `12/22/2026 12:19:59 PM`
- **Trạng thái binary cục bộ (chỉ đọc):**

| Binary | Kích thước (bytes) | LastWriteTime | So với source mới nhất |
| --- | ---: | --- | --- |
| `target\release\vela-engine.exe` | 7,916,032 | `12/22/2026 12:23:13 PM` | Mới nhất (khớp Part A/B) |
| `target\release\vela-ui.exe` | 14,507,008 | `12/22/2026 12:23:20 PM` | Mới nhất (khớp Part A/B) |
| `target\debug\vela-engine.exe` | 24,519,680 | `12/22/2026 11:24:31 AM` | Cũ (trước Part A/B) |
| `target\debug\vela-ui.exe` | 60,124,160 | `12/21/2026 10:16:46 PM` | Cũ (trước Wave 4 & Part A/B) |

- **Xác nhận các bản vá gần nhất có mặt trong repo:**
  - `crates/vela-engine/src/platform/windows/taskbar_accent.rs` + `TaskbarConfig` (`config.rs:46`) + `TaskbarGuard` (`daemon.rs:1612`) + `sync_taskbar_config` (`daemon.rs:645`) + Tray `WM_TIMER` 350ms & `TaskbarCreated` (`tray.rs:94-95,314-344`).
  - Part A1: `CREATE_NO_WINDOW` cho subprocess trong `boost_runner.rs` + `shutdown_background_workers()` trong `Drop for VelaUiApp` (`app.rs:14-18`). Lưu ý `rife-ncnn-vulkan.exe` (CUI subsystem 3) vẫn tự sinh `conhost.exe` ẩn trên Windows 10.
  - Part A2: `safe_preview_stem()` (`thumbnails.rs`) + giới hạn `entry.id <= 64` + tooltip lỗi thumbnail + tự clear lỗi/backfill khi cài `ffmpeg` hoặc `relink`.
  - Part A3: `should_present_frame` (`daemon.rs:1226`) giới hạn tần suất upload/present ở nhánh `VideoMf` theo `config.performance.max_fps`.
- **Baseline test (từ lần chạy kiểm duyệt ngay trước Vòng 1, source không đổi từ `12:21:32 PM`):** `194 passed / 0 failed / 1 ignored` (`vela-core: 96/0/1`, `vela-engine: 71/0/0`, `vela-ui: 27/0/0`; test bỏ qua duy nhất: `live_github_metadata_uses_native_tls_without_panic`). Không tạo file test tạm ở Vòng 1.

## 2. Quy ước Nhãn

- `REAL`: đã chứng minh đầu-cuối bằng thực thi runtime (pixel diff, output file/ffprobe, trạng thái IPC/mock).
- `PARTIAL`: có nối thực thi thật nhưng thiếu nhánh/biên, hardcode tham số, hoặc fallback âm thầm thiếu thông báo.
- `STUB`: có UI/Config/IPC (kể cả trả `Ack`), nhưng không có tác dụng thực tế hoặc chỉ ghi state/log/no-op.
- `BROKEN`: có nối thực thi nhưng sai kết quả, đen màn hình, kẹt trạng thái hoặc lỗi runtime.
- `HONESTLY_SCOPED`: đã giới hạn phạm vi v1.0 rõ ràng và trung thực trên UI/IPC/doc (disable control chưa hỗ trợ, trả `IpcResponse::Error("unsupported")` thay vì `Ack` giả, hoặc ghi chú legacy IPC alias).
- `NEEDS_MANUAL`: bắt buộc kiểm trực quan trên desktop Windows 10 thật.

> Lưu ý Vòng 1: Các dòng đã có bằng chứng tĩnh chắc chắn (0 caller / hàm no-op / cảnh báo "not implemented yet" / hardcode bỏ qua tham số) được gắn nhãn sơ bộ `STUB` hoặc `PARTIAL` để kiểm chứng lại ở Vòng 2–9. Các dòng có nối đầy đủ trong code được gắn `NEEDS_MANUAL` hoặc `PARTIAL (chờ test runtime Vòng X)` — **không** đánh `REAL` trước khi có bằng chứng chạy thật.

## 3. Bảng Kiểm kê & Bản đồ Nối dây (32 Config fields, 12 `IpcRequest`, 8 `DaemonCmd`, toàn bộ UI & Tray)

### 3.1 Cấu hình `Config` (`crates/vela-core/src/config.rs`)

| ID | Vòng | Tính năng | Nơi chỉnh (UI/Config/Tray/IPC) | Đường thực thi thật | Nhãn | Bằng chứng thật | Gợi ý sửa |
| --- | --- | --- | --- | --- | --- | --- | --- |
| T-CFG-01 | 2 | `graphics.renderer` (`Auto`/`Dx12`/`Vulkan`/`Gl`) | UI Graphics (`settings.rs`), `config.toml` | `build_backend_order` (`renderer/mod.rs`), `build_daemon_backend_order` (`post_renderer.rs`), `prefers_wgpu_renderer` (`daemon.rs`) | REAL | Wave 1: `TRUTH-001` PASS; bỏ hardcode `["dx12","vulkan"]`, route `Vulkan`/`Gl`/override sang `wgpu` cho cả Video & Image (DX11 cố định cho native MF) | — |
| T-CFG-02 | 2 | `graphics.gpu_preference` | UI Graphics text input (`settings.rs`), `config.toml` | `select_dxgi_adapter` / `create_d3d11_device_for_preference` (`d3d11_mf.rs`) + `post_renderer.rs` | REAL | Wave 4: `TRUTH-002` PASS; nối `low_power`/`high_performance`/tên GPU vào cả D3D11/MF lẫn `wgpu` | — |
| T-CFG-03 | 2 | `graphics.cached_probe` | UI Graphics chỉ đọc (`settings.rs`), `config.toml` | `main.rs --probe` truyền RAM/VRAM thật (`query_system_memory_mb`, `query_adapter_vram_mb`); `run_daemon` lưu `cached_probe` khi stale và `config.toml` tồn tại | REAL | Wave 4: `TRUTH-002` PASS | — |
| T-CFG-04 | 7 | `performance.pause_mode` (`Auto`/`Soft`/`Deep`) | UI Performance (`settings.rs`), `config.toml` | `resolve_pause_mode` (`guard.rs`) dùng trong `SetPaused`; `initial_state.tier = detected_tier` từ hardware probe thật | REAL | Wave 2: `TRUTH-018` PASS; `Auto`/`Soft`/`Deep` tôn trọng `HardwareTier` thật | — |
| T-CFG-05 | 7 | `performance.adaptive_fps` | UI Performance checkbox (`settings.rs`), `config.toml` | `guard.rs` tính `GuardDecision::Occluded { target_fps }` -> `daemon.rs` lưu `guard_target_fps` -> `effective_cap_fps()` | REAL | Wave 2: `TRUTH-018` PASS | — |
| T-CFG-06 | 7 | `performance.occlusion_fps` | UI Performance slider (`settings.rs`), `config.toml` | `guard.rs` -> `daemon.rs` `guard_target_fps` -> `effective_cap_fps()` | REAL | Wave 2: `TRUTH-018` PASS | — |
| T-CFG-07 | 4 | `performance.max_fps` | UI Performance slider (`settings.rs`), `config.toml` | `should_present_frame` với `effective_cap_fps()` ở cả `VideoMf` lẫn `render_tick_wgpu` (`Video`/`Shader`); `primary_monitor_refresh_hz()` (`EnumDisplaySettingsW`) | REAL | Wave 1 & 2: `TRUTH-011` & `TRUTH-018` PASS | — |
| T-CFG-08 | 7 | `performance.battery_pause` | UI Performance checkbox (`settings.rs`), `config.toml` | `power.rs` (`GetSystemPowerStatus`) -> `guard.rs` -> `daemon.rs` | REAL | `TR7_WIRED_OK`; `guard.rs` PASS (API Win32 nối thật) | Cần máy pin thật để kiểm trực quan thêm |
| T-CFG-09 | 7 | `performance.battery_saver_pause` | UI Performance checkbox (`settings.rs`), `config.toml` | `power.rs` (`SystemStatusFlag == 1`) -> `guard.rs` -> `daemon.rs` | REAL | `TR7_WIRED_OK`; `guard.rs` PASS | Cần máy laptop/pin để kiểm thêm |
| T-CFG-10 | 7 | `performance.process_blacklist` | UI Performance input/chips (`settings.rs`), `config.toml` | `system_guard.rs` (`QueryFullProcessImageNameW`) -> `guard.rs` (basename, trim, ASCII case-insensitive) | REAL | `truth_r7_blacklist_valorant_roblox_and_pause_mode_tier_matrix` PASS | — |
| T-CFG-11 | 2 | `performance.hwaccel_mode` (`Auto`/`D3d11va`/`Sw`) | `config.toml` | Tách biệt `Auto`/`D3d11va`/`Sw` trong `daemon.rs`, live reload qua `apply_reloaded_config`, `active_backend: Arc<AtomicU8>` báo `ffmpeg-pipe (d3d11va)/(sw)/(sw fallback)` | REAL | Wave 1: `TRUTH-003` & `TRUTH-005` PASS | — |
| T-CFG-12 | 2 | `performance.video_backend` (`Auto`/`NativeMf`/`Ffmpeg`) | `config.toml` | Live reload trong `apply_reloaded_config`; `reconcile_mf_fps` + `GetSampleDuration()` cho `mkv`/`webm`; thông báo fallback rõ cho `0xC00D5212` (HEVC) | REAL | Wave 1: `TRUTH-003` & `TRUTH-010` PASS | — |
| T-CFG-13 | 6 | `display.mode` (`PerMonitor`/`Clone`/`Span`) | UI Displays dropdown (`settings.rs`), `config.toml` | `Clone`/`Span` đã disable trong UI (chỉ hỗ trợ `PerMonitor` ở v1.0); `WM_DISPLAYCHANGE` đã nối để resync màn hình | HONESTLY_SCOPED | Wave 4: `TRUTH-017` PASS (`settings.display.clone_span_v1_note` + `take_display_changed()`) | v1.x nếu làm `Clone`/`Span` |
| T-CFG-14 | 4 | `display.fit_mode` (`Fill`/`Fit`/`Stretch`/`Center`) | UI Displays (`settings.rs`), Inspector (`inspector.rs`), `config.toml` | `post_pass.hlsl` (D3D11) & `post_pass.wgsl` (wgpu) | REAL | Readback `32x64` portrait trên `64x32` target (cả HLSL & WGSL trùng khớp): `Fill 0.0%`, `Fit 75.0%`, `Stretch 0.0%`, `Center 50.0%` black | — |
| T-CFG-15 | 6 | `display.crossfade_ms` | UI Displays slider (`settings.rs`), `config.toml` | Slider đã disable trong UI kèm ghi chú v1.0 (`settings.display.crossfade_v1_note`); `post_renderer.rs` giữ trường `self.crossfade` | HONESTLY_SCOPED | Wave 4: `TRUTH-017` PASS | v1.x nếu làm 2-texture crossfade |
| T-CFG-16 | 4 | `audio.master_volume` | UI Displays slider (`settings.rs`), `config.toml` | Slider đã mở; `daemon.rs` -> `AudioSharedState` -> `audio.rs` (MF PCM + WASAPI shared render) | REAL | v1.1 Wave 4 (`TRUTH-012`): `audio_gating_gain_pcm16_and_other_session_rules` + IPC `SetMasterVolume` PASS (bỏ lỗi `unsupported`) | Giới hạn: chỉ nhánh native MF video ở `1.00x`; `ffmpeg-pipe` WebM/MKV chưa bật âm thanh |
| T-CFG-17 | 4 | `audio.muted` | UI Displays checkbox (`settings.rs`), Tray, `config.toml` | Checkbox & Tray `Mute/Unmute` đã mở; `audio_shared.set_muted` ngắt WASAPI & bỏ decode PCM khi bật | REAL | v1.1 Wave 4 (`TRUTH-012`): IPC `SetMuted`/`ToggleMute` + `audio.rs` PASS | — |
| T-CFG-18 | 4 | `audio.auto_mute_fullscreen` | UI Displays checkbox (`settings.rs`), `config.toml` | `daemon.rs::update_guard` đẩy `is_fullscreen_active()` sang `audio_shared.set_fullscreen_active` | REAL | v1.1 Wave 4 (`TRUTH-012`): unit test `should_play_audio_base` PASS | Kiểm trực quan thêm khi chơi game fullscreen |
| T-CFG-19 | 4 | `audio.auto_mute_other_audio` | UI Displays checkbox (`settings.rs`), `config.toml` | `audio.rs` poll WASAPI `IAudioSessionManager2` + `IAudioMeterInformation::GetPeakValue` mỗi 750ms (bỏ qua PID của Vela) chỉ khi âm thanh đang bật | REAL | v1.1 Wave 4 (`TRUTH-012`): unit test `is_other_session_audible` PASS | — |
| T-CFG-20 | 9 | `storage.portable_mode` | UI Displays checkbox (`settings.rs`), `--portable`, `portable.flag`, `config.toml` | `resolve_app_paths_with_config` (`paths.rs`), `find_system_binary_with_mode` (`addons.rs`), `build_startup_command` (`daemon.rs`) | REAL | `TR9_PORTABLE_OK`: ưu tiên `portable.flag > exe_dir/config.toml > app_data/config.toml`; cô lập `tools/` & `cache/` khi portable | — |
| T-CFG-21 | 9 | `storage.auto_setup_addons` | UI Displays (`settings.rs`), Addons (`addons.rs`), `config.toml` | Mặc định `false`; `state.rs` gọi `start_addon_setup(false)` khi mở `vela-ui` | REAL | `truth_r9_portable_priority_vietnamese_special_chars_and_binary_isolation` PASS | — |
| T-CFG-22 | 3 | `storage.boost_cache_max_mb` | `config.toml`, Cache card (`addons.rs`) | `boost_runner.rs` gọi `vela_core::boost::cleanup_lru_cache` sau `commit_boost_output` (bảo vệ file mới xuất) | REAL | Wave 4: `TRUTH-007` PASS | — |
| T-CFG-23 | 8 | `storage.addons_dir` | `config.toml`, Settings chỉ đọc (`settings.rs`) | `paths.rs` đọc & validate `storage.addons_dir` khi `!portable` (chặn null/`..`); khóa `tools/` khi `portable` | REAL | Wave 4: `TRUTH-021` PASS (`truth_r8_storage_addons_dir_and_cache_dir_ignored_by_paths_rs`) | — |
| T-CFG-24 | 8 | `storage.cache_dir` | `config.toml`, Settings chỉ đọc (`settings.rs`) | `paths.rs` đọc & validate `storage.cache_dir` khi `!portable` (chặn null/`..`); khóa `cache/` khi `portable` | REAL | Wave 4: `TRUTH-021` PASS (`truth_r8_storage_addons_dir_and_cache_dir_ignored_by_paths_rs`) | — |
| T-CFG-25 | 9 | `general.language` (`En`/`Vi`) | Sidebar EN/VI (`app.rs`), `config.toml` | `set_language()` (`state.rs`) kiểm `config_locked` (`QA-BUG-022`), lưu `config.toml`, gửi `IpcRequest::ApplyConfig` sang tray | REAL | Wave 3: `TRUTH-023` PASS; parity EN/VI `227/227` (`ONLY_EN=0`, `ONLY_VI=0`) | — |
| T-CFG-26 | 9 | `general.start_with_windows` | UI Displays checkbox (`settings.rs`), `config.toml` | `sync_startup_on_boot()` gọi trong `run_daemon` (`daemon.rs`) + `apply_autostart_if_changed` khi `ReloadConfig` | REAL | Wave 3: `TRUTH-024` PASS + `wave3_vn_utc_offset_and_boot_autostart_mock` | — |
| T-CFG-27 | 8 | `general.check_updates` | UI Diagnostics (`diagnostics.rs`), `config.toml` (`general.update_repo`) | Đọc `general.update_repo` (strict `owner/repo`, mặc định `None`); khi hợp lệ chạy `check_github_updates_live` qua `ureq` + `NativeTls` ở thread nền, không tự mở trình duyệt | REAL | v1.1 Wave 2 (`TRUTH-022`): `validates_github_repo_slug_and_parses_update_release_json` PASS | Mặc định `None` (chưa gắn repo cố định) |
| T-CFG-28 | 7 | `general.tray_hotkeys` | UI Performance (`settings.rs`), `config.toml` | `vela_core::hotkeys` + `tray.rs` (`RegisterHotKey`/`UnregisterHotKey`/`WM_HOTKEY`, gỡ cũ trước khi đăng ký mới, cảnh báo không crash nếu trùng phím); kèm `WTSRegisterSessionNotification` (`Win+L`) | NEEDS_MANUAL | v1.1 Wave 3 (`TRUTH-019`): `parses_formats_and_validates_hotkeys` + `lock_pause_state_preserves_manual_pause_across_unlock` PASS; chờ bấm thử phím thật & `Win+L` trên Windows 10 | — |
| T-CFG-29 | 5 | `taskbar.style` (`Off`/`Clear`/`Blur`/`Acrylic`) | UI Displays (`settings.rs`), `config.toml` | `accent_flags_for_policy` trả `0` chỉ cho `Off`, `0x02` cho mọi style active kể cả `Clear@0%`; `normalize_accent_gradient_color` đổi `Clear` `0x0000_0000 -> 0x00FF_FFFF` (alpha `0x00`) tránh quirk Win10 `19045.2965` fallback màu accent | NEEDS_MANUAL | Win10 `19045.2965` xác nhận `Clear@0% #FFFFFF` trong suốt sạch; unit test `policy_tests` + `TRUTH-014` PASS; chờ kiểm lại `#000000@0%` sau khi chép bản mới | — |
| T-CFG-30 | 5 | `taskbar.tint_color` | UI Displays color picker (`settings.rs`), `config.toml` | `build_taskbar_accent_policy` đóng gói `0xAABBGGRR`, reject TOML sai type/range | NEEDS_MANUAL | `TR5_PACKING_OK: #FF2040@50% => ABGR 0x804020FF`; chờ kiểm màu thật trên Win10 (mục 16) | — |
| T-CFG-31 | 5 | `taskbar.opacity` | UI Displays slider (`settings.rs`), `config.toml` | Clamp `0..=100`; `Clear` cho phép `alpha=0`; `Acrylic` ép `alpha >= 1` | NEEDS_MANUAL | `truth_r5_taskbar_config_compat_clamp_invalid_tint_and_abgr_packing` PASS; kiểm tay Win10 (mục 16) | — |
| T-CFG-32 | 5 | `taskbar.opaque_when_maximized` | UI Displays checkbox (`settings.rs`), `config.toml` | `DwmGetWindowAttribute(DWMWA_CLOAKED = 14)` + `is_fullscreen_popup_covering_monitor` (`WS_POPUP` >= 99% `rcMonitor`) trong `taskbar_accent.rs` | NEEDS_MANUAL | Wave 2: `TRUTH-013` code PASS; chờ kiểm tay Win32 + UWP cloaked trên Win10 thật (mục 16) | — |

### 3.2 Giao thức IPC (`IpcRequest` — 12 variants, `crates/vela-core/src/ipc.rs:60-78`)

| ID | Vòng | Tính năng | Nơi chỉnh (UI/Config/Tray/IPC) | Đường thực thi thật | Nhãn | Bằng chứng thật | Gợi ý sửa |
| --- | --- | --- | --- | --- | --- | --- | --- |
| T-IPC-01 | 9 | `IpcRequest::Ping` | Named Pipe | `daemon.rs` -> `IpcResponse::Pong` | REAL | Loopback pipe test PASS | — |
| T-IPC-02 | 9 | `IpcRequest::GetState` | Named Pipe, UI poll | `daemon.rs` -> `IpcResponse::State` (`active_backend` rỗng lúc đầu, chỉ gán sau init GPU & cập nhật khi fallback `d3d11va -> sw`) | REAL | Wave 1: `TRUTH-005` PASS | — |
| T-IPC-03 | 9 | `IpcRequest::SetPaused(bool)` | Tray, Named Pipe | `daemon.rs` -> `DaemonCmd::SetPaused` -> `resolve_pause_mode` theo `pause_mode` và `detected_tier` thật | REAL | Wave 2: `TRUTH-018` PASS | — |
| T-IPC-04 | 6 | `IpcRequest::NextWallpaper` | Tray, Named Pipe | `daemon.rs` -> `DaemonCmd::NextWallpaper`; `local_minute_of_day()` (`GetLocalTime`) + `next_shuffle_seed()` động | REAL | Wave 3: `TRUTH-015` PASS | — |
| T-IPC-05 | 9 | `IpcRequest::SetActiveWallpaper` | UI Apply (`inspector.rs`), Named Pipe | `daemon.rs` -> `DaemonCmd::SetActiveWallpaper`, kiểm `is_file()` + backup wallpaper gốc | REAL | Loopback pipe test PASS | — |
| T-IPC-06 | 4 | `IpcRequest::SetMuted(bool)` | Tray, Hotkey, Named Pipe | `daemon.rs` cập nhật `shared.muted`, `config.audio.muted` & `audio_shared.set_muted` (thêm `IpcRequest::ToggleMute`) | REAL | v1.1 Wave 4 (`TRUTH-012`): bỏ lỗi `unsupported`; `ipc.rs` round-trip PASS | — |
| T-IPC-07 | 4 | `IpcRequest::SetMasterVolume(f32)` | Named Pipe | `daemon.rs` sanitize finite `0..=1`, cập nhật `shared.master_volume` & `audio_shared.set_master_volume` | REAL | v1.1 Wave 4 (`TRUTH-012`): `qa_r8_bug_048` + `audio.rs` PASS | — |
| T-IPC-08 | 2 | `IpcRequest::SetSharpness(f32)` | Named Pipe | `ipc.rs` ghi chú rõ là legacy shorthand alias của `UpdatePlaybackParams` | HONESTLY_SCOPED | Wave 4: `TRUTH-004` PASS | — |
| T-IPC-09 | 4 | `IpcRequest::UpdatePlaybackParams` | Inspector live drag (`inspector.rs`), Named Pipe | `daemon.rs` -> `post_pass.hlsl` & `post_pass.wgsl` (`to_uniform_bytes_with_yuv` + `self.crossfade`) | REAL | Wave 1: `TRUTH-011` PASS; readback GPU cả HLSL & WGSL đổi đúng hướng & mạnh | — |
| T-IPC-10 | 9 | `IpcRequest::ApplyConfig` | `save_settings()`, `set_language()`, Named Pipe | `daemon.rs` -> `DaemonCmd::ReloadConfig` (re-activate khi đổi backend/hwaccel/renderer + tray + taskbar + autostart) | REAL | Wave 1 & 3: `TRUTH-003` & `TRUTH-023` PASS | — |
| T-IPC-11 | 9 | `IpcRequest::RestoreDefaultWallpaper` | UI Diagnostics (`diagnostics.rs`), Tray, Named Pipe | `daemon.rs` trả `Error(no_backup)` khi thiếu `original_wallpaper.txt`; gọi `backup_original_wallpaper_once` trước attach | REAL | Loopback & code audit PASS | — |
| T-IPC-12 | 9 | `IpcRequest::Shutdown` | UI Stop (`app.rs`), Tray Quit, Named Pipe | `daemon.rs` wake loop + teardown sạch (tray, taskbar, pipe, crash timestamps) | REAL | Loopback pipe test PASS | — |

### 3.3 Lệnh nội bộ `DaemonCmd` (8 variants, `crates/vela-engine/src/daemon.rs:127-140`)

| ID | Vòng | Tính năng | Nơi phát | Đường xử lý | Nhãn | Bằng chứng thật | Gợi ý sửa |
| --- | --- | --- | --- | --- | --- | --- | --- |
| T-CMD-01 | 9 | `SetActiveWallpaper` | IPC | `daemon.rs` | REAL | Đã kiểm chứng (`VideoMf`/`Image`/`Shader`) | — |
| T-CMD-02 | 9 | `SetPaused(bool)` | IPC, Tray | `daemon.rs` -> `resolve_pause_mode` | REAL | Wave 2: `TRUTH-018` PASS | — |
| T-CMD-03 | 9 | `SetSharpness(f32)` | IPC | `daemon.rs` (legacy alias của `UpdatePlaybackParams`) | HONESTLY_SCOPED | Wave 4: `TRUTH-004` PASS | — |
| T-CMD-04 | 9 | `UpdatePlaybackParams` | IPC | `daemon.rs` | REAL | Readback GPU Vòng 4 + Wave 1 `TRUTH-011` | — |
| T-CMD-05 | 6 | `NextWallpaper` | IPC, Tray | `daemon.rs` + `tick_playlists()` (mỗi 5s, `GetLocalTime`, seed động) | REAL | Wave 3: `TRUTH-015` PASS | — |
| T-CMD-06 | 9 | `ReloadConfig` | IPC | `daemon.rs` (`pending_reactivate_source`/`pending_renderer_reset`) | REAL | Wave 1: `TRUTH-003` PASS | — |
| T-CMD-07 | 9 | `RestoreDefaultWallpaper` | IPC, Tray | `daemon.rs` | REAL | Kiểm backup + detach + restore | — |
| T-CMD-08 | 9 | `Shutdown` | IPC, Tray, `CloseRequested` | `daemon.rs` | REAL | Dọn tray, taskbar, pipe, crash timestamps | — |

### 3.4 Giao diện `vela-ui` (`app.rs` & `pages/*.rs`)

| ID | Vòng | Tính năng | Nơi chỉnh (UI/Config/Tray/IPC) | Đường thực thi thật | Nhãn | Bằng chứng thật | Gợi ý sửa |
| --- | --- | --- | --- | --- | --- | --- | --- |
| T-UI-01 | 9 | Điều hướng 7 trang sidebar | `app.rs` | Đổi `state.page`; `Addons` gọi `refresh_addon_statuses` + `refresh_cache_sizes` | REAL | Audit `app.rs` + unit tests `vela-ui` | — |
| T-UI-02 | 9 | Đổi Dark/Light theme | `app.rs`, `state.rs` | `state.set_theme()` kiểm `config_locked` và lưu `UiTheme` xuống `config.toml` (`#[serde(default)]`) | REAL | Wave 3: `TRUTH-023` PASS | — |
| T-UI-03 | 9 | Nút EN/VI | `app.rs`, `state.rs` | `state.set_language()` kiểm `config_locked` + gửi `IpcRequest::ApplyConfig` sang tray; parity `227/227` key | REAL | Wave 3: `TRUTH-023` PASS; `ONLY_EN=0`, `ONLY_VI=0` | — |
| T-UI-04 | 9 | Nút Start / Stop engine | `app.rs`, `state.rs` | `resolve_engine_exe_in_dir`; `stop_engine` báo lỗi thật khi pipe chết; `shutdown_background_workers()` chờ cả `thumb_running` | REAL | Wave 3: `TRUTH-024` PASS | — |
| T-UI-05 | 9 | Library: Import / Import `.vela` / Drag & Drop | `pages/library.rs` | `rfd::FileDialog` + `state.import_paths` | REAL | Đã kiểm chứng core Vòng 8; dialog Win32 `rfd` nằm ở mục 16 | — |
| T-UI-06 | 9 | Library: Search / Tag chips / Favorites | `pages/library.rs` | `library.filter_entries` | REAL | Unit tests `library.rs` & `vela-ui` | — |
| T-UI-07 | 8 | Library: Card thumbnail & tooltip lỗi / missing Relink & Remove | `pages/library.rs` | `safe_preview_stem()` hash ID > 64 ký tự; tooltip rõ khi thiếu `ffmpeg`; `relink_entry` & cài `ffmpeg` xóa `failed_previews` | REAL | `THUMB_LONG_VN_OK=True size=15182 dims=640,360` | — |
| T-UI-08 | 9 | Inspector: Title / Tags / Favorite | `pages/inspector.rs` | `state.commit_inspector()` lưu xuống `library.json` | REAL | `vela-ui` tests + Vòng 8 | — |
| T-UI-09 | 4 | Inspector: Volume slider | `pages/inspector.rs` | Mở slider `Volume`; lưu `library.json` và gửi `ApplyConfig` khi thả kéo để `daemon.rs` cập nhật `entry_volume`; ghi chú trung thực giới hạn `1.00x` & `ffmpeg-pipe` | REAL | v1.1 Wave 4 (`TRUTH-012`): `truth_r4_audio_and_volume_path_is_stubbed_end_to_end` PASS | — |
| T-UI-10 | 4 | Inspector: Speed / Brightness / Contrast / Saturation / Sharpness / Fit mode | `pages/inspector.rs` | `UpdatePlaybackParams` -> `post_pass.hlsl` & `post_pass.wgsl` (`to_uniform_bytes_with_yuv`) + `effective_cap_fps()` | REAL | Readback thật HLSL & WGSL + Wave 1 `TRUTH-011` PASS; custom `.wgsl` nhận `build_custom_shader_uniforms` (`TRUTH-009` PASS, `diff_t0_t1 > 0`) | — |
| T-UI-11 | 8 | Inspector: Apply / Export `.vela` / Remove | `pages/inspector.rs`, `package.rs` | `PackageManifest` bổ sung 7 field `#[serde(default)]` (`tags`, `favorite`, `default_speed`, `default_brightness`, `default_contrast`, `default_saturation`, `default_sharpness`) kèm finite clamp | REAL | Wave 3: `TRUTH-022` PASS (`manifest_round_trip` & `truth_r8_library_crud_vela_security_cache_clear_and_addons_https`) | — |
| T-UI-12 | 6 | Playlists: Tạo / Xóa / Shuffle / Interval (15m/1h/24h/Custom) / Chọn item | `pages/playlists.rs`, `daemon.rs` | Lưu `playlists.json` + `tick_playlists()` (mỗi 5s), `local_minute_of_day()` (`GetLocalTime`), `next_shuffle_seed()` động | REAL | Wave 3: `TRUTH-015` PASS | — |
| T-UI-13 | 6 | Playlists: `ScheduleRule` & `MonitorAssignment` | `pages/playlists.rs` | Đầy đủ thêm/xóa `ScheduleRule` (`HH:MM`, chọn thứ tùy chọn) & `MonitorAssignment` (màn hình từ `EngineState.monitors` hoặc nhập tay -> playlist/wallpaper); chặn trùng/sai, lưu atomic & gửi `ApplyConfig` | REAL | v1.1 Wave 2 (`TRUTH-016`): `validates_hhmm_schedules_assignments_and_legacy_json_compat` PASS | Đa luồng video độc lập theo từng màn vẫn giới hạn |
| T-UI-14 | 9 | Settings: Nút Save | `pages/settings.rs` | `state.save_settings()` kiểm `config_locked`, ghi `config.toml`, gửi `IpcRequest::ApplyConfig` | REAL | `state.rs` unit tests PASS | — |
| T-UI-15 | 9 | Addons: Check / Open folder / Cancel / Install / Install (no SHA-256) / Retry / Remove / Locate | `pages/addons.rs` | `state.rs` + `addons.rs` (`ureq NativeTls`, swap backup, https-only) | REAL | Vòng 8 + `state.rs` unit tests PASS | — |
| T-UI-16 | 3 | Boost FPS: Chọn video / Browse / Target / Output res / Sharpen / Start / Cancel | `pages/addons.rs`, `boost_runner.rs`, `boost.rs` | `plan.rife_passes` chạy lặp 2x + `compute_safe_encode_fps`; `detected_display_size`, `detected_is_igpu`, `detected_vram_mb` từ hệ thống thật | REAL | Wave 2: `TRUTH-006` & `TRUTH-008` PASS | — |
| T-UI-17 | 9 | Cache card: Usage bar / Clear Boost Cache / Open folder | `pages/addons.rs`, `boost_runner.rs` | `clear_cache_dir` + tự gọi `cleanup_lru_cache` sau `commit_boost_output` | REAL | Wave 4: `TRUTH-007` PASS | — |
| T-UI-18 | 8 | Diagnostics: Active backend / Clear Preview Cache / Clear Boost Cache / Restore Wallpaper / Export System Report | `pages/diagnostics.rs`, `diagnostics.rs`, `state.rs` | `save_system_report()` ưu tiên `engine_active_backend`; `redact_personal_paths` che tên có dấu cách kể cả khi không có `\` cuối | REAL | Wave 3: `TRUTH-022` PASS | — |
| T-UI-19 | 8 | Diagnostics: `Check updates now` | `pages/diagnostics.rs` | Ô nhập `general.update_repo` (`owner/repo`) + nút `Save repo`; disable checkbox & `Check now` khi chưa cấu hình; chạy nền qua `ureq` + `NativeTls` khi hợp lệ | REAL | v1.1 Wave 2 (`TRUTH-022`): mock JSON & semver PASS | — |

### 3.5 System Tray (`crates/vela-engine/src/platform/windows/tray.rs` & `shell.rs`)

| ID | Vòng | Tính năng | Nơi chỉnh (UI/Config/Tray/IPC) | Đường thực thi thật | Nhãn | Bằng chứng thật | Gợi ý sửa |
| --- | --- | --- | --- | --- | --- | --- | --- |
| T-TRY-01 | 9 | `Open Vela` (menu + double-click) | Tray (`tray.rs:54,183,322`) | `spawn_vela_ui()` (`CREATE_NO_WINDOW`) | NEEDS_MANUAL | Nối code đầy đủ; cần kiểm trực quan trên Windows 10 thật (mục 16) | — |
| T-TRY-02 | 9 | `Pause / Resume` | Tray (`tray.rs:55,192`) | Đổi `shared.paused` + gửi `DaemonCmd::SetPaused` | NEEDS_MANUAL | Nối code đầy đủ (luôn `Deep`, xem `TRUTH-019`); kiểm menu + ngừng giải mã thật (mục 16) | — |
| T-TRY-03 | 9 | `Next wallpaper` | Tray (`tray.rs:56,201`) | Gửi `DaemonCmd::NextWallpaper` | NEEDS_MANUAL | Đã xác minh core IPC (`T-IPC-04`, lưu ý `TRUTH-015`); kiểm bấm trực tiếp trên Tray Windows 10 (mục 16) | — |
| T-TRY-04 | 9 | `Restore Windows wallpaper` | Tray (`tray.rs:58,204`) | Clear `active_wallpapers` + gửi `DaemonCmd::RestoreDefaultWallpaper` | NEEDS_MANUAL | Nối code đầy đủ; kiểm khôi phục nền gốc trên Windows 10 thật (mục 16) | — |
| T-TRY-05 | 9 | `Quit` | Tray (`tray.rs:61,210`) | Set `TRAY_SHUTDOWN` + gửi `DaemonCmd::Shutdown` | NEEDS_MANUAL | Nối code đầy đủ; kiểm dọn icon tray + taskbar + tiến trình con trên Windows 10 (mục 16) | — |
| T-TRY-06 | 4 | `TrayAction::ToggleMute` | Tray (`tray.rs:TRAY_CMD_TOGGLE_MUTE`), Hotkey `WM_HOTKEY` | Hiện `Mute`/`Unmute` trên menu tray EN/VI; đảo `shared.muted` và gửi `DaemonCmd::SetMuted` | NEEDS_MANUAL | v1.1 Wave 4 (`TRUTH-012`): `builds_localized_en_and_vi_tray_menu_labels` (6 mục) + round-trip PASS; chờ kiểm bấm tay trên Win10 | — |
| T-TRY-07 | 9 | Re-register sau `TaskbarCreated` | `tray.rs:314-318` | Gọi `add_tray_icon(hwnd)` + `reapply_taskbar_accent()` | NEEDS_MANUAL | Nối code đầy đủ; kiểm sau thao tác Restart `explorer.exe` trên Windows 10 (mục 16) | — |

## 4. Danh sách Ưu tiên Nghi vấn `STUB` / `PARTIAL` cho Vòng 2–9

1. **Chắc chắn `STUB` (0 thực thi thật — xác nhận & lập hồ sơ ở Vòng 6–8):**
   - `graphics.gpu_preference`, `graphics.cached_probe`
   - `display.crossfade_ms`
   - `audio.*` (4 field config) + `LibraryEntry.volume` + `IpcRequest::SetMuted` / `SetMasterVolume` + `TrayAction::ToggleMute`
   - `storage.addons_dir`, `storage.cache_dir` (`paths.rs` hardcode `"tools"` và `"cache"`)
   - `storage.boost_cache_max_mb` (`lru_cleanup` không có caller)
   - `general.tray_hotkeys` (`parse_hotkey` & `RegisterHotKey` không nối)
   - `general.check_updates` & `Check updates now` (`RELEASE_REPO_URL = None`)
   - `playlists` editor cho `ScheduleRule` và `MonitorAssignment`
2. **Nghi ngờ `PARTIAL` nặng (ưu tiên kiểm chứng runtime ngay ở Vòng 2–7):**
   - `graphics.renderer` không truyền vào `MediaGpuRenderer::init` / `D3d11WallpaperHost::init`
   - `display.mode` (`Clone`/`Span` chỉ log warn, fallback `PerMonitor`)
   - `performance.adaptive_fps` & `performance.occlusion_fps` (`daemon.rs:1123` bỏ rơi `target_fps`)
   - `performance.max_fps` chỉ cap `VideoMf`, chưa cap `Video` (ffmpeg)/`Shader`; `update_guard` hardcode `60` Hz
   - `playlists`: thiếu timer tự xoay theo `interval`; `current_minute_of_day()` dùng UTC thay vì local; seed shuffle hardcode `0x5645_4C41`; `IpcRequest::NextWallpaper` reset `idx=0`
   - `boost`: `display_dims` hardcode `(1920, 1080)`, `is_igpu=false`, `vram_mb=None`
   - `theme`: Dark/Light không lưu xuống `config.toml`
   - `IpcRequest::SetSharpness`: không có caller UI
   - `performance.hwaccel_mode` & `performance.video_backend`: không có control trên UI
3. **Cần đo đầu-cuối thật ở Vòng 2–5:**
   - Vòng 2: Library import/search/tags/favorites/relink/remove/export `.vela`/thumbnails (gồm 4K & ID > 64 ký tự)
   - Vòng 3: Playback video `MF+D3D11` vs `FfmpegPipe` vs ảnh tĩnh vs WGSL shader (có thực sự tôn trọng `video_backend` / `hwaccel_mode`?)
   - Vòng 4: Inspector sliders (`Speed`, `Brightness`, `Contrast`, `Saturation`, `Sharpness`, `FitMode`) đo pixel diff thật trên cả HLSL và WGSL
   - Vòng 5: Addons (mock HTTP, consent gate, SHA-256, swap commit) & Boost FPS (kiểm chứng `rife-ncnn-vulkan` thật sự nội suy frame hay lặp frame, có `conhost.exe` hay không)
   - Vòng 6–8: Guard/pause/battery/blacklist, IPC/i18n/System Report redaction, portable/autostart
   - Vòng 9: Danh sách kiểm tay Windows 10 (`taskbar.*`, tray, multi-monitor, RTSS, restart Explorer)

## 5. Kết quả Kiểm chứng Vòng 2 (Renderer, Video Backend & GPU Selection)

- **File test mới:** `crates/vela-core/tests/truth_r2_renderer_backend.rs` (2 pass + 5 `#[ignore = "TRUTH-001..005"]` đã chạy tay xác nhận FAIL). Không sửa `crates/*/src/*.rs`.
- **Workspace test:** `196 passed / 0 failed / 6 ignored` (`vela-core`: `98/0/6`, `vela-engine`: `71/0/0`, `vela-ui`: `27/0/0`).

| Mục kiểm | Yêu cầu đặt ra | Thực tế chạy | Bằng chứng thật | Kết luận |
| --- | --- | --- | --- | --- |
| `graphics.renderer` | `Vulkan` / `GL` / `Dx12` / `Auto` | `MediaGpuRenderer::init` hardcode `["dx12", "vulkan"]`; `renderer/mod.rs:75` dùng `GraphicsConfig::default()`; `d3d11_mf.rs` luôn D3D11 hardware; `EngineState.active_backend` lúc mới khởi động lấy từ `crash_state` (`"gl"`/`"vulkan"`) dù chưa init GPU | Headless `wgpu` RTX 3060: `dx12=Ok`, `vulkan=Ok (560.94)`, `gl=Ok (4.6.0)`, `dx12_warp=Ok`; `TRUTH-001` FAIL; `TRUTH-005` FAIL | `BROKEN` |
| `graphics.gpu_preference` | `low_power` / `high_performance` / tên GPU | `vela-core::probe` hỗ trợ đầy đủ, nhưng `vela-engine` có `0` hits; `post_renderer.rs:190` chỉ xét `is_laptop`, `d3d11_mf.rs:434` truyền adapter `None` | `truth_r2_probe_select_adapter_honors_renderer_and_gpu_pref` PASS; `TRUTH-002` FAIL (`gpu_preference_hits=0`) | `STUB` |
| `graphics.cached_probe` | Lưu/tái sử dụng kết quả GPU probe | `vela-engine` `0` hits; UI chỉ đọc nếu TOML có sẵn; `--probe` truyền `ram_mb=None, vram_mb=None` nên RTX 3060 12GB chỉ được gắn `tier=Medium` | `TRUTH-002` FAIL (`cached_probe_hits=0`); `vela-engine.exe --probe` -> `tier=Medium` | `STUB` |
| `video_backend = "auto"` / `"native-mf"` trên MP4 H.264 | MF+D3D11 zero-copy, không tạo `wgpu` | Chạy thật `gpu-copy-nv12`, `fps=25`, `mean_rgb=(244.0, 211.0, 32.0)` `luma=205.1`; `daemon.rs` không gọi `enumerate_adapters`/`wgpu::` ở nhánh MF/Image | `--probe-mf clip_h264.mp4`: `exit=0`, `30 frames / 124.78ms (4.16ms/f)` | `PARTIAL` (chưa live reload) |
| `video_backend = "auto"` / `"native-mf"` trên WebM VP9 & MKV H.264 | WebM rơi về `ffmpeg-pipe` (lazy), lỗi MF báo đúng fallback | `Auto` bỏ qua MF cho `.webm` dù trên Win10 này `--probe-mf clip_vp9.webm` **thành công** `gpu-copy-nv12` (`mean_rgb=(55,156,244)`); cả `.webm` lẫn `.mkv` đều đọc **`fps=13` thay vì `25`** từ `MF_MT_FRAME_RATE`; `bad.webm` fail `0xC00D3E84`; `activate_video_ffmpeg` gán `"ffmpeg-pipe"` nếu mở OK hoặc `""` nếu lỗi | `--probe-mf clip_vp9.webm` (`exit=0, fps=13, 3.58ms/f`), `clip_h264.mkv` (`exit=0, fps=13, 3.49ms/f`), `bad.webm` (`exit=1, 0xC00D3E84`) | `PARTIAL` |
| `video_backend` live `ReloadConfig` | Đổi backend ngay khi Save config | `apply_reloaded_config` (`daemon.rs:636-668`) chỉ gán `self.config = cfg`, không re-activate media | `TRUTH-003` FAIL (`apply_reloaded_config_switches_backend=false`) | `PARTIAL` |
| `hwaccel_mode` (`Auto`/`D3d11va`/`Sw`) | Tách chế độ HW/SW & báo fallback thật | `daemon.rs:895` gộp `Auto == D3d11va`; `ffmpeg` thực sự HW decode H.264 (`pix_fmt: d3d11`), `vp9.webm` không reinit `d3d11`; fallback `d3d11va->sw` không cập nhật `EngineState.active_backend` | `TRUTH-005` FAIL; `ffmpeg -v verbose` log thật | `PARTIAL` |
| `IpcRequest::SetSharpness` | Cập nhật sharpness qua IPC | Engine có nối `DaemonCmd::SetSharpness`, nhưng UI không gọi (0 hits), UI gửi `UpdatePlaybackParams` | `TRUTH-004` FAIL (`ui_SetSharpness_hits=0`, `ui_UpdatePlaybackParams_hits=1`) | `PARTIAL` |

- **Dọn dẹp `%TEMP%`:** `TEMP_CLEANED=True`, `TEMP_HW_CLEANED=True`.

## 6. Kết quả Kiểm chứng Vòng 3 (Boost FPS & RIFE Interpolation Truth)

- **File test mới:** `crates/vela-core/tests/truth_r3_boost.rs` (1 pass + 3 `#[ignore = "TRUTH-006..008"]`). Không sửa `crates/*/src/*.rs`.
- **Clip tổng hợp & dọn dẹp:** `moving_box.mp4` (`320x180`, `25fps`, `0.60s`, `15 frames`, khối trắng 40x40 trượt ngang +16 px/frame) và `testsrc2` (`320x180` / `640x360`). `TEMP_R3A_CLEANED=True`, `TEMP_R3B_CLEANED=True`, `0` tiến trình `rife`/`conhost` con sót lại.

| Hạng mục kiểm | Yêu cầu | Kết quả đo thật | Bằng chứng số liệu | Kết luận |
| --- | --- | --- | --- | --- |
| `25 -> 50fps` (`rife-v4.6 -n 30`) | Nội suy chuyển động thật (không lặp frame) | 30 PNG, `50/1 fps`, `duration=0.600000s`, `nb_frames=30`; centroid X đi đều `+8.0 px/frame` (đúng trung điểm của `+16 px` gốc) | Src: `55.5, 71.5, 87.5, 103.5...` (`mae=21.63`) -> Out: `55.5, 63.5, 71.5, 79.5, 87.5, 95.5, 103.5, 111.5...` (`mae=20.63-20.68`) | `REAL` |
| `25 -> 60fps` (`rife-v4.6 -n 36`) | Nội suy tỉ lệ lẻ (`2.4x`) thật | 36 PNG, `60/1 fps`, `duration=0.600000s`, `nb_frames=36`; centroid X trượt mượt ~`+6.6 px/frame` | Out: `55.5, 62.5, 68.7, 75.5, 81.73, 88.8, 95.5, 101.5, 108.53, 115.5, 122.36, 128.5` (`mae=20.63-20.70`) | `REAL` |
| Fallback `25 -> 60fps` (`rife-v2.3` không `-n`, `mult=4`) | Nội suy 4x (`60` PNG), giữ `0.60s` ở `60fps` | `rife-ncnn-vulkan` không `-n` chỉ chạy 1 pass `2x` (**`30` PNG thay vì `60`**); `ffmpeg -framerate 100 -vf fps=60` nén còn **`duration=0.300000s`, `nb_frames=18`** (nhanh gấp 2x, cắt nửa video) | `png=30`, `r_frame_rate=60/1`, `duration=0.300000`, `nb_frames=18`, `centroids: 55.5, 71.5, 87.5, 95.5, 111.5...`; `TRUTH-008` FAIL | `BROKEN` |
| `BoostSharpen` (`Off`/`Light`/`Medium`, `cas` & `unsharp`) | Đổi độ nét thật theo cấp độ | `FFMPEG_HAS_CAS=True`; cả `cas` lẫn `unsharp` tăng MAE & mean gradient đơn điệu theo cấp độ | `off: mae=0 grad=9.2163` \| `cas_light: 1.096 / 10.4094` \| `cas_medium: 1.2419 / 10.9541` \| `unsharp_light: 1.708 / 12.1031` \| `unsharp_medium: 2.6227 / 14.2975` | `REAL` |
| Hardcode UI & runner (`display_dims`, `is_igpu`, `vram_mb`) | `MatchDisplay` theo màn hình thật & cảnh báo 4K >120fps trên iGPU/VRAM yếu | `addons.rs:400,642` & `state.rs:1512` hardcode `(1920,1080)` (hạ 1440p/4K xuống 1080p); `addons.rs:551,645` & `boost_runner.rs:663` hardcode `false, None` (không bao giờ cảnh báo dù `boost.rs:181` có logic) | `truth_r3_boost_plan_emits_4k_warning_only_when_gpu_info_is_provided` PASS; `TRUTH-006` FAIL | `PARTIAL` |
| `storage.boost_cache_max_mb` & `lru_cleanup` | Tự dọn cache cũ khi vượt hạn mức | `0` caller trong `vela-ui`/`vela-engine`; chỉ dùng làm mẫu số thanh % ở `addons.rs:753,761` | `TRUTH-007` FAIL (`lru_cleanup_callers=0`) | `STUB` |
| Cancel giữa chừng & `conhost.exe` | Dừng sạch tiến trình con, không bung `conhost.exe` | Kill `rife` sau `350ms` dọn sạch (`leftover_rife=0`, `leftover_child_conhost=0`), nhưng **vẫn sinh `conhost.exe:18644`** làm con của `rife-ncnn-vulkan.exe` (CUI subsystem 3) dù đặt `CreateNoWindow=true` + redirect stdin/stdout/stderr | `RIFE_CANCEL: pid=8052 was_running_at_350ms=True child_conhosts=conhost.exe:18644 leftover_rife=0 leftover_child_conhost=0` | `PARTIAL` |

## 7. Kết quả Kiểm chứng Vòng 4 (Media Formats, Live Shaders & Pacing Truth)

- **File test mới / `#[cfg(test)]`:**
  - `crates/vela-core/tests/truth_r4_media_shaders.rs` (1 pass + 3 `#[ignore = "TRUTH-010..012"]`)
  - `crates/vela-engine/src/platform/windows/d3d11_mf.rs` (`truth_r4_hlsl_tests`: readback D3D11 thật)
  - `crates/vela-engine/src/renderer/post_renderer.rs` (`truth_r4_wgsl_tests`: readback wgpu thật + `TRUTH-009`)
  - `crates/vela-engine/src/media/image.rs` (`truth_r4_decodes_jpg_static_webp_and_animated_webp_frames`)
- **Workspace test:** `201 passed / 0 failed / 13 ignored` (`vela-core`: `100/0/12`, `vela-engine`: `74/0/1`, `vela-ui`: `27/0/0`). Đã dọn sạch `%TEMP%` (`TEMP_R4_FMT_CLEANED=True`, `TEMP_HEVC_CLEANED=True`).

### 7.1 Định dạng media & Custom `.wgsl` shader

| Định dạng | Kết quả thật | Bằng chứng | Kết luận |
| --- | --- | --- | --- |
| H.264 MP4 (`0.6s`, `2.0s`, `25fps`) | MF `gpu-copy-nv12`, `fps=25`, `luma=205.1` | `--probe-mf h264_06.mp4` / `h264_20.mp4`: `exit=0, fps=25, rgb=(244,211,32)` | `REAL` |
| VP9 WebM (`0.6s`, `2.0s`, `25fps`) | `ffprobe` = `25/1`, **MF báo `fps=13` cả 0.6s lẫn 2.0s** (`array_size=1`); `Auto` bỏ qua MF chuyển ffmpeg | `--probe-mf vp9_06/20.webm`: `exit=0, fps=13, rgb=(55,156,244)`; `TRUTH-010` FAIL | `PARTIAL` |
| H.264 MKV (`2.0s`, `25fps`) | `ffprobe` = `25/1`, **MF báo `fps=13`** (Matroska splitter Win10) | `--probe-mf h264_20.mkv`: `exit=0, fps=13, rgb=(244,211,32)`; `TRUTH-010` FAIL | `PARTIAL` |
| HEVC MP4 (`libx265`, `hvc1`) | MF `exit=1` (`0xC00D5212` thiếu HEVC Video Extensions Win10); `ffmpeg -hwaccel d3d11va` mở được decoder `hevc` | `HEVC_PROBE_EXIT=1`; `TRUTH-010` FAIL | `PARTIAL` |
| PNG / JPG / WebP tĩnh | Giải mã đầy đủ trong `media/image.rs` | `truth_r4_decodes_jpg_static_webp_and_animated_webp_frames` PASS + `decodes_synthetic_png_from_memory` PASS | `REAL` |
| GIF động & WebP động | Giải mã nhiều frame + clamp delay `0ms` + `FrameScheduler` chạy chuyển frame theo `speed` | `ANIM_WEBP: frames=3 animated=true delays=[200ms, 100ms, 100ms]` + `decodes_synthetic_gif_and_clamps_zero_delay` PASS | `REAL` |
| Custom `.wgsl` shader (`shader.wgsl`) | `wgpu` **biên dịch `Ok`**, nhưng `MediaGpuRenderer::render_all` truyền `PostUniforms` (`uv_a=[1,1,0,0]`) thay vì `(resolution, time)` -> **đóng băng vĩnh viễn** (`time=0`) | `TRUTH-009` FAIL: `frame_t0_vs_t1_diff=0 (frozen!), frame_t0_vs_real_res_time_diff=13857` | `BROKEN` |

### 7.2 Pixel Readback 7 Control Inspector trên `post_pass.hlsl` (D3D11) vs `post_pass.wgsl` (wgpu)

| Control | Thông số đo | `post_pass.hlsl` (D3D11 RTX 3060) | `post_pass.wgsl` (wgpu WARP) | Kết luận |
| --- | --- | --- | --- | --- |
| Brightness | mean luma (`-0.3 / 0.0 / +0.3`) | `41.3 / 114.0 / 185.0` | `39.7 / 114.0 / 186.8` | `REAL` |
| Contrast | luma spread (`0.5 / 1.0 / 1.5`) | `63.7 / 126.3 / 189.0` | `63.4 / 126.3 / 189.9` | `REAL` |
| Saturation | mean chroma (`0.0 / 1.0 / 1.8`) | `0.0 / 109.4 / 190.3` | `0.0 / 109.4 / 189.9` | `REAL` |
| Sharpness CAS | edge grad (`0.0 / 0.5 / 1.0`) | `6.239 / 7.654 / 9.052` | `6.239 / 7.683 / 9.206` | `REAL` |
| FitMode (`32x64` -> `64x32`) | luma / `% black` | `Fill: 200.0/0%` \| `Fit: 50.0/75%` \| `Stretch: 200.0/0%` \| `Center: 100.0/50%` | `Fill: 200.0/0%` \| `Fit: 50.0/75%` \| `Stretch: 200.0/0%` \| `Center: 100.0/50%` | `REAL` |
| Audio / Volume | `AudioController` / `-an` / tray | `0` caller, `ffmpeg -an`, `ToggleMute` vắng mặt | `TRUTH-012` FAIL | `STUB` |
| Pacing & `max_fps` | `60fps@2.0x` dưới cap `60` | `VideoMf`: `decoded_ticks=120 presented=60` | `render_tick_wgpu` bỏ qua `max_fps`; `post_renderer.rs:519` hardcode `crossfade=0.0` & thiếu YUV flags (`TRUTH-011` FAIL) | `PARTIAL` |

## 8. Kết quả Kiểm chứng Vòng 5 (Windows 10 Taskbar Transparency Truth)

- **File test mới / `#[cfg(test)]`:**
  - `crates/vela-core/tests/truth_r5_taskbar.rs` (1 pass + 2 `#[ignore = "TRUTH-013..014"]`)
  - `crates/vela-engine/src/platform/windows/taskbar_accent.rs` (`truth_r5_abi_layout_and_readonly_win32_export_check`, chỉ đọc `GetProcAddress` + `RtlGetVersion`, không gọi đặt lên `Shell_TrayWnd`)
- **Workspace test:** `203 passed / 0 failed / 15 ignored` (`vela-core`: `101/0/14`, `vela-engine`: `75/0/1`, `vela-ui`: `27/0/0`). Không chạm `Shell_TrayWnd` / `Shell_SecondaryTrayWnd` thật.

| Hạng mục kiểm | Kết quả thật | Bằng chứng | Kết luận |
| --- | --- | --- | --- |
| Tương thích ngược `config.toml` cũ | Thiếu `[taskbar]` deserialize về `TaskbarStyle::Off` (không khóa `QA-BUG-022`); `opacity` kẹp `0..=100`; `tint_color` sai type/range trả `ConfigParse` sạch | `truth_r5_taskbar_config_compat_clamp_invalid_tint_and_abgr_packing` PASS | `REAL` |
| ABI struct & export `user32` | `AccentPolicy=16B`, `WindowCompositionAttribData=24B`, `WCA_ACCENT_POLICY=19`, `win_build=Some(19045)`, `SetWindowCompositionAttribute_exported=true` | `TASKBAR_ABI` output từ `truth_r5_abi_layout_and_readonly_win32_export_check` | `REAL` |
| Packing `0xAABBGGRR` (`#FF2040`) | `Off=(0,0)`, `Clear@0%=(2, 0x004020FF)`, `Blur@50%=(3, 0x804020FF)`, `Acrylic@0%=(4, 0x014020FF)` (đúng ABGR, không nhầm ARGB `0x80FF2040`) | `TR5_PACKING_OK` | `REAL` |
| `accent_flags` (`taskbar_accent.rs:32`) | Đặt `ACCENT_FLAG_DRAW_BACKGROUND = 0x20 \| 0x40 \| 0x80 \| 0x100` (`0x1E0` = 4 cờ vẽ viền trong Win10 `ACCENT_POLICY`, không phải cờ nền/màu `0x02`) | `TRUTH-014` FAIL (`uses_border_bits_0x1E0=true`) | `PARTIAL` |
| Nối dây UI -> Config -> IPC -> Daemon | `settings.rs:160-203` đủ 4 control + parity 10 key `taskbar.*` EN/VI + `horizontal_wrapped` ổn 840x560; `save_settings()` gửi `ApplyConfig` -> `sync_taskbar_config` áp ngay không cần restart engine | `state.rs:216-219,247-250`, `daemon.rs:645,1612`, `locales/{en,vi}.toml:225-234` | `REAL` |
| Đa màn hình & `opaque_when_maximized` | `FindWindowExW` lặp lấy đủ `Shell_TrayWnd` + mọi `Shell_SecondaryTrayWnd`; xét `MonitorFromWindow` theo từng màn, bỏ qua `Progman`/`WorkerW`/tray/`WS_EX_TOOLWINDOW`; **thiếu `DWMWA_CLOAKED`** (app UWP ẩn/desktop ảo khác vẫn `IsWindowVisible && IsZoomed`) và bỏ sót fullscreen `WS_POPUP` | `TRUTH-013` FAIL (`checks_dwm_cloaked=false`) | `PARTIAL` |
| Timer & Dọn khi thoát | `SetTimer` (350ms) chỉ bật khi `style != Off`, `KillTimer` ngay khi `Off`; startup race xử lý bằng check `is_taskbar_effect_active()` lúc tạo tray (`tray.rs:411`); `TaskbarCreated` gọi `reapply_taskbar_accent()`; `TaskbarGuard` drop trước `SystemTrayGuard` và trả `ACCENT_DISABLED` | Code audit `tray.rs:314-357,411-416`, `daemon.rs:1413,1605-1612`, `taskbar_accent.rs:297-304` | `REAL` |
| Kiểm tra trực quan Windows 10 | Bắt buộc kiểm tay: viền 1px chế độ `Clear` (liên quan `0x1E0`), độ mượt khi kéo cửa sổ qua `Acrylic`, mở Start Menu / Action Center, Restart `explorer.exe`, `Quit` trả taskbar mặc định, và maximize UWP app (Calculator/Settings) | Chưa chạm `Shell_TrayWnd` thật | `NEEDS_MANUAL` |

## 9. Kết quả Kiểm chứng Vòng 6 (Playlists, Rotation, Schedule, Crossfade & Multi-Monitor)

- **File test mới / `#[cfg(test)]`:**
  - `crates/vela-core/tests/truth_r6_playlists_multimon.rs` (1 pass + 3 `#[ignore = "TRUTH-015..017"]`)
  - `crates/vela-engine/src/daemon.rs` (`truth_r6_next_wallpaper_3_calls_sequential_and_shuffle`, chạy trong `%TEMP%`)
- **Workspace test:** `205 passed / 0 failed / 18 ignored` (`vela-core`: `102/0/17`, `vela-engine`: `76/0/1`, `vela-ui`: `27/0/0`).

| Hạng mục kiểm | Kết quả thật | Bằng chứng | Kết luận |
| --- | --- | --- | --- |
| Auto-rotation (`RotationInterval`) & `ScheduleRule` timer | **Không có timer tự xoay hay tự chuyển khung giờ** trong `daemon.rs::about_to_wait` (`0` hits `as_minutes()`) | `TRUTH-015` FAIL (`has_rotation_timer=false`) | `STUB` (về mặt tự động) |
| Chuỗi `IpcRequest::NextWallpaper` (3+ lần) | Tiến tuần tự `wp-b -> wp-c -> wp-a -> wp-b` (không kẹt `idx=0`); **nhưng shuffle seed cứng `0x5645_4C41` trên playlist 3 bài lặp y hệt sequential `[1,2,0,1]`** | `DAEMON_NEXT_SEQ=[(1,"wp-b"),(2,"wp-c"),(0,"wp-a"),(1,"wp-b")]`, `DAEMON_NEXT_SHUFFLE` y hệt; `TR6_SHUFFLE_HARDCODED_SEED=[1,2,0,1,2,0]` | `PARTIAL` |
| `ScheduleRule` qua nửa đêm, chồng giờ & múi giờ | Pure rule xử lý tốt qua nửa đêm (`22:30`, `05:59` match, `06:00` không) và luật đầu thắng khi chồng giờ (`23:30` -> `"night-1"`); **nhưng `current_minute_of_day()` dùng UTC** làm luật VN `22:00-06:00` sai lệch +7h (`22:00 VN` = `15:00 UTC` không match, `07:00 VN` = `00:00 UTC` vẫn match) | `TR6_UTC_SHIFT`; `TRUTH-015` FAIL (`uses_local_time=false`) | `PARTIAL` |
| UI Playlists (`pages/playlists.rs`) | Có `Create`/`Delete`/`Shuffle`/`Custom interval` DragValue & chọn item; **không có control thêm/sửa/xóa `ScheduleRule` hay `MonitorAssignment`** (chỉ hiện text đếm) | `TRUTH-016` FAIL (`edits_schedules=false edits_assignments=false edits_custom_interval=true`) | `PARTIAL` / `STUB` |
| Đa màn hình (`Clone`/`Span` & `MonitorAssignment`) | `Clone`/`Span` chỉ log `warn!("not implemented yet")`; `MonitorAssignment` `0` hits ở `vela-engine`; cả D3D11 & wgpu vẽ cùng 1 wallpaper lên mọi màn | `TRUTH-017` FAIL (`clone_span_stub=true assignments_hits=0`) | `PARTIAL` / `STUB` |
| `WM_DISPLAYCHANGE` / hotplug / tọa độ âm / lệch DPI | `plan_monitor_sync` pure xử lý tốt tọa độ âm & lệch DPI (`desktop.rs:654,702` PASS), **nhưng `daemon.rs` & `tray.rs` không lắng nghe `WM_DISPLAYCHANGE`** (0 hits) | `TRUTH-017` FAIL (`display_change_hits=0`) | `PARTIAL` |
| `display.crossfade_ms` | `0` hits ở `vela-engine`, `PlaybackClock::trigger_crossfade` `0` caller, `post_renderer.rs:519` hardcode `crossfade=0.0`, `post_pass.hlsl` không có texture 2 | `TRUTH-017` FAIL (`crossfade_hits=0`) | `STUB` |

## 10. Kết quả Kiểm chứng Vòng 7 (Pause Modes, Guard, Adaptive FPS, Hotkeys & Crash Guard)

- **File test mới / `#[cfg(test)]`:**
  - `crates/vela-core/tests/truth_r7_guard_hotkeys_crash.rs` (1 pass + 3 `#[ignore = "TRUTH-018..020"]`)
  - `crates/vela-engine/src/guard.rs` (`truth_r7_blacklist_valorant_roblox_and_pause_mode_tier_matrix`)
- **Workspace test:** `207 passed / 0 failed / 21 ignored` (`vela-core`: `103/0/20`, `vela-engine`: `77/0/1`, `vela-ui`: `27/0/0`).

| Hạng mục kiểm | Kết quả thật | Bằng chứng | Kết luận |
| --- | --- | --- | --- |
| `PauseMode` (`Auto` / `Soft` / `Deep`) & Resume | `Soft` park 1s (giữ decoder); `Deep` dừng `ffmpeg` / giải phóng sample MF (MF giữ PTS khi resume, **`ffmpeg` khởi động lại từ frame 0**); pause thủ công (`SetPaused`) luôn chạy `Deep`; **`EngineState.tier` luôn `Medium` nên `Auto` luôn thành `Soft`** | `daemon.rs:1033-1039,1116-1122,1303-1327`; `TRUTH-018` FAIL (`tier_never_updated=true`); `TRUTH-019` (`ffmpeg_resume_restarts_at_0=true`) | `PARTIAL` |
| Game / Power Guard & Blacklist | `SHQueryUserNotificationState` (`QUNS_BUSY\|QUNS_RUNNING_D3D_FULL_SCREEN`), `IsZoomed`/95% `rcWork`, `GetSystemPowerStatus`, và `QueryFullProcessImageNameW` + case-insensitive basename đều nối thật (`VALORANT-Win64-Shipping.exe`, `RobloxPlayerBeta.exe`) | `TR7_WIRED_OK`; `truth_r7_blacklist_valorant_roblox_and_pause_mode_tier_matrix` PASS | `REAL` |
| Session Lock (`Win+L` / WTS) | **0 hits** `WTSRegisterSessionNotification` / `WM_WTSSESSION_CHANGE` trong `daemon.rs` và `tray.rs` | `TRUTH-019` FAIL (`has_wts_session_lock=false`) | `STUB` (chưa cài) |
| `adaptive_fps`, `occlusion_fps` & refresh rate | `daemon.rs:1123` bỏ rơi `target_fps` từ `GuardDecision::Occluded` -> chỉnh `occlusion_fps=5` hay bật/tắt `adaptive_fps` **không đổi nhịp render**; `daemon.rs:1115` hardcode `60` Hz (0 hits `EnumDisplaySettings`) | `TRUTH-018` FAIL (`drops_target_fps=true hardcodes_60hz=true reads_refresh=false`) | `BROKEN` |
| `general.tray_hotkeys` | `parse_hotkey` & `shell_win32::register_hotkey` có `0` caller; `0` hits `WM_HOTKEY` | `TRUTH-019` FAIL (`has_tray_hotkeys=false`) | `STUB` |
| `crash_guard.rs` đầu-cuối | Đổi `video_backend -> Ffmpeg` và vào `safe_mode` (bỏ `activate_wallpaper`, khôi phục `original_wallpaper.txt`) là THẬT; **nhưng hạ renderer sang `gl`/`dx12_warp` bị `MediaGpuRenderer::init` bỏ qua** (hardcode `["dx12","vulkan"]`) | `TRUTH-020` FAIL (`crash_guard_switches_to_ffmpeg=true sets_renderer_gl=true wgpu_init_supports_gl_warp=false`) | `PARTIAL` |
| `BELOW_NORMAL_PRIORITY_CLASS` | `daemon.rs:1546` gọi `set_below_normal_priority()` cho cả tiến trình `vela-engine.exe` (gồm native MF in-process); `video.rs:507` truyền cờ cho `ffmpeg.exe` | `TR7_WIRED_OK` | `REAL` |

## 11. Kết quả Kiểm chứng Vòng 8 (Library, Thumbnails, `.vela`, Addons & Diagnostics)

- **File test mới:** `crates/vela-core/tests/truth_r8_library_addons_diag.rs` (2 pass + 2 `#[ignore = "TRUTH-021..022"]`). Không sửa `crates/*/src/*.rs`.
- **Workspace test:** `209 passed / 0 failed / 23 ignored` (`vela-core`: `105/0/22`, `vela-engine`: `77/0/1`, `vela-ui`: `27/0/0`). Đã dọn `%TEMP%` (`TEMP_R8_THUMB_CLEANED=True`).

| Hạng mục kiểm | Kết quả thật | Bằng chứng | Kết luận |
| --- | --- | --- | --- |
| Thumbnails (`YTSave..._mới.mp4` + `[2026]`) | `safe_preview_stem` hash ID > 64 ký tự bằng FNV-1a 48-bit (`<= 64` ASCII); tooltip rõ khi thiếu `ffmpeg`; relink/cài addon xóa `failed_previews`; xuất JPEG `640x360` OK trên tên VN dài | `THUMB_LONG_VN_OK=True size=15182 dims=640,360`; `safe_preview_stem` PASS | `REAL` |
| Library CRUD (import/reject/dedup/relink/remove) | Chặn 0 byte & `.txt` giả `.mp4`, dedup cùng file, slug `<= 64`, `relink` giữ metadata và xóa preview cũ, `remove` giữ file gốc | `TR8_CORE_FLOWS_OK` | `REAL` |
| Export -> Import `.vela` | Chặn thiếu `manifest.toml` & traversal `../../`; giữ `title`, `fit_mode`, `kind`, **nhưng đánh rơi `tags`, `favorite`, `speed`, `BCS`, `sharpness`** | `TR8_VELA_ROUNDTRIP`: `DROPPED => tags=[] fav=false speed=1 brightness=0 contrast=1 sat=1 sharpness=0`; `TRUTH-022` FAIL | `PARTIAL` |
| `storage.addons_dir` & `storage.cache_dir` | `paths.rs:35-36` hardcode `"cache"` và `"tools"`, bỏ qua hoàn toàn config | `TRUTH-021` FAIL (`addons_dir="C:\\FakeExe\\tools" cache_dir="C:\\FakeExe\\cache"`) | `STUB` |
| Addons security & `clear_cache_dir` | Chặn URL `http://` (bắt buộc `https://`); `clear_cache_dir` xóa sạch file tạm mà không đụng `config.toml`/`library` | `TR8_CORE_FLOWS_OK` | `REAL` |
| Diagnostics System Report & Redaction | Ẩn tốt `D:\Users\Nguyễn Văn A\...` và chữ hoa VN trong JSON/TXT (`HAS_NGUYEN=false`); **nhưng rò phần sau dấu cách khi không có `\` cuối (`D:\Users\<USER> Van A`)** và `save_system_report` chỉ đọc `cached_probe` (`"unknown"`) thay vì `engine_active_backend` | `TR8_REDACT_NO_SLASH_SPACE=profile=D:\Users\<USER> Van A`; `TRUTH-022` FAIL | `PARTIAL` |
| `check_updates_now` / `general.check_updates` | `RELEASE_REPO_URL = None` (`state.rs:43`) | `TRUTH-022` FAIL (`updates_stub=true`) | `STUB` |

## 12. Kết quả Kiểm chứng Vòng 9 (Settings, Portable, Language, Theme, Tray & Lifecycle)

- **File test mới:** `crates/vela-core/tests/truth_r9_settings_portable_lifecycle.rs` (1 pass + 2 `#[ignore = "TRUTH-023..024"]`). Không sửa `crates/*/src/*.rs`.
- **Quét sót Vòng 1:** 100% 32 field `Config`, 12 `IpcRequest`, 8 `DaemonCmd`, 19 nhóm UI control, 7 mục System Tray đều đã có nhãn cuối (không còn mục nào treo "Chờ Vòng X").

| Hạng mục kiểm | Kết quả thật | Bằng chứng | Kết luận |
| --- | --- | --- | --- |
| Dark/Light Theme persistence | Reset về `ThemeMode::Dark` mỗi lần mở (`state.rs:415`); không có field trong `Config` | `TRUTH-023` FAIL (`theme_in_config=false hardcodes_dark=true`) | `PARTIAL` |
| `general.language` EN/VI | Parity 220/220 key (`ONLY_EN=0`, `ONLY_VI=0`); **nhưng `set_language()` (`state.rs:503`) bỏ qua `config_locked` (`QA-BUG-022` bypass) và không gửi `ApplyConfig` sang tray** | `TRUTH-023` FAIL (`lang_checks_lock=false lang_sends_ipc=false`) | `PARTIAL` |
| `general.start_with_windows` | Quote an toàn (`shell.rs:260`), chỉ ghi qua `ReloadConfig` (`prev != next`); **không đồng bộ lúc khởi động daemon** nên lưu khi engine offline bị lỡ | `TRUTH-024` FAIL (`syncs_autostart_on_boot=false`) | `PARTIAL` |
| Portable mode (`[2026]`, `&`, VN) | `portable.flag > exe_dir/config.toml > app_data/config.toml`; `auto_setup_addons` mặc định `false`; `find_system_binary_with_mode(_, true) == None` (dẫn chiếu `TRUTH-021` cho `addons_dir`/`cache_dir`) | `TR9_PORTABLE_OK` | `REAL` |
| `start_engine` / `stop_engine` / `X` close / Pipe | `resolve_engine_exe_in_dir` chỉ tìm cùng thư mục (không fallback PATH); `stop_engine` báo lỗi thật trên pipe chết; `SingleInstanceGuard`, `nMaxInstances=8`, `PIPE_REJECT_REMOTE_CLIENTS`, `wake-on-shutdown`, `RestoreDefaultWallpaper` check `no_backup`; `shutdown_background_workers` dừng boost/addon nhưng không chờ thumbnail thread | `pipe.rs:45-46,116`, `state.rs:934-968,1074`, `daemon.rs:306-324,420-424`, `TRUTH-024` (`shutdown_waits_thumbs=false`) | `REAL` / `PARTIAL` |

## 13. Tổng kết Số lượng theo Nhãn (Sau Vela v1.1 `Hướng B + C` — 78 dòng, 0 trùng, 0 sót)

> Kiểm chứng tự động bằng script tách cột `(?<!\\)\|` trên `docs/FEATURE_TRUTH_MATRIX.md` và đối chiếu trực tiếp với `config.rs` (32 field), `ipc.rs` (12 variants `IpcRequest` gốc; v1.1 thêm `ToggleMute`), `daemon.rs` (8 variants `DaemonCmd` gốc; v1.1 thêm `SetMuted`/`SetMasterVolume`/`SessionLocked`), UI (`app.rs` & `pages/*.rs`, 19 nhóm) và `tray.rs` (7 mục gồm 6 menu + `TaskbarCreated`).

| Phân nhóm | Tổng | `REAL` | `HONESTLY_SCOPED` | `PARTIAL` | `STUB` | `BROKEN` | `NEEDS_MANUAL` |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 3.1 `Config` (`config.rs`) | 32 | 25 | 2 | 0 | 0 | 0 | 5 |
| 3.2 `IpcRequest` (`ipc.rs`) | 12 | 11 | 1 | 0 | 0 | 0 | 0 |
| 3.3 `DaemonCmd` (`daemon.rs`) | 8 | 7 | 1 | 0 | 0 | 0 | 0 |
| 3.4 Giao diện `vela-ui` | 19 | 19 | 0 | 0 | 0 | 0 | 0 |
| 3.5 System Tray (`tray.rs` / `shell.rs`) | 7 | 0 | 0 | 0 | 0 | 0 | 7 |
| **Tổng cộng** | **78** | **62** | **4** | **0** | **0** | **0** | **12** |

> Trước Fix Waves (Pure Audit Vòng 10/10): `REAL=26, PARTIAL=23, STUB=18, BROKEN=3, NEEDS_MANUAL=8`. Sau Truth Fix Loop v1.0: `REAL=52, HONESTLY_SCOPED=16, NEEDS_MANUAL=10, PARTIAL=0, STUB=0, BROKEN=0`. Sau Vela v1.1 (`Hướng B + C`): `REAL=62, HONESTLY_SCOPED=4, NEEDS_MANUAL=12, PARTIAL=0, STUB=0, BROKEN=0`.

## 14. Chỉ mục Đầy đủ `TRUTH-001..024` và Lệnh Chạy Lại

Tất cả 24 test kiểm chứng đang gắn `#[ignore = "TRUTH-XXX"]` (đã xác nhận FAIL đúng lỗi thật khi chạy tay).

| ID | Vòng | Nhãn | Tóm tắt vấn đề | Lệnh chạy lại (FAIL tới khi sửa) |
| --- | ---: | --- | --- | --- |
| `TRUTH-001` | 2 | `BROKEN` | `graphics.renderer` bị bỏ qua ở `MediaGpuRenderer::init`, `renderer/mod.rs:75`, `d3d11_mf.rs:434` | `cargo test -p vela-core --test truth_r2_renderer_backend truth_r2_engine_ignores_graphics_renderer_in_gpu_init -- --ignored --nocapture` |
| `TRUTH-002` | 2 | `STUB` | `graphics.gpu_preference` và `graphics.cached_probe` có `0` hits ở `vela-engine`; `--probe` thiếu RAM/VRAM | `cargo test -p vela-core --test truth_r2_renderer_backend truth_r2_engine_ignores_gpu_preference_and_cached_probe -- --ignored --nocapture` |
| `TRUTH-003` | 2 | `PARTIAL` | `apply_reloaded_config` không re-activate media khi đổi `video_backend`/`hwaccel_mode`/`renderer` | `cargo test -p vela-core --test truth_r2_renderer_backend truth_r2_reload_config_does_not_switch_video_backend_live -- --ignored --nocapture` |
| `TRUTH-004` | 2 | `PARTIAL` | `IpcRequest::SetSharpness` có `0` caller từ `vela-ui` (UI dùng `UpdatePlaybackParams`) | `cargo test -p vela-core --test truth_r2_renderer_backend truth_r2_ui_never_sends_ipc_set_sharpness -- --ignored --nocapture` |
| `TRUTH-005` | 2 | `PARTIAL` | `EngineState.active_backend` lấy từ `crash_state` trước init GPU; `Auto == D3d11va`; che giấu fallback `d3d11va->sw` | `cargo test -p vela-core --test truth_r2_renderer_backend truth_r2_state_backend_label_lies_on_init_and_hides_hwaccel_fallback -- --ignored --nocapture` |
| `TRUTH-006` | 3 | `PARTIAL` | Boost UI/runner hardcode `display_dims=(1920,1080)` và `is_igpu=false, vram_mb=None` (nuốt cảnh báo 4K >120fps) | `cargo test -p vela-core --test truth_r3_boost truth_r3_ui_and_runner_hardcode_1080p_and_suppress_vram_warning -- --ignored --nocapture` |
| `TRUTH-007` | 3 | `STUB` | `storage.boost_cache_max_mb` có `0` caller `lru_cleanup` (chỉ vẽ thanh % cache) | `cargo test -p vela-core --test truth_r3_boost truth_r3_boost_cache_max_mb_has_no_lru_cleanup_caller -- --ignored --nocapture` |
| `TRUTH-008` | 3 | `BROKEN` | Fallback RIFE không `-n` (`rife-v2.3`, `mult=4`) chỉ chạy 1 pass 2x, cắt nửa thời lượng (`0.60s -> 0.30s`) | `cargo test -p vela-core --test truth_r3_boost truth_r3_non_n_rife_fallback_mult4_halves_duration -- --ignored --nocapture` |
| `TRUTH-009` | 4 | `BROKEN` | Custom `.wgsl` (`shader.wgsl`) nhận `PostUniforms` (`uv_a`) thay vì `(resolution, time)` -> đóng băng | `cargo test -p vela-engine truth_r4_custom_wgsl_shader_gets_uv_uniform_instead_of_resolution_and_time -- --ignored --nocapture` |
| `TRUTH-010` | 4 | `PARTIAL` | Win10 MF báo `fps=13` cho `25fps` WebM/MKV; `Auto` bỏ qua MF cho `.webm`; HEVC lỗi `0xC00D5212` | `cargo test -p vela-core --test truth_r4_media_shaders truth_r4_mf_reports_13fps_for_25fps_webm_and_mkv_and_fails_hevc -- --ignored --nocapture` |
| `TRUTH-011` | 4 | `PARTIAL` | `render_tick_wgpu` bỏ qua `max_fps`; `post_renderer.rs:519` hardcode `crossfade=0.0` và thiếu `bt601`/`full_range` | `cargo test -p vela-core --test truth_r4_media_shaders truth_r4_wgpu_path_ignores_max_fps_and_drops_yuv_metadata_and_crossfade -- --ignored --nocapture` |
| `TRUTH-012` | 4 | `STUB` | `audio.*`, `LibraryEntry.volume`, `SetMuted`/`SetMasterVolume`, `TrayAction::ToggleMute` không nối audio (`-an`) | `cargo test -p vela-core --test truth_r4_media_shaders truth_r4_audio_and_volume_path_is_stubbed_end_to_end -- --ignored --nocapture` |
| `TRUTH-013` | 5 | `PARTIAL` | `enum_maximized_monitors_proc` thiếu `DWMWA_CLOAKED` (UWP ẩn/desktop ảo) và bỏ sót fullscreen `WS_POPUP` | `cargo test -p vela-core --test truth_r5_taskbar truth_r5_maximized_check_misses_dwm_cloaked_uwp_windows -- --ignored --nocapture` |
| `TRUTH-014` | 5 | `PARTIAL` | `ACCENT_FLAG_DRAW_BACKGROUND` đặt `0x1E0` (4 cờ vẽ viền Win10) thay vì `0` / `0x02` | `cargo test -p vela-core --test truth_r5_taskbar truth_r5_accent_flags_uses_border_bits_instead_of_draw_color -- --ignored --nocapture` |
| `TRUTH-015` | 6 | `STUB` / `PARTIAL` | Thiếu timer tự xoay/lịch; `current_minute_of_day()` dùng UTC (+7h VN); shuffle seed cứng `0x5645_4C41` | `cargo test -p vela-core --test truth_r6_playlists_multimon truth_r6_daemon_has_no_rotation_or_schedule_timer_and_hardcodes_seed_and_utc -- --ignored --nocapture` |
| `TRUTH-016` | 6 | `STUB` / `PARTIAL` | UI Playlists thiếu editor thêm/sửa/xóa `ScheduleRule` và `MonitorAssignment` | `cargo test -p vela-core --test truth_r6_playlists_multimon truth_r6_playlists_ui_lacks_schedule_and_assignment_editors -- --ignored --nocapture` |
| `TRUTH-017` | 6 | `STUB` / `PARTIAL` | `Clone`/`Span` chỉ log warn; `MonitorAssignment` `0` hits; thiếu `WM_DISPLAYCHANGE`; `crossfade_ms` `0` hits | `cargo test -p vela-core --test truth_r6_playlists_multimon truth_r6_clone_span_assignments_and_displaychange_not_implemented -- --ignored --nocapture` |
| `TRUTH-018` | 7 | `BROKEN` / `PARTIAL` | `daemon.rs:1123` bỏ rơi `target_fps` (`adaptive_fps`/`occlusion_fps`); hardcode `60` Hz; `tier` không cập nhật | `cargo test -p vela-core --test truth_r7_guard_hotkeys_crash truth_r7_adaptive_fps_occlusion_fps_dropped_and_60hz_hardcoded -- --ignored --nocapture` |
| `TRUTH-019` | 7 | `STUB` / `PARTIAL` | Thiếu WTS session lock (`Win+L`); `tray_hotkeys` `0` callers; `SetPaused` luôn `Deep`; `ffmpeg` resume về frame 0 | `cargo test -p vela-core --test truth_r7_guard_hotkeys_crash truth_r7_session_lock_wts_and_tray_hotkeys_not_wired -- --ignored --nocapture` |
| `TRUTH-020` | 7 | `PARTIAL` | `crash_guard` hạ `video_backend -> Ffmpeg` và `safe_mode` thật, nhưng hạ `gl`/`dx12_warp` bị `wgpu` init bỏ qua | `cargo test -p vela-core --test truth_r7_guard_hotkeys_crash truth_r7_crash_guard_renderer_downgrade_ignored_by_wgpu_init -- --ignored --nocapture` |
| `TRUTH-021` | 8 | `STUB` | `paths.rs:35-36` hardcode `"cache"` và `"tools"`, bỏ qua `storage.addons_dir`/`storage.cache_dir` | `cargo test -p vela-core --test truth_r8_library_addons_diag truth_r8_storage_addons_dir_and_cache_dir_ignored_by_paths_rs -- --ignored --nocapture` |
| `TRUTH-022` | 8 | `PARTIAL` / `STUB` | `check_updates` stub (`None`); System Report đọc `cached_probe`; `.vela` rơi tags/fav/speed/BCS/sharpness; redaction rò tên có dấu cách không `\` cuối | `cargo test -p vela-core --test truth_r8_library_addons_diag truth_r8_system_report_and_updates_and_vela_manifest_gaps -- --ignored --nocapture` |
| `TRUTH-023` | 9 | `PARTIAL` | Dark/Light reset về `Dark`; `set_language()` bỏ qua `config_locked` (`QA-BUG-022`) và thiếu `ApplyConfig` | `cargo test -p vela-core --test truth_r9_settings_portable_lifecycle truth_r9_theme_not_persisted_and_set_language_skips_ipc_and_lock -- --ignored --nocapture` |
| `TRUTH-024` | 9 | `PARTIAL` | `run_daemon` không đồng bộ `start_with_windows` lúc khởi động; `shutdown_background_workers` không chờ thumbnail worker | `cargo test -p vela-core --test truth_r9_settings_portable_lifecycle truth_r9_autostart_missed_when_saved_offline_and_workers_partial -- --ignored --nocapture` |

## 15. Kế hoạch Truth Fix Waves (3 đợt sửa + Bảng quyết định `STUB` nặng)

### Wave A — Lỗi lõi Renderer, Shader, Boost FPS & Media (tác động cao, sửa thẳng)

| Hạng mục | Crate / Module | Việc cần sửa |
| --- | --- | --- |
| `TRUTH-001`, `TRUTH-020` | `vela-engine`: `renderer/post_renderer.rs`, `renderer/mod.rs`, `daemon.rs`, `platform/windows/d3d11_mf.rs` | Truyền `graphics.renderer` vào `MediaGpuRenderer::init` (`dx12`, `vulkan`, `gl`, `dx12_warp`) để tôn trọng lựa chọn người dùng và hạ cấp từ `crash_guard`; ghi chú rõ đường Native MF cố định D3D11 |
| `TRUTH-005` | `vela-engine`: `daemon.rs`, `media/video.rs` | Không lấy `active_backend` từ `crash_state` trước init GPU; tách `HwAccelMode::Auto` vs `D3d11va`; báo fallback `ffmpeg-pipe (d3d11va -> sw)` lên `GetState` |
| `TRUTH-009` | `vela-engine`: `renderer/post_renderer.rs` | Khi nạp custom `.wgsl` shader, tạo nhánh uniform `(resolution, time)` (hoặc ABI chuẩn riêng) thay vì gửi `PostUniforms` (`uv_a`) làm đóng băng frame |
| `TRUTH-011` | `vela-engine`: `daemon.rs`, `renderer/post_renderer.rs` | Áp `should_present_frame` (`max_fps`) cho cả `render_tick_wgpu`; chuyển từ `to_uniform_bytes_full` sang `to_uniform_bytes_with_yuv` để giữ metadata `bt601`/`full_range` |
| `TRUTH-008`, `TRUTH-006` | `vela-core`: `boost.rs`; `vela-ui`: `pages/addons.rs`, `state.rs`, `boost_runner.rs` | Khi model RIFE không hỗ trợ `-n` và `mult=4`, chạy 2 pass `2x` liên tiếp (hoặc khóa chỉ cho phép model hỗ trợ `-n`); truyền kích thước màn hình thật + `is_igpu`/`vram_mb` thật cho Boost |
| `TRUTH-010` | `vela-engine`: `platform/windows/d3d11_mf.rs`, `daemon.rs` | Đối chiếu FPS thật từ `ffprobe`/sample duration thay vì tin `MF_MT_FRAME_RATE` (`fps=13`) cho MKV/WebM; cho `Auto` cân nhắc MF với VP9 `.webm` (giữ fallback `ffmpeg`) và ghi chú yêu cầu HEVC Video Extensions cho H.265 trên Win10 |

### Wave B — Taskbar, Guard, Reload & Persistence (lỗi thật, sửa thẳng)

| Hạng mục | Crate / Module | Việc cần sửa |
| --- | --- | --- |
| `TRUTH-013`, `TRUTH-014` | `vela-engine`: `platform/windows/taskbar_accent.rs` | Đổi `ACCENT_FLAG_DRAW_BACKGROUND` từ `0x1E0` (4 cờ viền) về `0` hoặc `0x02`; bổ sung `DwmGetWindowAttribute(DWMWA_CLOAKED)` và check fullscreen `WS_POPUP` trong `enum_maximized_monitors_proc` |
| `TRUTH-018` | `vela-engine`: `daemon.rs`, `guard.rs` | Áp `target_fps` từ `GuardDecision::Occluded` vào nhịp render; đọc Hz màn hình thật qua `EnumDisplaySettingsW`; cập nhật `EngineState.tier` từ probe phần cứng để `PauseMode::Auto` hoạt động đúng |
| `TRUTH-003` | `vela-engine`: `daemon.rs` | Trong `apply_reloaded_config`, nếu `video_backend` / `hwaccel_mode` / `renderer` thay đổi thì re-activate wallpaper hiện tại |
| `TRUTH-023`, `TRUTH-024` | `vela-ui`: `state.rs`, `app.rs`; `vela-core`: `config.rs`; `vela-engine`: `daemon.rs` | Lưu `theme` (`Dark`/`Light`) vào `config.toml`; thêm kiểm tra `config_locked` + gửi `IpcRequest::ApplyConfig` trong `set_language()`; gọi `apply_autostart_if_changed` khi `run_daemon` khởi động; chờ thumbnail worker khi shutdown |
| `TRUTH-004` (phụ) | `vela-core` / `vela-engine` | Giữ `IpcRequest::SetSharpness` cho client bên ngoài hoặc gộp dần vào `UpdatePlaybackParams` để giảm API trùng lặp |

### Wave C — Quyết định với 10 nhóm `STUB` / `PARTIAL` nặng

| ID | Thành phần | Phương án 1: Làm thật | Phương án 2: Ẩn / ghi chú trung thực trên UI |
| --- | --- | --- | --- |
| `TRUTH-002` | `graphics.gpu_preference`, `cached_probe` | Nối vào `select_adapter` + `IDXGIFactory` (D3D11) và ghi RAM/VRAM thật khi `--probe`/init | Ẩn ô `gpu_preference` khỏi Settings (đọc tự động theo `is_laptop`), chỉ hiển thị adapter đang chạy thật |
| `TRUTH-004` | `IpcRequest::SetSharpness` | Giữ nguyên làm API shorthand của IPC (thêm doc rõ) | Gỡ `SetSharpness`, dùng thống nhất `UpdatePlaybackParams` |
| `TRUTH-007` | `storage.boost_cache_max_mb` | Gọi `lru_cleanup` tự động sau `commit_boost_output` | Bỏ thanh % hạn mức hoặc đổi nhãn thành "Dung lượng cache hiện tại" (manual clear) |
| `TRUTH-012` | `audio.*` (4 field), `volume`, `SetMuted`/`SetMasterVolume`, `ToggleMute` | Tích hợp audio backend (WASAPI/FFmpeg audio pipe) + WASAPI loopback mute khi app khác phát | Ẩn các control audio toàn cục trong Settings (giữ `volume_unavailable`), trả `IpcResponse::Error("unsupported")` thay vì `Ack` giả |
| `TRUTH-015` | Rotation timer, local time, shuffle seed | Thêm timer xoay playlist + `GetLocalTime` + seed RNG động trong `daemon.rs` | Ghi rõ "Chuyển bài thủ công" và sửa riêng `GetLocalTime` + seed RNG (nhỏ, nên sửa luôn) |
| `TRUTH-016` | UI `ScheduleRule` & `MonitorAssignment` | Thêm form thêm/sửa/xóa khung giờ và gán màn hình ở `pages/playlists.rs` | Ẩn 2 dòng đếm gây hiểu lầm cho tới khi hoàn tất v1.x |
| `TRUTH-017` | `display.mode` `Clone`/`Span`, `MonitorAssignment`, `WM_DISPLAYCHANGE`, `crossfade_ms` | Triển khai layout `Clone`/`Span`, `WM_DISPLAYCHANGE` resync, 2-texture crossfade trên cả HLSL/WGSL | Ẩn `Clone`/`Span` và thanh `crossfade_ms` (giữ `PerMonitor`); ưu tiên làm `WM_DISPLAYCHANGE` trước |
| `TRUTH-019` | `Win+L` WTS lock, `tray_hotkeys`, `PauseMode` thủ công, `ffmpeg` resume offset | Đăng ký `WTSRegisterSessionNotification` + `RegisterHotKey`/`WM_HOTKEY` trên tray window; truyền `-ss` khi resume `ffmpeg` | Giữ v1 chỉ auto-pause game/pin và ghi rõ hotkey sẽ ra mắt bản sau |
| `TRUTH-021` | `storage.addons_dir`, `storage.cache_dir` | Đọc và validate 2 field trong `paths.rs` (vẫn khóa trong `base_dir` khi portable) | Xóa 2 field chết khỏi `config.rs`, cố định `tools/` và `cache/` theo chuẩn portable |
| `TRUTH-022` | `check_updates`, `save_system_report`, `.vela` manifest, `redact_personal_paths` | Gắn GitHub Releases URL thật, đọc `engine_active_backend`, thêm `#[serde(default)]` tags/fav/speed/BCS/sharpness vào `.vela`, sửa redaction username có khoảng trắng cuối chuỗi | Ẩn nút `Check updates now` nếu chưa công bố repo; vẫn **nên sửa ngay** redaction + `engine_active_backend` + `.vela` manifest |

## 16. Checklist Kiểm tay trên Windows 10 (`NEEDS_MANUAL`)

> Toàn bộ mục dưới đây cần người dùng tự kiểm trực quan trên Windows 10 thật (đặc biệt sau khi xong Wave A/B, nhớ đặt ngoại lệ RTSS `Application detection level = None` cho cả `vela-engine.exe` và `vela-ui.exe`).

1. **Taskbar `Clear` & viền 1px (`T-CFG-29/30/31`):** Chọn `Clear` opacity `0%` / `50%` / `100%` với màu tint nổi (vd `#FF2040`); xác nhận không còn viền 1px bất thường (kiểm trước/sau sửa `TRUTH-014`) và màu đúng đỏ (không bị đảo sang xanh dương `#4020FF`).
2. **Taskbar `Blur` & `Acrylic` khi kéo cửa sổ:** Chuyển lần lượt `Blur` và `Acrylic`, kéo nhanh một cửa sổ trắng qua sát thanh taskbar -> kiểm tra độ mượt, không giật hình hay nháy đen.
3. **Start Menu & Action Center:** Mở Start Menu (`Win`) và Action Center (`Win+A`) khi taskbar đang `Clear`/`Blur`/`Acrylic` -> kiểm tra nền taskbar không mất chữ hay đè sai layer.
4. **Maximize app Win32 & UWP (`T-CFG-32`):** Bật `opaque_when_maximized`; maximize Chrome (Win32), Calculator/Settings (UWP), rồi thu nhỏ/chuyển Virtual Desktop (app UWP bị cloaked) -> xác nhận taskbar chỉ đổi đặc khi app hiện trên đúng màn hình (kiểm sau sửa `TRUTH-013`).
5. **Restart `explorer.exe` (`T-TRY-07`):** Khi đang phát video 4K + taskbar trong suốt, mở Task Manager → Restart `Windows Explorer` -> xác nhận icon tray Vela tự hiện lại, video tiếp tục gắn đúng dưới icon desktop (không đen, không che icon), taskbar tự áp lại hiệu ứng.
6. **Tray `Open Vela` / `Pause / Resume` / `Next wallpaper` / `Restore` / `Quit` (`T-TRY-01..05`):** Double-click tray mở UI, bấm `Pause` xem CPU/GPU về ~0%, `Resume` chạy tiếp, `Next wallpaper` đổi bài, `Restore` trả hình nền Windows gốc, `Quit` xóa sạch icon tray, trả taskbar về mặc định Windows và không còn `vela-engine.exe`/`ffmpeg.exe` trong Task Manager.
7. **Phát 4K + đóng nút `X` của UI + Alt-Tab fullscreen:** Phát video 4K, đóng hẳn cửa sổ `vela-ui.exe` bằng nút `X` (kiểm RAM `vela-ui` được giải phóng hẳn), mở game/video fullscreen (`F11`) rồi Alt-Tab 5 lần -> xác nhận wallpaper tự tạm dừng khi bị che và chạy lại mượt khi về desktop.
8. **Cắm/rút màn hình phụ (`T-CFG-13` / `WM_DISPLAYCHANGE`):** Nếu có màn phụ, cắm/rút hoặc đổi độ phân giải/DPI scale -> ghi nhận hành vi hiện tại (chưa có `WM_DISPLAYCHANGE` nên cần kiểm sau Wave C nếu chọn làm thật).
9. **Hộp thoại Win32 `rfd` (`T-UI-05`):** Kiểm `Import`, `Import .vela`, `Browse` video Boost và `Export .vela` (đặc biệt thư mục tiếng Việt có dấu, khoảng trắng và bấm `Cancel` im lặng không báo lỗi).

## 17. Kết quả Kiểm tra Vệ sinh Cuối (Vòng 10/10 — Pure Audit)

- **Code sản phẩm (`crates/*/src/*.rs` ngoài `#[cfg(test)]`):** `0` dòng chỉnh sửa trong suốt 10 vòng Truth Audit. Các file `src/` có mtime mới hơn bản build release (`guard.rs`, `daemon.rs`, `taskbar_accent.rs`, `post_renderer.rs`, `image.rs`, `d3d11_mf.rs`, `12:35:16`–`12:41:57`) chỉ được thêm block `#[cfg(test)]` ở Vòng 4–7.
- **`cargo fmt --check`:** `FAIL` (`FMT_EXIT=1`) — 10 file có diff định dạng, **100% nằm trong file test `truth_r*.rs` hoặc block `#[cfg(test)]`**:
  - `crates/vela-core/tests/truth_r{2,3,4,6,7,8,9}_*.rs` (7 file)
  - `crates/vela-engine/src/daemon.rs:2348`, `platform/windows/taskbar_accent.rs:309`, `renderer/post_renderer.rs:651,959` (3 file, chỉ `#[cfg(test)]`).
- **`cargo clippy --workspace --lib --bins -- -D warnings` (production):** `PASS` (`CLIPPY_PROD_EXIT=0`).
- **`cargo clippy --workspace --all-targets -- -D warnings`:** `FAIL` (`CLIPPY_EXIT=101`) — 5 lỗi chỉ nằm trong code test thêm ở Vòng 4:
  - `crates/vela-core/tests/truth_r4_media_shaders.rs:51` (`clippy::assertions_on_constants`)
  - `crates/vela-engine/src/platform/windows/d3d11_mf.rs:1478` (`too_many_arguments`), `:1571` (`manual_range_contains`)
  - `crates/vela-engine/src/renderer/post_renderer.rs:641` (`too_many_arguments`), `:843` (`manual_range_contains`)
- **`cargo test --workspace --no-fail-fast --quiet`:** `PASS` (`TEST_EXIT=0`) — **`210 passed / 0 failed / 25 ignored`** (`vela-core`: `106/0/24`, `vela-engine`: `77/0/1`, `vela-ui`: `27/0/0`). 25 test ignored gồm 1 test mạng live (`live_github_metadata_uses_native_tls_without_panic`) và 24 test `TRUTH-001..024`.
- **Binary Release & PE Subsystem:**
  - `target\release\vela-engine.exe` — `7,916,032 bytes`, `2026-12-22 12:23:13`, PE subsystem = `WINDOWS_GUI(2)` (khớp code sản phẩm cuối trước khi thêm `#[cfg(test)]`)
  - `target\release\vela-ui.exe` — `14,507,008 bytes`, `2026-12-22 12:23:20`, PE subsystem = `WINDOWS_GUI(2)` (khớp code sản phẩm cuối)
  - `target\debug\vela-engine.exe` (`24,519,680 bytes`, `2026-12-22 11:24:31`) & `target\debug\vela-ui.exe` (`60,124,160 bytes`, `2026-12-21 22:16:46`) đang cũ hơn source.
- **Audit `unsafe` ngoài `crates/vela-engine/src/platform/windows/`:** `0` code hit (chỉ có chuỗi thông báo lỗi tại `crates/vela-core/src/error.rs:37`).
- **Thư mục gốc & danh sách file `truth_r*.rs`:** Sạch, không có file rác tạm ở root (chỉ có `AGENT_RULES.md`, `BRIDGE_SPEC.md`, `Cargo.lock`, `Cargo.toml`, `clippy.toml`, `CONTEXT.md`, `PROMPT_MASTER.md`, `README.md`, `rustfmt.toml`, `TASKS.md` và các thư mục `bridge-server/`, `chrome-extension/`, `crates/`, `docs/`, `locales/`, `scripts/`, `target/`). Danh sách 8 file integration test tạm (có thể giữ để làm regression gate cho Fix Waves hoặc xóa sau):
  - `crates/vela-core/tests/truth_r2_renderer_backend.rs`
  - `crates/vela-core/tests/truth_r3_boost.rs`
  - `crates/vela-core/tests/truth_r4_media_shaders.rs`
  - `crates/vela-core/tests/truth_r5_taskbar.rs`
  - `crates/vela-core/tests/truth_r6_playlists_multimon.rs`
  - `crates/vela-core/tests/truth_r7_guard_hotkeys_crash.rs`
  - `crates/vela-core/tests/truth_r8_library_addons_diag.rs`
  - `crates/vela-core/tests/truth_r9_settings_portable_lifecycle.rs`
- **Ghi chú `%TEMP%`:** Còn 2 thư mục rỗng/tạm từ test Vòng 8 (`vela_tr8_lib_11708`, `vela_tr8_lib_15404`) và 4 thư mục QA cũ ngày `2026-12-21` (không tự xóa trong R10).
- **Trạng thái file khác:** `docs/QA_BUG_LOG.md` giữ nguyên, không bị ghi đè. Không có `.git`, không commit/push, không đụng dữ liệu thật người dùng (`%APPDATA%`, `%LOCALAPPDATA%`, `Desktop\vela-portable`, registry, `Shell_TrayWnd`, `WorkerW`, Named Pipe thật).

## 18. Kết quả Truth Fix Loop (`WAVE 1/4 -> 4/4`)

Toàn bộ 24 test `TRUTH-001..024` trong `crates/vela-core/tests/truth_r*.rs` và `crates/vela-engine/src/renderer/post_renderer.rs` đã gỡ `#[ignore]` và pass.

| ID | Wave | Trạng thái | Tóm tắt thay đổi |
| --- | ---: | --- | --- |
| `TRUTH-001` | 1 | `FIXED (REAL)` | `build_backend_order` (`renderer/mod.rs`) & `build_daemon_backend_order` (`post_renderer.rs`) thay thế danh sách hardcode; `prefers_wgpu_renderer` chuyển `Vulkan`/`Gl`/override sang `wgpu` cho cả Video & Image |
| `TRUTH-002` | 4 | `FIXED (REAL)` | `select_dxgi_adapter` & `create_d3d11_device_for_preference` (`d3d11_mf.rs`) + `post_renderer.rs` tôn trọng `gpu_preference`; `main.rs --probe` truyền RAM/VRAM thật; `run_daemon` lưu `cached_probe` khi stale và `config.toml` tồn tại |
| `TRUTH-003` | 1 | `FIXED (REAL)` | `apply_reloaded_config` (`daemon.rs`) đặt `pending_reactivate_source`/`pending_renderer_reset` khi đổi `video_backend`/`hwaccel_mode`/`renderer` |
| `TRUTH-004` | 4 | `HONESTLY_SCOPED` | Ghi chú `IpcRequest::SetSharpness` trong `ipc.rs` là legacy IPC shorthand alias của `UpdatePlaybackParams` |
| `TRUTH-005` | 1 | `FIXED (REAL)` | `EngineState.active_backend` khởi tạo rỗng; tách `HwAccelMode::Auto`/`D3d11va`/`Sw`; `active_backend: Arc<AtomicU8>` báo `ffmpeg-pipe (d3d11va)`/`(sw)`/`(sw fallback)` |
| `TRUTH-006` | 2 | `FIXED (REAL)` | Thay hardcode `(1920,1080)` và `(false, None)` bằng `detected_display_size`, `detected_is_igpu`, `detected_vram_mb` trong `state.rs`/`app.rs`/`addons.rs`/`boost_runner.rs` |
| `TRUTH-007` | 4 | `FIXED (REAL)` | Gọi `vela_core::boost::cleanup_lru_cache` sau `commit_boost_output` (bảo vệ file mới xuất) |
| `TRUTH-008` | 2 | `FIXED (REAL)` | Thêm `compute_rife_passes`, `rife_passes` trên `BoostPlan` và `compute_safe_encode_fps`; `run_interpolate_stage` lặp nhiều pass `2x` và dọn thư mục tạm giữa các pass |
| `TRUTH-009` | 1 | `FIXED (REAL)` | Thêm `build_custom_shader_uniforms(width, height, time_secs)` cho custom `.wgsl`; readback GPU xác nhận `diff_t0_t1 > 0` |
| `TRUTH-010` | 1 | `FIXED (REAL)` | `reconcile_mf_fps` + `GetSampleDuration()` cho `mkv`/`webm` và thông báo fallback rõ cho lỗi HEVC `0xC00D5212` |
| `TRUTH-011` | 1 | `FIXED (REAL)` | `render_tick_wgpu` áp `should_present_frame` với `effective_cap_fps()` cho cả `Video` & `Shader`; dùng `to_uniform_bytes_with_yuv` + `self.crossfade` |
| `TRUTH-012` | 4 | `HONESTLY_SCOPED` | Disable 4 control audio ở `settings.rs` & `Volume` ở `inspector.rs`; IPC `SetMuted`/`SetMasterVolume` trả `IpcResponse::Error { code: "unsupported", ... }` |
| `TRUTH-013` | 2 | `FIXED (REAL)` | Bổ sung `DwmGetWindowAttribute(DWMWA_CLOAKED = 14)` và `is_fullscreen_popup_covering_monitor` (`WS_POPUP` >= 99% `rcMonitor`) trong `taskbar_accent.rs` (kiểm tay Win10 ở mục 16) |
| `TRUTH-014` | 2 | `FIXED (REAL)` | Thay `0x1E0` bằng `accent_flags_for_policy` (`0` cho `Off`, `0x02` cho mọi style active kể cả `Clear@0%`) + `normalize_accent_gradient_color` đổi `Clear` `0x0000_0000 -> 0x00FF_FFFF` (quirk DWM Win10 `19045.2965`) |
| `TRUTH-015` | 3 | `FIXED (REAL)` | `local_minute_of_day()` (`GetLocalTime`), `next_shuffle_seed()` động, và `tick_playlists()` trong `DaemonApp` (kiểm rotation & schedule mỗi 5s) |
| `TRUTH-016` | 4 | `HONESTLY_SCOPED` | Ghi chú trung thực EN/VI trên `pages/playlists.rs` rằng `ScheduleRule`/`MonitorAssignment` chưa có UI editor ở v1.0 (sửa trực tiếp `playlists.json`) |
| `TRUTH-017` | 4 | `HONESTLY_SCOPED` + `WM_DISPLAYCHANGE` | Nối `WM_DISPLAYCHANGE` (`0x007E`) -> `take_display_changed()` trong `tray.rs`/`daemon.rs`; disable `Clone`/`Span` và `crossfade_ms` trên UI kèm ghi chú v1.0 |
| `TRUTH-018` | 2 | `FIXED (REAL)` | Lưu `guard_target_fps` vào `effective_cap_fps()`, đọc `primary_monitor_refresh_hz()` (`EnumDisplaySettingsW`), gán `initial_state.tier = detected_tier` và dùng `resolve_pause_mode` trong `SetPaused` |
| `TRUTH-019` | 4 | `HONESTLY_SCOPED` | Thêm `settings.performance.v1_scope_note` (EN/VI) ghi rõ phím tắt khay hệ thống và tạm dừng `Win+L` chưa hỗ trợ ở v1.0 |
| `TRUTH-020` | 1 | `FIXED (REAL)` | `apply_crash_outcome_to_config` trả `Option<String>` (`Some("dx12_warp")`) và `MediaGpuRenderer::init` tôn trọng `renderer_override` |
| `TRUTH-021` | 4 | `FIXED (REAL)` | `paths.rs` đọc & validate custom `storage.addons_dir`/`cache_dir` khi `!portable`; giữ cô lập `tools/` & `cache/` khi `portable`; hiển thị chỉ đọc trong `settings.rs` |
| `TRUTH-022` | 3 & 4 | `FIXED (REAL)` + `HONESTLY_SCOPED` | Thêm 7 field `#[serde(default)]` vào `PackageManifest` (có finite clamp), `save_system_report()` ưu tiên `engine_active_backend`, sửa `redact_personal_paths` cho username có dấu cách không `\` cuối; disable `check_updates` khi `RELEASE_REPO_URL.is_none()` |
| `TRUTH-023` | 3 | `FIXED (REAL)` | Thêm `UiTheme` + `general.theme` (`#[serde(default)]`) và `set_theme()`; `set_language()` kiểm `config_locked` và gửi `IpcRequest::ApplyConfig` |
| `TRUTH-024` | 3 | `FIXED (REAL)` | Gọi `sync_startup_on_boot()` trong `run_daemon`; `shutdown_background_workers()` chờ cả `thumb_running` |

### Kết quả Cổng Kiểm duyệt Cuối (Wave 4/4)

- `cargo fmt --check`: `PASS` (`exit 0`)
- `cargo clippy --workspace --all-targets -- -D warnings`: `PASS` (`exit 0`)
- `cargo test --workspace --no-fail-fast --quiet`: `PASS` (`exit 0`) — `235 passed / 0 failed / 1 ignored` (`vela-core`: `129/0/1`, `vela-engine`: `79/0/0`, `vela-ui`: `27/0/0`; test ignored duy nhất: `live_github_metadata_uses_native_tls_without_panic`).
- `cargo build --release --workspace`: `PASS` (`exit 0`, `89.52s`)
  - `target\release\vela-engine.exe`: `8,028,672 bytes`, `2026-12-22 13:09:44`, PE subsystem `WINDOWS_GUI(2)`
  - `target\release\vela-ui.exe`: `17,353,728 bytes`, `2026-12-22 13:09:43`, PE subsystem `WINDOWS_GUI(2)`
- Audit `unsafe` ngoài `crates/vela-engine/src/platform/windows/`: `0` code hits (chỉ 1 chuỗi văn bản tại `crates/vela-core/src/error.rs:37`).
- Parity `locales/{en,vi}.toml`: `227/227` key (`ONLY_EN=0`, `ONLY_VI=0`, `BANG_EN=0`, `BANG_VI=0`).
- Đã xóa 2 thư mục `%TEMP%` sót từ Vòng 8 (`vela_tr8_lib_11708`, `vela_tr8_lib_15404`); giữ nguyên 4 thư mục QA cũ ngày `2026-12-21`.
- Không sửa `docs/QA_BUG_LOG.md`, không chạm `C:\Users\gitth\Desktop\vela-portable`, `%APPDATA%`, `%LOCALAPPDATA%`, registry `HKCU\...\Run`, Named Pipe thật, `Shell_TrayWnd`, `WorkerW`, không commit/push git.

### Ghi chú Tối ưu Vòng 2/5 (Light DXGI Probe)

- `daemon.rs` (khi `renderer` là `Auto`/`Dx12`) và `lib.rs` (`--probe` mặc định) chuyển sang `d3d11_mf::enumerate_dxgi_adapters()` (thuần `CreateDXGIFactory1` / `EnumAdapters1`), giữ `--probe --wgpu` và nhánh `Vulkan`/`Gl` dùng `vela_core::probe::enumerate_adapters()`.
- `vela-ui` (`state.rs` & `app.rs`) bỏ gọi `enumerate_adapters()` lúc khởi động: suy luận từ `cached_probe` khi headless và đọc lại trực tiếp `cc.wgpu_render_state.adapter.get_info()` từ `eframe`.
- Audit toàn repo xác nhận `0` dùng `tokio`/`rayon`/`available_parallelism`; `refresh_windows_transparency()` chỉ chạy lúc startup, mở `Displays`, hoặc bấm `Save`.

### Ghi chú Tối ưu Vòng 3/5 (D3D11/MF SRV Cache, Latency & Pause Release)

- Đã thử nghiệm thực tế `MF_SA_D3D11_BINDFLAGS` (`D3D11_BIND_DECODER | D3D11_BIND_SHADER_RESOURCE`) trên Windows 10 `19045.2965` + RTX 3060 (`560.94`): driver vẫn giữ `gpu-copy-nv12` (`array_size=9` synth / `11` real, `6.76 ms/f` real, `Copy=0.17%`), nên đã gỡ lời gọi `SetCurrentMediaType` lặp thừa và giữ `gpu-copy-nv12` làm mặc định ổn định.
- Bổ sung cache SRV `(Y, UV)` theo `(tex_ptr, subresource)` cho nhánh direct (`ArraySize > 1`, giới hạn 32 slice), đặt `IDXGIDevice1::SetMaximumFrameLatency(1)`, đảm bảo `keep_last_frame_release_sample` luôn xả `current_sample` + cache SRV kể cả ở `gpu-copy-nv12`, và kiểm chứng unit test `r3_mf_eof_loop_skip_copy_and_pause_release_test` (lặp EOF không phình pool, skip `-skip` không chạy `CopySubresourceRegion`).
- Idle daemon cô lập: `0.0000%` tổng CPU (`0.00ms` delta trong `2010ms`), `WS=11.7 MB`, `Priv=57.0 MB`, `Threads=6`.

### Ghi chú Tối ưu Vòng 4/5 (NVDEC Options & Benchmark A/B 4K60)

- Inspector thêm cảnh báo không tự kẹp tốc độ (`library.speed_overdecode_hint`) khi `default_fps * speed > max_fps` và khu vực `Optimize copy` thủ công không phá bản gốc (`OptimizePreset`: `MatchDisplay30`, `MatchDisplay60`, `Uhd4k30` trong `boost.rs`, xuất H.264 `yuv420p` vào `cache/optimized/`).
- Benchmark cô lập (`--probe-mf ... --bench-secs 3 --cap-fps 60`, offscreen 1080p RT, `vk=gl=ow=False`): `4k60_1x` (`WS=154.7MB`, `Priv=358.1MB`, `VD=30.09%`, `169/169/0`), `4k60_2x` (`WS=177.5MB`, `Priv=380.8MB`, `VD=63.56%`, `321/161/160 skipped`), `1080p60_1x` (`WS=76.9MB`, `Priv=148.4MB`, `VD=8.60%`), `1080p30_1x` (`WS=76.4MB`, `Priv=148.8MB`, `VD=5.90%`). Deep pause khi MF mở: `0.0289%` CPU (`Th=25`, `WS=133.5MB`, `Priv=340.8MB`).

## 19. Tổng kết Opt & Fix Loop (`R1–R5`) & Checklist Kiểm tay Windows 10

### 19.1 Tóm tắt thay đổi qua 5 vòng

| Vòng | Nội dung chính | Kết quả đo / kiểm chứng |
| --- | --- | --- |
| R1 | Sửa Taskbar `Clear #000000 @ 0%` (`accent_flags_for_policy` trả `0` chỉ cho `Off`, `0x02` cho mọi style active kể cả `Clear@0%`; `normalize_accent_gradient_color` đổi `(2, 0x0000_0000) -> 0x00FF_FFFF` tránh quirk DWM Win10 `19045.2965`); thêm cảnh báo read-only `EnableTransparency == 0` EN/VI | `truth_r5_taskbar` + `policy_tests` + `parse_enable_transparency_reg_output` PASS; lập baseline live `PID 2600` (`WS=247.2MB`, `Priv=469.3MB`, `Th=76`, `VD=51.99%`, nạp `vulkan-1`/`nvoglv64`/`ow-graphics-vulkan`) |
| R2 | Chuyển probe startup ở `daemon.rs` (`Auto`/`Dx12`) và `--probe` sang `d3d11_mf::enumerate_dxgi_adapters()` (giữ `--probe --wgpu` và nhánh `Vulkan`/`Gl`); `vela-ui` tái dùng `cc.wgpu_render_state.adapter.get_info()` | Daemon rảnh cô lập: `WS=11.6MB`, `Priv=57.0MB`, `Th=6`, `Handles=222`, `vk=gl=ow=False`; audit repo `0` `tokio`/`rayon`/`available_parallelism` |
| R3 | Thêm `direct_srv_cache` (khi `ArraySize > 1`, tối đa 32 slice), `IDXGIDevice1::SetMaximumFrameLatency(1)`, đảm bảo `keep_last_frame_release_sample` luôn dọn `current_sample` + SRV cache; thử nghiệm `MF_SA_D3D11_BINDFLAGS` | Driver Win10 RTX 3060 (`560.94`) vẫn trả `gpu-copy-nv12` nên đã gỡ gọi thừa `SetCurrentMediaType`; `r3_mf_eof_loop_skip_copy_and_pause_release_test` PASS; idle CPU `0.0000%` |
| R4 | Thêm cảnh báo `library.speed_overdecode_hint` (không tự kẹp `speed`) và `OptimizePreset` (`MatchDisplay30`, `MatchDisplay60`, `Uhd4k30` — H.264 `yuv420p` không phá file gốc) + worker nền trong Inspector | `OPT_ENCODE_EXIT 1080p60=0 1080p30=0`; parity EN/VI `238/238` (`0` `!`); xem bảng A/B 19.2 |
| R5 | Cổng kiểm duyệt cuối, audit đóng gói `single-file-portable` (`include_str!` nhúng đủ 238 key EN/VI), audit `unwrap`/`expect`/`unsafe`/`%TEMP%` | Xem số liệu mục 19.3 |

### 19.2 Bảng Benchmark A/B (`--probe-mf ... --bench-secs 3 --cap-fps 60`, offscreen 1080p RT)

> Lưu ý: clip gốc tổng hợp `testsrc2` (`11.18 MB / 46.87 Mbps`, 2s, 4K60 H.264) nén sang `1080p` còn `~3 Mbps` khá nhẹ; video thực tế phức tạp sẽ có dung lượng và `Video Decode %` cao hơn tương ứng nhưng vẫn giữ xu hướng giảm mạnh so với 4K60 `2.0x`.

| Kịch bản | File / Bitrate | `array_size` | `decoded / uploaded / skipped` | `avg ms/decode` | `peak WS` | `peak Priv` | `Th` | `VD %` | `3D %` | `Copy %` | `Read / Write` | `vk/gl/ow` |
| --- | --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- | --- |
| `4k60 @ 1.0x` | `11.18 MB` / `46.87 Mbps` | `12` | `169 / 169 / 0` | `17.76` | `154.7 MB` | `358.1 MB` | `72` | `30.09%` | `1.88%` | `0.04%` | `22.86 / 0.00 MB` | `False` |
| `4k60 @ 2.0x` (`-skip`) | `11.18 MB` / `46.87 Mbps` | `12` | `321 / 161 / 160` | `9.35` | `177.5 MB` | `380.8 MB` | `73` | `63.56%` | `2.27%` | `0.17%` | `34.00 / 0.00 MB` | `False` |
| `1080p60 @ 1.0x` | `0.72 MB` / `3.02 Mbps` | `12` | `172 / 172 / 0` | `17.46` | `76.9 MB` | `148.4 MB` | `71` | `8.60%` | `1.48%` | `0.07%` | `1.73 / 0.00 MB` | `False` |
| `1080p30 @ 1.0x` | `0.70 MB` / `2.83 Mbps` | `12` | `86 / 86 / 0` | `34.92` | `76.4 MB` | `148.8 MB` | `71` | `5.90%` | `0.87%` | `0.07%` | `1.69 / 0.00 MB` | `False` |
| Deep pause (MF mở) | — | — | `0 / 0 / 0` | — | `133.5 MB` | `340.8 MB` | `25` | — | — | — | — | `False` |
| Daemon rảnh (R3) | — | — | — | — | `11.7 MB` | `57.0 MB` | `6` | — | — | — | — | `False` |

### 19.3 Checklist kiểm tay Windows 10 (sau khi cập nhật `Vela.exe`)

1. **Đóng gói bản mới** (chỉ chạy sau khi thoát `Vela.exe` đang mở):
   - Cho `test\Vela.exe`: `.\scripts\package-portable.ps1 -SingleFile`
   - Cho `dist\Vela.exe`: `.\scripts\package-portable.ps1 -SingleFile -SingleFileOutDir dist`
   - Không cần chép kèm `locales\` (`crates/vela-core/src/i18n.rs` nhúng sẵn cả 238 key EN/VI bằng `include_str!`).
2. **Taskbar `Clear #000000 @ 0%` vs `30%`:** kiểm `Clear` với `#000000` ở `0%` (phải trong suốt sạch, không xanh `#4A51A8`) và ở `30%` (giữ phủ đen mờ 30%); thử thêm `Blur` và `Acrylic`.
3. **Cảnh báo `EnableTransparency`:** tạm tắt `Transparency effects` trong Windows Settings -> mở tab `Displays` chọn `Clear` -> xác nhận hiện dòng cảnh báo EN/VI; bật lại -> bấm `Save` -> xác nhận cảnh báo biến mất.
4. **Cảnh báo `speed_overdecode_hint`:** chọn video 60fps với `max_fps = 60`, kéo `Speed` từ `1.0x` lên `2.0x` -> xác nhận hiện dòng cảnh báo `~120 fps` dưới thanh `Speed` và `speed` không bị tự kẹp về `1.0x`.
5. **Tạo `Optimize copy` với đường dẫn tiếng Việt / `[2026]`:** chọn video có dấu tiếng Việt và `[2026]` -> chọn `Match display 60fps` -> bấm `Create optimized copy` -> xác nhận tạo bản sao trong `cache\optimized\`, thêm vào Library, không sửa/xóa file gốc.
6. **RAM, Video Decode & DLL thực tế khi đã đóng UI:** đặt `renderer = "auto"` trong `config.toml`, phát 4K60 ở `1.0x`, đóng cửa sổ UI bằng nút `X`, mở Task Manager / Process Explorer kiểm tra không còn `vulkan-1.dll`, `nvoglv64.dll`, `ow-graphics-vulkan.dll` trong tiến trình `Vela.exe --daemon --portable` và đối chiếu RAM / `Video Decode %` khi chuyển `Pause`.

## 20. Nâng cấp Vela v1.1 (`Hướng B + Hướng C`, Wave 1/4 -> 4/4)

| Wave | Hạng mục | Thay đổi chính & Test | Giới hạn trung thực v1.1 |
| --- | --- | --- | --- |
| 1/4 (B) | Library metadata & Inspector layout | `LibraryEntry` thêm `#[serde(default)] width/height/file_size_bytes`; `format_entry_meta_line` hiển thị `Video · 3840x2160 · 60fps · 63.7 MB` (ẩn `None`/`0x0`); `Apply`/`Export .vela`/`Remove` chuyển lên ngay dưới slider; `Optimize copy` nằm trong card viền riêng phía dưới kèm nút `Open Addons & Cache` khi thiếu `ffmpeg` | Video cũ chỉ tự probe kích thước 1 lần mỗi phiên (`meta_probed_ids`) tránh lặp spawn |
| 2/4 (C1) | Playlists Editor (`TRUTH-016`) & Update check (`TRUTH-022`) | Thêm `days_of_week` (`#[serde(default)]`, `0=CN..6=T7`), `parse_hhmm`/`format_hhmm`, `add/remove_schedule_rule`, `add/remove_monitor_assignment`, `EngineState.monitors`, form UI đầy đủ trong `pages/playlists.rs` & nối `local_weekday_sun0()` ở `daemon.rs`. Thêm `#[serde(default)] general.update_repo` (`owner/repo`), `validate_github_repo_slug`, `parse_semver_tuple`, `check_github_updates_live` (`ureq NativeTls`), poll nền trong `app.rs` | `MonitorAssignment` áp dụng cho chọn playlist; nhiều luồng video độc lập theo từng màn vẫn giới hạn; `update_repo` mặc định `None` (không bịa URL) |
| 3/4 (C2) | Global Hotkeys & `Win+L` Lock Pause (`TRUTH-019`) | Đưa `parse_hotkey`/`format_hotkey`/`validate_hotkey_map` về `vela_core::hotkeys`; gắn `RegisterHotKey`/`UnregisterHotKey`/`WM_HOTKEY` + `WTSRegisterSessionNotification`/`WTSUnRegisterSessionNotification`/`WM_WTSSESSION_CHANGE` trong `tray.rs`; thêm `#[serde(default = true)] pause_on_lock` + `LockPauseState` trong `guard.rs`; mở cấu hình phím tắt ở `Settings -> Performance` | Cần kiểm bấm phím toàn cục & `Win+L` thực tế trên Win10 (`NEEDS_MANUAL`); phím đã bị app khác chiếm chỉ log cảnh báo |
| 4/4 (C3) | MF/WASAPI Audio & Auto-Mute (`TRUTH-012`) | Thêm `platform/windows/audio.rs` (thread MF PCM + WASAPI render buffer giới hạn độc lập với D3D11/MF video); thêm `IpcRequest::ToggleMute` + `TRAY_CMD_TOGGLE_MUTE` (`Mute`/`Unmute`); nối `entry.volume`, `master_volume`, `muted`, `auto_mute_fullscreen`, và WASAPI `IAudioSessionManager2` + `IAudioMeterInformation` (poll 750ms khi âm thanh bật, bỏ qua PID của Vela) | Tự tắt tiếng khi `speed != 1.00x` (chưa có kéo giãn giữ cao độ); nhánh `ffmpeg-pipe` WebM/MKV chưa bật âm thanh ở v1.1 |

> Tổng kết số lượng sau v1.1 (cùng 78 dòng chuẩn): `REAL=62, HONESTLY_SCOPED=4, NEEDS_MANUAL=12, PARTIAL=0, STUB=0, BROKEN=0` (đã cộng `+10 REAL`, `+2 NEEDS_MANUAL`, `-12 HONESTLY_SCOPED`; xác minh lại bằng script tách cột sau Wave 4).

### 20.1 QA Deep Audit Sign-off (`Vòng 1/6 -> 6/6`, [QA_V1_1_DEEP_AUDIT.md](QA_V1_1_DEEP_AUDIT.md))

- Đã sửa trọn bộ **`18` mục (`V11-BUG-001`..`V11-BUG-017`, gồm `004a`/`004b`: `2 P0`, `10 P1`, `6 P2`, `0` còn mở)**, qua cổng kiểm duyệt `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, **`257 passed / 0 failed / 1 ignored`**, và dry-run `single-file-portable` (`Vela.exe` tạm `20,153,856 B`, `SUBSYSTEM=2`, `I18N_INCLUDE_STR=2`, `273/273` EN/VI, `auto`: `BOOT_MS=1227 / SHUT_MS=100`, `vulkan`: `BOOT_MS=119 / SHUT_MS=74`, `vk=gl=ow=False`, `EXIT_CODE=0`).
- **Lưu ý cấu hình & cập nhật bản `dist\`:**
  - `dist\config.toml` hiện vẫn đặt `renderer = "vulkan"`. Daemon đã không còn nạp Vulkan/GL lúc boot (`vk=gl=ow=False`), nhưng khi phát wallpaper nên đổi `renderer = "vulkan"` về `"auto"` nếu muốn tránh nạp `vulkan-1.dll`, `nvoglv64.dll`, `ow-graphics-vulkan.dll` trong lúc phát.
  - Sau khi thoát `Vela.exe` đang chạy, cập nhật bản phát hành bằng: `.\scripts\package-portable.ps1 -SingleFile -SingleFileOutDir dist` (hoặc bỏ `-SingleFileOutDir dist` để cập nhật `test\Vela.exe`).
- **Checklist kiểm tay trực tiếp còn lại (`NEEDS_MANUAL`):**
  1. Âm thanh loa thật trên video native MP4 ở `speed = 1.00x` (bao gồm loop qua EOF sau fix `VT_I8 = 0`), tự tắt khi `speed != 1.00x` và tự mở lại khi về `1.00x`, rút/đổi tai nghe mặc định (backoff 5 lần retry + `ReloadConfig`).
  2. Auto-mute khi mở game fullscreen (`FC ONLINE`) và khi app khác phát âm thanh.
  3. Phím tắt toàn cục (`Ctrl+Alt+P/Right/M`, đổi/xóa trong `Settings`) và `Win+L` (`pause_on_lock` + pause tay khi đang khóa).
  4. Taskbar `Clear #000000 @ 0%` (trong suốt sạch, không xanh `#4A51A8`) trên Windows 10 `19045.2965` cùng `Blur`/`Acrylic` và `Default when maximized`.
  5. Do `--probe-mf` ẩn stdout dưới `WINDOWS_GUI(2)`, mọi xác nhận chất lượng hình ảnh/âm thanh đầu-cuối cần quan sát trực tiếp khi chạy `Vela.exe` thật (lưu ý thêm clip 4K60 tổng hợp `0.25 MB` ở Vòng 5 chỉ kiểm hồi quy DLL/Thread, không thay thế video 4K60 thực tế nặng).

## 21. Chốt Shoelace QA 20/20 ([QA_SHOELACE_20R.md](QA_SHOELACE_20R.md))

- **Tổng kết:** Đã sửa **`98` lỗi thật (`0 P0 / 72 P1 / 26 P2`, `0` còn mở)** qua 20 vòng đối chiếu 2 chiều (`SL-BUG-001`..`SL-BUG-098`).
- **Cổng kiểm duyệt cuối (`R20/20`):** `cargo fmt --check` (`0`), `cargo clippy --workspace --all-targets -- -D warnings` (`0`), **`336 passed / 0 failed / 1 ignored`** (`vela-core 157/0/1`, `vela-engine 122/0/0`, `vela-ui 57/0/0`), `REAL_PROD_UNWRAP_EXPECT=0`, `UNSAFE_OUTSIDE_WIN=1` (`crates/vela-core/src/error.rs:37`), `EXIT_ZERO=0`, `WORKING_SET_TRIM=0`, `LOCALE_EN=259 LOCALE_VI=259` (`0` `!`, `I18N_INCLUDE_STR=2`).
- **Soak 20 chu kỳ cô lập & Single-File dry-run:**
  - `sl_r20_soak_20_cycles_ipc_state_and_metrics`: `HANDLES=160` cố định (`Δ=0`), `THREADS=5` cố định (`Δ=0`), `WS_MB=10.90..11.27`, `PRIV_MB=2.06..2.35`, `STOP_MS=5..6`.
  - `target\release\vela-ui.exe` (`single-file-portable`, `20,271,104 B`, `PE_SUBSYSTEM=2`) chạy từ `%TEMP%\sl_r20_sf_đẹp [2026] & '1'\Vela.exe`: `CLI_EXIT help=0 bogus=2 bench_only=2 probe=0`; `auto` (`BOOT_MS=902`, `WS=12.33 MB`, `H=236`, `Th=6`, `vk=gl=ow=False`, `SHUT_MS=37`, `EXIT_CODE=0`); `vulkan` (`BOOT_MS=141`, `WS=12.31 MB`, `H=236`, `Th=6`, `vk=gl=ow=False`, `SHUT_MS=0`, `EXIT_CODE=0`).

| Phân nhóm | Hạng mục tiêu biểu | Trạng thái |
| --- | --- | --- |
| **Verified Runtime** | IPC framing & single-instance (`vela-engine` pipe + `vela-ui` `File::try_lock()`), CLI routing trước lock (`SL-BUG-098`), atomic config/library/playlist/backup/BOM, DXGI-light probe (`vk=gl=ow=False`), `MF_MT_MINIMUM_DISPLAY_APERTURE` & `MF_MT_PIXEL_ASPECT_RATIO`, `wgpu` error scopes & `min_binding_size=80`, `Boost FPS` / `Optimize copy`, Addons HTTPS redirect/8 MiB cap/zip symlink & dup guard, `i18n` BOM + single-pass `t_args` (`259/259`), WCAG AA contrast (`Palette::accent_text`) | Đã kiểm chứng tự động + dry-run cô lập |
| **Degraded (Graceful Fallback)** | `MF` thiếu codec (`0xC00D5212` HEVC) hoặc lỗi tạo thiết bị -> hạ sang `ffmpeg-pipe` (`d3d11va` -> `sw`) kèm backoff; `crash_guard` hạ renderer; `UiInstanceLock` fail-open nếu thư mục read-only | Hành vi dự phòng an toàn, có log cảnh báo |
| **Disabled v1.0** | `DisplayMode::{Clone, Span}`, `display.crossfade_ms`, âm thanh nhánh `ffmpeg-pipe` (WebM/MKV) và âm thanh khi `speed != 1.00x` | Đã khóa / ghi chú trung thực trên UI & tài liệu |
| **Honest Limit (`NEEDS_MANUAL`)** | `MonitorAssignment` mới dùng cho chọn playlist (chưa mở nhiều luồng video độc lập theo từng màn); chưa tự động kiểm được loa WASAPI thật, game fullscreen `FC ONLINE`, phím tắt toàn cục & `Win+L`, Taskbar `Shell_TrayWnd` thật, hotplug cáp màn/DPI `150%`/restart `explorer.exe`, internet GitHub API/TLS thật, và tràn pixel `eframe` ở `840x560`/`1920x1080` | Cần người dùng kiểm tay trên Windows 10 sau khi chép bản `Vela.exe` mới |

### Checklist kiểm tay nhanh Windows 10 (sau khi thoát Vela và đóng gói bản mới)
1. Cập nhật binary: `.\scripts\package-portable.ps1 -SingleFile` (`test\Vela.exe`) hoặc thêm `-SingleFileOutDir dist` (`dist\Vela.exe`).
2. Mở `Vela.exe` -> bấm `Start engine` -> double-click `Open Vela` từ Tray (xác nhận không mở 2 cửa sổ UI trùng nhau).
3. Kiểm `Taskbar`: `Clear #000000 @ 0%` (trong suốt sạch), `Blur`, `Acrylic`, và `Default when maximized`.
4. Kiểm video MP4 ở `1.00x` (âm thanh, loop EOF, đổi `speed != 1.00x` tự tắt tiếng rồi về `1.00x`), game fullscreen (`FC ONLINE`), `Win+L`, và phím tắt toàn cục.
5. Kiểm Dark/Light theme (nút `Apply`, lỗi Update Check ở `Diagnostics`), chuyển `EN`/`VI`, và đóng UI bằng `X` rồi kiểm `Task Manager` xác nhận `vk=gl=ow=False` khi `renderer = "auto"`.
