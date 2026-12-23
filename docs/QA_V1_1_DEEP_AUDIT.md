# Vela v1.1 Deep Audit & QA Bug Log (6 Vòng)

> Nhật ký kiểm toán độc lập cho Vela v1.1 (`Hướng B + Hướng C`). Không ghi đè [QA_BUG_LOG.md](QA_BUG_LOG.md).

## Vòng 1/6 — P0 Blocker (`Start engine` không lên & không hiện lỗi)

### Hiện trạng đọc chỉ-đọc trên máy (không sửa/xóa, không chạm game `FC ONLINE`)
- Process đang chạy: `FC ONLINE` (`fclauncher`, `fco-vn` x4, `fczf`) và `Vela.exe` PID `2404` (`test\Vela.exe`, `2026-12-23 14:49:55`). Không có Named Pipe `\\.\pipe\vela-engine` nào đang mở.
- `dist\config.toml` và `test\config.toml` đều có `[graphics] renderer = "vulkan"`; `test\crash_state.json` có `crash_timestamps_secs: []`, `safe_mode: false`.
- `Desktop\vela-portable\config.toml` có `renderer = "dx12"`, `gpu_preference = "off"`, `auto_setup_addons = true` (bản cũ 2026-12-22).
- Windows Event Viewer (Application Error 24h gần nhất): không có sự kiện crash nào khớp `Vela`/`vela-engine`/`vela-ui`/`MFCORE`/`WASAPI`.

### Danh sách Bug phát hiện & Xử lý (Vòng 1/6)

| Bug ID | Mức độ | File:Line | Kịch bản tái hiện | Nguyên nhân gốc | Trạng thái |
| --- | --- | --- | --- | --- | --- |
| `V11-BUG-001` | **P0** | `crates/vela-engine/src/daemon.rs:2019-2026`, `crates/vela-ui/src/ipc_client.rs:114`, `crates/vela-ui/src/state.rs:1099,1222` | Để `renderer = "vulkan"` (đúng cấu hình `dist\` & `test\`), bấm `Start engine` | `run_daemon` chạy `vela_core::probe::enumerate_adapters()` (`wgpu::Instance(DX12\|VULKAN\|GL)`) **trước** khi mở Named Pipe IPC, mất **`3,183ms`** (`WS=58MB`, `Th=15`, nạp `vulkan-1`/`nvoglv64`/`ow-graphics-vulkan`), trong khi UI chỉ chờ **`2,000ms`** rồi timeout | **FIXED** (daemon luôn dùng DXGI-light khi boot, chỉ lưu `cached_probe` cho `Auto`/`Dx12`; UI nâng timeout lên `8s`. Đo lại: **`727ms`**, `WS=12.4MB`, `Th=6`, `vk=gl=ow=False`) |
| `V11-BUG-002` | **P0** | `crates/vela-ui/src/app.rs:138-189`, `crates/vela-ui/src/state.rs:353,1099,1221` | `Start engine` fail trên trang `Library` hoặc `Playlists` | `status_message` nằm sau `ScrollArea::vertical().auto_shrink([false, false])` nên bị đẩy khỏi màn hình; sidebar dưới nút `Start engine` không có dòng báo lỗi | **FIXED** (thêm `UiState.engine_error` hiển thị ngay dưới `Start engine` ở sidebar kèm tooltip; chuyển `status_message` vào `egui::Panel::bottom("vela_status_bar")` cố định) |
| `V11-BUG-003` | **P1** | `crates/vela-ui/src/ipc_client.rs:36-53,114-131`, `crates/vela-engine/src/lib.rs:282` | Daemon thoát sớm (code `1`) hoặc chạy từ working directory khác | `spawn_engine_daemon` vứt bỏ `Child` handle và không đặt `current_dir`; `WINDOWS_GUI(2)` dùng `Stdio::null()` nên lỗi `run_daemon` biến mất hoàn toàn | **FIXED** (đặt `current_dir`, giữ `Child` và gọi `try_wait()` mỗi 100ms để báo exit code sớm; ghi `logs/engine_startup_error.log` đã redact chỉ khi `run_daemon` trả `Err`) |
| `V11-BUG-004` | **P1** | `crates/vela-engine/src/daemon.rs:1943-1956`, `crates/vela-engine/src/platform/windows/tray.rs:480-499,626-640` | Gửi `IpcRequest::Shutdown` rồi mở lại daemon ngay | (a) Khi mutex `Local\VelaEngineSingleInstance` bị giữ nhưng pipe chết, daemon mới trả `Ok(())` im lặng; (b) `Shutdown` trả `ack`, xóa `crash_state.json`, đóng pipe (`Th: 6 -> 5`) nhưng tiến trình cũ không thoát trong 3–5s (có từ bản trước v1.1 `test\Vela.exe`) | **PARTIAL** (đã sửa nhánh (a) qua `decide_mutex_conflict_result` trả `Err` rõ ràng khi pipe không đáp `Ping`; giữ điều tra sâu treo thoát `SystemTrayGuard::drop` / `winit` sang Vòng 3/6 để không sửa mò ngoài phạm vi P0) |

### Kiểm tra khởi tạo phụ (Loop 1/6)
- `RegisterHotKey`: lỗi bị `tracing::warn!` và tiếp tục chạy (không fatal).
- `WTSRegisterSessionNotification`: trả `0` chỉ lưu `WTS_REGISTERED = false` (không fatal).
- `audio.rs`: thread lười chỉ mở khi phát video native; lỗi COM/MF/WASAPI/không có loa đều thoát yên lặng.
- `enumerate_monitors()` lúc boot: `.unwrap_or_default()` (không fatal).

### Kết quả Verify Vòng 1/6
- `cargo fmt --check`: `PASS` (`FMT_EXIT=0`)
- `cargo clippy --workspace --all-targets -- -D warnings`: `PASS` (`CLIPPY_EXIT=0`, `3.39s`)
- `cargo test --workspace --no-fail-fast --quiet`: `PASS` (`TEST_EXIT=0`, `249 passed / 0 failed / 1 ignored`: `vela-core 134/0/1`, `vela-engine 86/0/0`, `vela-ui 29/0/0`)
- `cargo build --release --workspace`: `PASS` (`RELEASE_EXIT=0`, `68.99s`)
- Repro `%TEMP%` với `test\config.toml` (`renderer = "vulkan"`):
  - Trước fix (`test\Vela.exe` read-copy): `PIPE_READY_VULKAN at 3183ms`, `Th=15`, `WS=58MB`, `vk=True`, `gl=True`, `ow=True`
  - Sau fix (`target\release\vela-engine.exe`): `FIXED_READY_VULKAN at 727ms`, `WS=12.4MB`, `Priv=57.1MB`, `Th=6`, `vk=False`, `gl=False`, `ow=False`
  - Test mutex conflict khi pipe đang sống: second instance thoát sạch. `TEMP_CLEANED=True`.
- Audits: `LOCALE_EN=273 LOCALE_VI=273 ONLY_EN=0 ONLY_VI=0 BANG_EN=0 BANG_VI=0`, `PROD_UNWRAP_EXPECT_COUNT=0`, `UNSAFE_OUTSIDE_WIN=1` (string literal tại `crates/vela-core/src/error.rs:37`).
- Chưa ghi đè `dist\`, `test\`, `Desktop\vela-portable`, hay `docs/QA_BUG_LOG.md`.

## Vòng 2/6 — Audit & Fix v1.1 B + C1 (`Library`, `Optimize copy`, `Playlists Editor`, `Update Check`, EN/VI 273 key)

### Kiểm tra độc lập các điểm chính
- Metadata `Library` (`width`/`height`/`file_size_bytes`): trong `test\`, hiển thị `Video · 60fps · 63.7 MB` bỏ qua độ phân giải vì chưa cài `ffmpeg` (`None` được ẩn, không hiện `0x0`).
- Độc lập giữa `Apply` và `Optimize copy`: nút `Apply` trong `inspector.rs` chỉ gọi `apply_selected_wallpaper()`, dropdown preset chỉ đổi `state.optimize_preset`.
- Audit locale EN/VI (`locales/en.toml`, `locales/vi.toml`): `273/273` key, `0` key lệch giữa hai ngôn ngữ, `0` dấu `!`, `0` lệch placeholder `{...}`, `I18N_INCLUDE_STR=2`. `0` key v1.1 bị bỏ không; còn 15 key cũ từ v1.0 chưa tham chiếu trực tiếp bằng literal (`addons.boost_fps`, `addons.boost_prereqs`, `addons.factor_label`, `addons.factor_x2`, `addons.factor_x4`, `addons.status_missing_manifest`, `addons.update`, `addons.warning_disk`, `addons.warning_igpu`, `error.disk_space_low`, `error.manifest_invalid`, `playlists.add_entry`, `playlists.interval`, `settings.general.language`, `settings.graphics.backend_fallback`). `does.not.exist` chỉ nằm trong negative unit test.

### Danh sách Bug phát hiện & Xử lý (Vòng 2/6)

| Bug ID | Mức độ | File:Line | Kịch bản tái hiện | Nguyên nhân gốc | Trạng thái |
| --- | --- | --- | --- | --- | --- |
| `V11-BUG-005` | **P1** | `crates/vela-core/src/addons.rs:395-617` | Nhập `update_repo` dạng `-owner/repo`, `owner./repo`, `owner/repo.git`; tag GitHub là `1.2.0-alpha` hoặc tag không phải semver; repo trả `404` | `validate_github_repo_slug` chấp nhận dấu `.`/`-` ở đầu/cuối và `.git`; `parse_semver_tuple` cắt bỏ prerelease khiến `1.2.0-alpha` bằng `1.2.0`; tag sai định dạng trả `Ok` báo đã mới nhất; `404` thiếu thông báo rõ | **FIXED** (siết `validate_github_repo_slug`; thêm `SemVer`/`parse_semver`/`compare_prerelease`/`compare_semver` theo SemVer 2.0, giữ `parse_semver_tuple`; từ chối tag sai định dạng và bỏ qua `prerelease` khi xét bản stable; bổ sung lỗi `404` trong `format_http_error` + unit test) |
| `V11-BUG-006` | **P1** | `crates/vela-core/src/playlist.rs:181-208`, `crates/vela-ui/src/pages/playlists.rs:56-69`, `crates/vela-ui/src/state.rs:1073-1092` | Xóa wallpaper khỏi `Library` khi đang nằm trong playlist/schedule/assignment; hoặc xóa playlist đang gán cho màn hình | `remove_entry` để sót `entry_id` treo trong `playlists`/`schedules`/`assignments`; `delete_playlist_and_clean_assignments` để sót dòng assignment rỗng `{ playlist_id: None, entry_id: None }` hiện `DISPLAY1 -> -` | **FIXED** (thêm `remove_entry_references` dọn playlist, schedule rỗng, `entry_id` và assignment rỗng; `remove_entry` lưu `playlists.json` và gọi `notify_engine_playlists_saved()`; `delete_playlist_and_clean_assignments` dọn assignment rỗng + unit test) |
| `V11-BUG-007` | **P1** | `crates/vela-core/src/boost.rs:351-377`, `crates/vela-ui/src/state.rs:487-576,1432-1607` | Đóng app khi `Optimize copy` đang chạy; hoặc video tên chứa `%` / stem dài > 100 ký tự | `run_optimize_ffmpeg` dùng `child.wait()` chặn cứng, không có cờ cancel/dọn `.part.mp4` khi thoát app hoặc lúc khởi động; `build_optimize_output_path` không thay `%` và không giới hạn độ dài tên | **FIXED** (thêm `optimize_cancel` & `optimize_worker_active` gắn vào `Drop`/`shutdown_background_workers`; thêm `cleanup_stale_optimize_parts`; chuyển `run_optimize_ffmpeg` sang vòng `try_wait()` 100ms có kill+wait+join stderr+xóa `.part.mp4`; thay `%` -> `_` và `.take(100)` trong `build_optimize_output_path` + unit test) |
| `V11-BUG-008` | **P2** | `crates/vela-ui/src/pages/inspector.rs:14-35`, `crates/vela-ui/src/state.rs` (`poll_thumbnails`) | Chỉnh slider bằng phím mũi tên trong `Inspector`; hoặc import thêm batch khi worker thumbnail đang chạy | `labeled_slider` chỉ trả `commit = true` khi `drag_stopped()`, bỏ qua phím mũi tên; `enqueue_thumbnails` bỏ sót item mới khi `thumb_running == true` | **FIXED** (`labeled_slider` trả `resp.drag_stopped() \|\| (resp.changed() && !resp.dragged())`; `poll_thumbnails` gọi lại `backfill_thumbnails()` khi channel đóng và `!self.thumb_ffmpeg_missing`) |

### Sửa kiểm thử tương thích Vòng 2/6
- `crates/vela-core/tests/truth_r9_settings_portable_lifecycle.rs:107-116`: thay cắt cố định 900 byte trên thân hàm `shutdown_background_workers` (bị cắt trước `thumb_running` sau khi thêm `optimize_cancel`/`optimize_worker_active`) bằng cắt tới `pub fn` kế tiếp.
- `crates/vela-core/src/boost.rs`: thêm unit test `optimize_output_path_sanitizes_percent_and_caps_long_names` (khớp hậu tố `opt_display30` / `opt_display60`).
- `crates/vela-ui/src/state.rs`: thêm unit test `qa_v11_r2_cleanup_parts_remove_entry_playlist_refs_and_optimize_guards`.

### Kết quả Verify Vòng 2/6
- `cargo fmt --check`: `PASS` (`FMT_EXIT=0`)
- `cargo clippy --workspace --all-targets -- -D warnings`: `PASS` (`CLIPPY_EXIT=0`, `4.98s`)
- `cargo test --workspace --no-fail-fast --quiet`: `PASS` (`TEST_EXIT=0`, `251 passed / 0 failed / 1 ignored`: `vela-core 135/0/1`, `vela-engine 86/0/0`, `vela-ui 30/0/0`)
- `cargo build --release --workspace`: `PASS` (`RELEASE_EXIT=0`, `98.44s`; tổng `138.55s`)
- Audits: `LOCALE_EN=273 LOCALE_VI=273 ONLY_EN=0 ONLY_VI=0 BANG_EN=0 BANG_VI=0 PH_MISMATCH_COUNT=0 I18N_INCLUDE_STR=2`, `PROD_UNWRAP_EXPECT_COUNT=0` (6 file đã chạm), `UNSAFE_OUTSIDE_WIN=1` (string literal `crates/vela-core/src/error.rs:37`), tất cả hàm đã sửa `<= 74` dòng (`run_optimize_ffmpeg`: 74 dòng).
- Bảo toàn môi trường: `dist\Vela.exe` (`19,913,216 B`, `2026-12-22 13:22:30`), `test\Vela.exe` (`20,127,744 B`, `2026-12-23 14:47:21`), `Desktop\vela-portable` (`2026-12-22 13:38:32`), `docs/QA_BUG_LOG.md` (`65,744 B`, `2026-12-21 22:22:13`), `FC ONLINE` và `Vela.exe` PID `2404` giữ nguyên. Chưa commit/push git.

## Vòng 3/6 — Fix `V11-BUG-004b` Shutdown Hang & Audit v1.1 C2 + Win32

### Danh sách Bug phát hiện & Xử lý (Vòng 3/6)

| Bug ID | Mức độ | File:Line | Kịch bản tái hiện | Nguyên nhân gốc | Trạng thái |
| --- | --- | --- | --- | --- | --- |
| `V11-BUG-004b` | **P1** | `crates/vela-engine/src/daemon.rs:1758-1785` | Gửi IPC `Shutdown` khi daemon chạy ở trạng thái idle (`ControlFlow::Wait`) | `winit-0.30.13` (`event_loop.rs:382-383`) gọi `runner.prepare_wait()` (kích hoạt `about_to_wait` -> `DaemonApp::shutdown()` -> `event_loop.exit()`) rồi gọi ngay `wait_for_messages_impl(..., runner.control_flow(), timeout)` mà **không** kiểm `exit_code()` trước, khiến main thread ngủ vô hạn trong `MsgWaitForMultipleObjectsEx(INFINITE)` dù `crash_state.json` đã xóa và pipe đã đóng (`Th: 6 -> 5`) | **FIXED** (đặt `event_loop.set_control_flow(ControlFlow::Poll)` ngay trước `event_loop.exit()` để `wait_for_messages_impl` trả về ngay; thêm nudge `NamedPipeHandle::connect_client(DEFAULT_PIPE_NAME)` để thoát listener khi `Shutdown` từ tray/window close; không dùng `std::process::exit(0)`. Đo lại: **`110ms`** / **`76ms`** thoát sạch `EXIT_CODE=0`) |
| `V11-BUG-009` | **P1** | `crates/vela-engine/src/platform/windows/tray.rs:128-132,566-573,626-660` | `SystemTrayGuard::drop` chạy sớm trước khi thread tray kịp lưu `TRAY_HWND` | `drop()` đọc `TRAY_HWND == 0`, bỏ qua `PostMessageW(WM_CLOSE)` và gọi `handle.join()` gây deadlock | **FIXED** (thêm `TRAY_STOP_REQUESTED: AtomicBool` reset lúc `spawn()`, set `true` trước khi đọc `TRAY_HWND` ở `drop()`, kiểm tra và post `WM_CLOSE` ngay sau khi `run_tray_loop` lưu `TRAY_HWND`) |
| `V11-BUG-010` | **P2** | `crates/vela-core/src/hotkeys.rs:24-156`, `crates/vela-engine/src/platform/windows/tray.rs:267-310`, `crates/vela-ui/src/state.rs:263-279` | Gán trùng 1 tổ hợp phím cho 2 hành động (vd `pause = "Ctrl+Alt+P"`, `next = "ctrl+alt+p"`) hoặc cấu hình chuỗi sai/alias modifier trùng/`F13`/non-ASCII | `validate_hotkey_map` không phát hiện duplicate binding giữa các hành động; `SettingsForm::apply_to_config` ghi trùng xuống `config.toml`; `sync_hotkeys_on_hwnd` không bỏ qua trước khi gọi `RegisterHotKey` | **FIXED** (thêm `HotkeyError::DuplicateBinding` trong `validate_hotkey_map`; lọc trùng trong `SettingsForm::apply_to_config` và `sync_hotkeys_on_hwnd` kèm cảnh báo; bổ sung unit test biên) |
| `V11-BUG-011` | **P2** | `crates/vela-engine/src/daemon.rs:1830-1940` | Xảy ra `WM_DISPLAYCHANGE` (cắm/rút màn, đổi DPI/màn chính) | `take_display_changed()` chỉ được kiểm bên trong `if self.gpu.is_some()` và `shared.monitors` không bao giờ cập nhật lại sau khi boot; đồng thời `about_to_wait` dài 108 dòng | **FIXED** (tách `refresh_monitors_if_display_changed` chạy cả khi chưa bật wallpaper để cập nhật `shared.monitors`, tách `next_poll_wait` để giữ `about_to_wait` dưới 80 dòng) |

### Hạng mục Audit đã xác minh ổn (Vòng 3/6)
- Global Hotkeys: `RegisterHotKey` lỗi chỉ `tracing::warn!` và tiếp tục đăng ký các hotkey còn lại; `ReloadConfig` gọi `update_tray_hotkeys` -> `unregister_all_hotkeys` trước khi đăng ký bộ mới (tắt hết vẫn gỡ sạch); gỡ hotkey trong `WM_CLOSE`, `WM_DESTROY` và sau vòng `GetMessageW`.
- `Win+L` (`pause_on_lock` + `paused_by_lock`): `WTSRegisterSessionNotification` / `WTSUnRegisterSessionNotification` bảo vệ bằng `WTS_REGISTERED.swap(false)`; đã bổ sung test ma trận trong `guard.rs` cho double lock, lock + pause tay khi khóa + unlock, `pause_on_lock = false`, và phối hợp với fullscreen guard (không tự bật audio/video khi fullscreen còn active).
- `taskbar_accent.rs`: giữ nguyên `accent_flags_for_policy` (`0 => 0`, `_ => 0x02`) và `normalize_accent_gradient_color` (`Clear #000000 -> 0x00FF_FFFF`), `DWMWA_CLOAKED = 14`, restore trong `WM_CLOSE` / `TaskbarGuard::drop` / `DaemonApp::shutdown` và reapply trên `TaskbarCreated`.
- Tray EN/VI: `show_context_menu` đọc `current_tray_language()` trực tiếp mỗi lần mở menu; đã bổ sung test round-trip `set_tray_language` và đủ cặp `(paused, muted)` cho cả EN/VI.
- `build_startup_command`: đã bổ sung test quote cho đường dẫn chứa khoảng trắng, dấu tiếng Việt, `[2026]`, `&`, `%` và dấu ngoặc kép (chỉ unit test, không đụng registry `HKCU\...\Run` thật).

### Kết quả Verify Vòng 3/6
- `cargo fmt --check`: `PASS` (`FMT_EXIT=0`)
- `cargo clippy --workspace --all-targets -- -D warnings`: `PASS` (`CLIPPY_EXIT=0`, `3.48s`)
- `cargo test --workspace --no-fail-fast --quiet`: `PASS` (`TEST_EXIT=0`, `251 passed / 0 failed / 1 ignored`: `vela-core 135/0/1`, `vela-engine 86/0/0`, `vela-ui 30/0/0`)
- `cargo build --release --workspace`: `PASS` (`RELEASE_EXIT=0`, `66.04s`; tổng `97.1s`)
- Kiểm chứng shutdown cô lập trong `%TEMP%` (`target\release\vela-engine.exe`, `renderer = "auto"`, `taskbar.style = "off"`):
  - `RUN1`: `READY=True`, `BOOT_MS=1240`, `vk=False gl=False ow=False`, `SHUT_RESP={"type":"ack"}`, `SHUTDOWN_EXITED_3S=True`, `SHUT_MS=110`, `EXIT_CODE=0`
  - `RUN2_REOPEN`: `READY=True`, `BOOT_MS=142`, `vk=False gl=False ow=False`, `SHUT_RESP={"type":"ack"}`, `SHUTDOWN_EXITED_3S=True`, `SHUT_MS=76`, `EXIT_CODE=0`
  - `STARTUP_ERR_LOG_EXISTS=False`, `TMP_CLEANED=True`, `TODAY_TEMP_VELA=0`
- Audits: `LOCALE_EN=273 LOCALE_VI=273 ONLY_EN=0 ONLY_VI=0 BANG_EN=0 BANG_VI=0 PH_MISMATCH=0`, `PROD_UNWRAP_EXPECT_COUNT=0`, `UNSAFE_OUTSIDE_WIN=1` (string literal `crates/vela-core/src/error.rs:37`).
- Bảo toàn môi trường: `dist\Vela.exe`, `test\Vela.exe`, `Desktop\vela-portable`, `docs/QA_BUG_LOG.md`, `FC ONLINE` và `Vela.exe` PID `2404` giữ nguyên. Chưa commit/push git.

## Vòng 4/6 — Audit & Fix v1.1 C3 Audio (MF + WASAPI, Auto-Mute) & Video/Shader/ReloadConfig Regression

> Ghi chú xác nhận Vòng 3/6: tổng test giữ ở `251` vì các case kiểm thử Win+L, hotkey, startup quote và tray EN/VI được bổ sung vào 4 hàm `#[test]` sẵn có (`parses_formats_and_validates_hotkeys`, `lock_pause_state_preserves_manual_pause_across_unlock`, `qa_r2_bug_016_...`, `builds_localized_en_and_vi_tray_menu_labels`). Từ Vòng 4/6 tách thành các hàm `#[test]` riêng (`251 -> 254`).

### Danh sách Bug phát hiện & Xử lý (Vòng 4/6)

| Bug ID | Mức độ | File:Line | Kịch bản tái hiện | Nguyên nhân gốc | Trạng thái |
| --- | --- | --- | --- | --- | --- |
| `V11-BUG-012` | **P1** | `crates/vela-engine/src/platform/windows/audio.rs:474-508` | Video có audio chạy tới cuối file (`MF_SOURCE_READERF_ENDOFSTREAM`) để lặp lại | `read_next_pcm_chunk` truyền `PROPVARIANT::default()` (`VT_EMPTY`) vào `IMFSourceReader::SetCurrentPosition(&GUID::zeroed(), &zero)` thay vì `VT_I8 = 0` như yêu cầu của Media Foundation (và như `d3d11_mf.rs:1079-1085`), khiến seek lỗi `E_INVALIDARG` bị nuốt và luồng audio lặp EOF mỗi 15ms | **FIXED** (khởi tạo `vt = VT_I8; hVal = 0`, log cảnh báo và thoát vòng nếu seek thất bại) |
| `V11-BUG-013` | **P1** | `crates/vela-engine/src/platform/windows/audio.rs:31-45,597-670` | Rút tai nghe / đổi thiết bị phát mặc định (`AUDCLNT_E_DEVICE_INVALIDATED`) hoặc gặp metadata PCM bất thường | `open_wasapi` thất bại tạm thời khi chuyển thiết bị làm `step()` trả `false` và giết hẳn luồng audio; `open_audio_reader` thiếu trần hợp lệ cho `channels`/`sample_rate`; `thread::sleep(100-150ms)` làm `stop()` chờ lâu; `other_audio_active` không dọn `pending` cũ | **FIXED** (thêm `decide_wasapi_open_retry` backoff `400..=2000ms` tối đa `5` lần; thêm `is_valid_pcm_format` `1..=16` kênh, `8k..=384k` Hz; thêm `sleep_interruptible` lát 20ms; dọn `pending` khi `other_audio_active` + tách `ensure_wasapi`) |
| `V11-BUG-014` | **P2** | `crates/vela-engine/src/platform/windows/audio.rs:18-28,510-530` | Phát video audio 5.1 (6 kênh 16-bit, `frame_bytes = 12`) khi bộ đệm `pending` gần đầy | `MAX_PENDING_AUDIO_BYTES = 262_144` không chia hết cho `12` (`262_144 % 12 = 4`), có thể cắt lẻ frame PCM gây lệch kênh | **FIXED** (thêm `aligned_pending_take_len` cắt xuống bội số nguyên của `frame_bytes` + unit test riêng) |
| `V11-BUG-015` | **P2** | `crates/vela-engine/src/media/video.rs:713-721` | `child.stdout.take()` trả `None` ngay sau khi spawn `ffmpeg.exe` | Nhánh lỗi trả sớm làm rơi `Child` mà chưa gọi `kill()`/`wait()` | **FIXED** (gọi `child.kill()` + `child.wait()` trước khi trả lỗi) |

### Hạng mục Audit đã xác minh ổn (Vòng 4/6)
- `audio.rs` COM/MF & vòng đời: `CoInitializeEx` xử lý `RPC_E_CHANGED_MODE` an toàn (`com_ok = false`, không gọi `CoUninitialize()` sai cặp); video không có audio track thoát yên lặng ở `open_audio_reader`; khi `muted`, `vol = 0`, `paused`, `Win+L`, `fullscreen`, hoặc `speed != 1.0`, `base_should_play()` trả `false` và ngủ `100ms` (không poll COM `detect_other_audio_playing`); khi về `speed = 1.0` (và không tự mute) tự phát lại.
- Auto-Mute & UI sync: `detect_other_audio_playing` bỏ qua PID `0` và `own_pid`; `daemon.rs` đồng bộ `SetMuted`/`SetMasterVolume`/`ToggleMute`/`ApplyConfig`/`UpdatePlaybackParams` và `is_fullscreen_active()`; `locales/{en,vi}.toml` (`library.volume_unavailable`) ghi chú trung thực `WebM/MKV ffmpeg-pipe` chưa bật audio ở v1.1.
- Hồi quy Video/Shader/ReloadConfig: `d3d11_mf.rs` giữ nguyên `SetMaximumFrameLatency(1)`, `gpu-copy-nv12`, `direct_srv_cache`, `keep_last_frame_release_sample`, `VT_I8 = 0`; `post_renderer.rs` giữ `push_error_scope` quanh `create_render_pipeline` + compile check; `FfmpegPipeDecoder` `kill_child()` + `Drop` thu hồi sạch `ffmpeg.exe` khi đổi `video_backend`/wallpaper/tắt.

### Unit test mới (3 hàm `#[test]` riêng)
- `platform::windows::audio::tests::v11_r4_audio_wasapi_retry_backoff_and_format_guards`
- `platform::windows::audio::tests::v11_r4_audio_pending_buffer_aligns_surround_pcm_frames`
- `platform::windows::audio::tests::v11_r4_audio_speed_resume_and_muted_guard_join_fast`

### Kết quả Verify Vòng 4/6
- `cargo fmt --check`: `PASS` (`FMT_EXIT=0`)
- `cargo clippy --workspace --all-targets -- -D warnings`: `PASS` (`CLIPPY_EXIT=0`, `3.26s`)
- `cargo test --workspace --no-fail-fast --quiet`: `PASS` (`TEST_EXIT=0`, `254 passed / 0 failed / 1 ignored`: `vela-core 135/0/1`, `vela-engine 89/0/0`, `vela-ui 30/0/0`)
- `cargo build --release --workspace`: `PASS` (`RELEASE_EXIT=0`, `64.84s`; tổng `92.46s`)
- Isolated `%TEMP%` daemon check (`muted = true`, `master_volume = 0.0`, không phát loa thật): `READY=True`, `BOOT_MS=1252`, `vk=False gl=False ow=False`, `SHUT_RESP={"type":"ack"}`, `SHUTDOWN_EXITED_3S=True`, `SHUT_MS=114`, `EXIT_CODE=0`, `TMP_CLEANED=True`.
- Headless synthetic H.264+AAC clip (`dist\tools\ffmpeg\bin\ffmpeg.exe` tạo tạm 0.6s 320x180 trong `%TEMP%`, không phát loa): `SYNTH_EXIT=0`, `SIZE=8599`, `target\release\vela-engine.exe --probe-mf` `PROBE_MF_EXIT=0`, `MF_TMP_CLEANED=True`.
- Audits: `LOCALE_EN=273 LOCALE_VI=273 ONLY_EN=0 ONLY_VI=0 BANG_EN=0 BANG_VI=0 PH_MISMATCH=0`, `PROD_UNWRAP_EXPECT_COUNT=0` (`audio.rs`, `video.rs`), `UNSAFE_OUTSIDE_WIN=1` (string literal `crates/vela-core/src/error.rs:37`), `TODAY_TEMP_VELA=0`, hàm đã sửa trong `audio.rs` `<= 74` dòng (`step`: 74 dòng, `read_next_pcm_chunk`: 70 dòng).
- Bảo toàn môi trường: `dist\Vela.exe`, `test\Vela.exe`, `Desktop\vela-portable`, `docs/QA_BUG_LOG.md`, `FC ONLINE` và `Vela.exe` PID `2404` giữ nguyên. Chưa commit/push git.

## Vòng 5/6 — Adversarial QA, Follow-ups Vòng 2/6 & Hồi quy Hiệu năng/DLL sau v1.1

### Danh sách Bug phát hiện & Xử lý (Vòng 5/6)

| Bug ID | Mức độ | File:Line | Kịch bản tái hiện | Nguyên nhân gốc | Trạng thái |
| --- | --- | --- | --- | --- | --- |
| `V11-BUG-016` | **P2** | `crates/vela-ui/src/state.rs:1432-1439` | Gọi `start_optimize_copy()` khi `optimize_running` đã reset nhưng worker `ffmpeg` cũ chưa thoát hẳn (`optimize_worker_active == true`) | `start_optimize_copy` chỉ kiểm `self.optimize_running`, thiếu kiểm tra `optimize_worker_active` như `addon`/`boost` | **FIXED** (kiểm đồng thời `self.optimize_running \|\| worker_busy` + unit test riêng) |
| `V11-BUG-017` | **P1** | `crates/vela-core/src/library.rs:191-198` | Trạng thái bộ nhớ chứa `NaN`/`Infinity` trên các trường số (`volume`, `speed`, `brightness`, `contrast`, `saturation`, `sharpness`) rồi gọi `LibraryIndex::save` | `LibraryIndex::save` serialize trực tiếp `self` mà không chạy `sanitize_entry_fields`, khiến `serde_json` ghi `null` vào trường `f32` và làm hỏng `library.json` vĩnh viễn ở lần mở sau | **FIXED** (clone và gọi `sanitize_entry_fields` cho từng entry trước khi serialize + unit test riêng) |

### Follow-ups Vòng 2/6 & Kiểm chứng Đối kháng
- Double-click guard `Create optimized copy`: UI khóa nút khi `!ffmpeg_ready || state.optimize_running`, state khóa thêm theo `optimize_worker_active`.
- HTTP `403`/`429`/`404`/`Timeout` & JSON hỏng ở `update_repo`: đã xác minh bằng test độc lập `v11_r5_http_rate_limit_timeout_and_corrupt_release_json` (`403`/`429` báo rate limit rõ ràng, `404` báo không tìm thấy repo/release, `Timeout` báo network error, JSON rỗng/cắt/thiếu `tag_name`/`http://` đều trả `Err`).
- Thư mục cha chứa `%` + tiếng Việt + khoảng trắng + `[2026]` + `&` + `'`: kiểm thật với `dist\tools\ffmpeg\bin\ffmpeg.exe` trên `Hình nền %100% [2026] & 'test'\bình minh %04d & 100% 'clip'.mp4` -> `GEN_EXIT=0`, `OPT_EXIT=0`, `OUT_SIZE=1674`, `PCT_TMP_CLEANED=True`; kiểm import/sanitize/save/load trong unit test đều pass.
- `audio_guard` sau 5 lần retry WASAPI: thêm `AudioPlaybackGuard::is_finished()` (`audio.rs:248-251`) và tự khởi động lại trong `DaemonApp::apply_reloaded_config` (`daemon.rs:801-816`) khi `VideoMf` đang chạy và không có `pending_reactivate_source`.

### Unit test độc lập mới (3 hàm `#[test]` riêng)
- `crates/vela-core/src/library.rs`: `v11_r5_save_sanitizes_nan_inf_and_handles_percent_vn_parent_dir`
- `crates/vela-core/src/addons.rs`: `v11_r5_http_rate_limit_timeout_and_corrupt_release_json`
- `crates/vela-ui/src/state.rs`: `v11_r5_optimize_blocks_overlap_while_worker_active`

### Stress test 5 chu kỳ & Đo hồi quy Hiệu năng/DLL sau v1.1 (cô lập `%TEMP%`, `muted=true`, `master_volume=0.0`)
- Idle perf (so với mốc R2-R4 `~11.6-12.4MB WS / ~57MB Priv / Th=6`): `WS_MB=12.7`, `PRIV_MB=57.1`, `HANDLES=228`, `THREADS=6`, `CPU_2S_MS=0`, `vk=False gl=False ow=False`.
- 5 chu kỳ restart (seed `crash_state.json = "{corrupt-json"` trước chu kỳ 1; mỗi chu kỳ gửi `ping`, `apply_config`, `set_muted(true)`, `set_master_volume(0.0)`, `toggle_mute`, `set_muted(true)`, `get_state`, `shutdown`):
  - `CYCLE_1`: `BOOT_MS=1313`, `SHUT_MS=93`, `EXITED_3S=True`, `EXIT_CODE=0`, `vk=gl=ow=False`, `IPC_OK=True`
  - `CYCLE_2`: `BOOT_MS=127`, `SHUT_MS=94`, `EXITED_3S=True`, `EXIT_CODE=0`, `vk=gl=ow=False`, `IPC_OK=True`
  - `CYCLE_3`: `BOOT_MS=132`, `SHUT_MS=82`, `EXITED_3S=True`, `EXIT_CODE=0`, `vk=gl=ow=False`, `IPC_OK=True`
  - `CYCLE_4`: `BOOT_MS=116`, `SHUT_MS=83`, `EXITED_3S=True`, `EXIT_CODE=0`, `vk=gl=ow=False`, `IPC_OK=True`
  - `CYCLE_5`: `BOOT_MS=100`, `SHUT_MS=81`, `EXITED_3S=True`, `EXIT_CODE=0`, `vk=gl=ow=False`, `IPC_OK=True`
  - `STARTUP_ERR_LOG_EXISTS=False`
- Synthetic 4K60 H.264 `--probe-mf` (`0.25 MB`, so với mốc R4 `~154.7MB WS / ~358.1MB Priv / Th=72`): `EXIT_CODE=0`, `SAMPLES=10`, `PEAK_WS_MB=132.9`, `PEAK_PRIV_MB=283.9`, `PEAK_THREADS=72`, `vk=False gl=False ow=False` (không hồi quy).

### Kết quả Verify Vòng 5/6
- `cargo fmt --check`: `PASS` (`FMT_EXIT=0`)
- `cargo clippy --workspace --all-targets -- -D warnings`: `PASS` (`CLIPPY_EXIT=0`, `4.52s`)
- `cargo test --workspace --no-fail-fast --quiet`: `PASS` (`TEST_EXIT=0`, `257 passed / 0 failed / 1 ignored`: `vela-core 137/0/1`, `vela-engine 89/0/0`, `vela-ui 31/0/0`)
- `cargo build --release --workspace`: `PASS` (`RELEASE_EXIT=0`, `96.42s`; tổng `147.26s`)
- Audits: `LOCALE_EN=273 LOCALE_VI=273 ONLY_EN=0 ONLY_VI=0 BANG_EN=0 BANG_VI=0 PH_MISMATCH=0`, `PROD_UNWRAP_EXPECT_COUNT=0`, `UNSAFE_OUTSIDE_WIN=1` (`crates/vela-core/src/error.rs:37`), `TMP_CLEANED=True`, `TODAY_TEMP_VELA=0`.
- Bảo toàn môi trường: `dist\Vela.exe`, `test\Vela.exe`, `Desktop\vela-portable`, `docs/QA_BUG_LOG.md`, `FC ONLINE` và `Vela.exe` PID `2404` giữ nguyên. Chưa commit/push git.

## Vòng 6/6 — Final Sign-off, Single-File Dry-Run & Chốt tài liệu

### Bảng tổng hợp toàn bộ bug `V11-BUG-001..017` (18 mã tính cả `004a`/`004b`, `0` còn mở)

| Bug ID | Vòng | Mức độ | Khu vực | Trạng thái |
| --- | ---: | --- | --- | --- |
| `V11-BUG-001` | 1 | **P0** | `daemon.rs`, `ipc_client.rs`, `state.rs` (`renderer="vulkan"` block 3.18s > 2s timeout) | **FIXED** (`727ms` DXGI-light + timeout `8s`) |
| `V11-BUG-002` | 1 | **P0** | `app.rs`, `state.rs` (ẩn lỗi dưới `ScrollArea`, thiếu dòng lỗi ở sidebar) | **FIXED** (`engine_error` + fixed status bar) |
| `V11-BUG-003` | 1 | **P1** | `ipc_client.rs`, `lib.rs` (nuốt lỗi thoát sớm daemon dưới `WINDOWS_GUI(2)`) | **FIXED** (`try_wait()` + `engine_startup_error.log`) |
| `V11-BUG-004a` | 1 | **P1** | `daemon.rs` (mutex giữ khi pipe chết vẫn trả `Ok(())`) | **FIXED** (`decide_mutex_conflict_result`) |
| `V11-BUG-004b` | 3 | **P1** | `daemon.rs` (`winit-0.30.13` ngủ vô hạn sau `event_loop.exit()` ở `ControlFlow::Wait`) | **FIXED** (`ControlFlow::Poll` + pipe nudge; thoát `74–114ms`) |
| `V11-BUG-005` | 2 | **P1** | `addons.rs` (`update_repo` slug, prerelease SemVer, HTTP `404`) | **FIXED** |
| `V11-BUG-006` | 2 | **P1** | `playlist.rs`, `pages/playlists.rs`, `state.rs` (dangling `entry_id`, zombie `DISPLAY1 -> -`) | **FIXED** |
| `V11-BUG-007` | 2 | **P1** | `boost.rs`, `state.rs` (`Optimize copy` chặn `child.wait()`, thiếu dọn `.part.mp4`, `%` và stem dài) | **FIXED** |
| `V11-BUG-008` | 2 | **P2** | `pages/inspector.rs`, `state.rs` (slider phím mũi tên, batch import bỏ sót thumbnail) | **FIXED** |
| `V11-BUG-009` | 3 | **P1** | `tray.rs` (race `SystemTrayGuard::drop` trước khi lưu `TRAY_HWND`) | **FIXED** (`TRAY_STOP_REQUESTED`) |
| `V11-BUG-010` | 3 | **P2** | `hotkeys.rs`, `tray.rs`, `state.rs` (cho phép trùng tổ hợp phím giữa 2 hành động) | **FIXED** (`DuplicateBinding` + lọc trùng) |
| `V11-BUG-011` | 3 | **P2** | `daemon.rs` (`WM_DISPLAYCHANGE` bỏ sót khi không có wallpaper, `about_to_wait` 108 dòng) | **FIXED** (`refresh_monitors_if_display_changed` + `next_poll_wait`) |
| `V11-BUG-012` | 4 | **P1** | `audio.rs` (`PROPVARIANT::default()` `VT_EMPTY` khiến seek EOF lỗi `E_INVALIDARG`) | **FIXED** (`VT_I8 = 0`) |
| `V11-BUG-013` | 4 | **P1** | `audio.rs` (rút/đổi thiết bị giết luồng audio, thiếu bounds PCM, sleep 150ms, sót `pending`) | **FIXED** (`decide_wasapi_open_retry`, `is_valid_pcm_format`, `sleep_interruptible`) |
| `V11-BUG-014` | 4 | **P2** | `audio.rs` (`MAX_PENDING_AUDIO_BYTES` cắt lẻ frame PCM 5.1 12-byte) | **FIXED** (`aligned_pending_take_len`) |
| `V11-BUG-015` | 4 | **P2** | `video.rs` (thiếu `kill`/`wait` nếu `child.stdout.take()` trả `None`) | **FIXED** |
| `V11-BUG-016` | 5 | **P2** | `state.rs` (`start_optimize_copy` thiếu kiểm `optimize_worker_active`) | **FIXED** |
| `V11-BUG-017` | 5 | **P1** | `library.rs` (`LibraryIndex::save` chưa sanitize `NaN`/`Infinity` -> JSON `null`) | **FIXED** |

Tổng hợp mức độ: **`2 P0`, `10 P1` (gồm `004a` & `004b`), `6 P2` — tất cả `FIXED` (`0` mở).**

### Kiểm tra fuzz còn lại & Dry-run `single-file-portable` (`%TEMP%`)
- Độ phủ fuzz đã kiểm chứng trong các suite sẵn có (`qa_round10_config_chaos.rs`, `qa_round3_library_security.rs`, `qa_round2_media_paths.rs`, `post_renderer.rs::qa_round4_tests`, `library.rs::v11_r5_save_sanitizes_nan_inf_and_handles_percent_vn_parent_dir`): `config.toml`/`library.json`/`playlists.json`/`.vela` manifest rỗng, 0-byte, nhị phân/UTF-8 hỏng, cắt cụt, zip-slip, `.wgsl` rỗng/thiếu entrypoint, `NaN`/`Infinity`/`max_fps=0`/`occlusion_fps=0` — không panic, không chia 0.
- Ghi chú phép đo 4K60 & `--probe-mf`:
  - Clip 4K60 tổng hợp ở Vòng 5 (`0.25 MB`, `Peak WS=132.9 MB`, `Peak Priv=283.9 MB`, `Th=72`, `vk=gl=ow=False`) nhẹ hơn clip `testsrc2` ở R4 (`11.18 MB`, `154.7 MB WS`, `358.1 MB Priv`, `Th=72`), nên chỉ xác nhận không nạp lại DLL thừa chứ chưa thay thế benchmark video nặng thực tế.
  - Dưới `WINDOWS_GUI(2)`, `--probe-mf` ẩn stdout chuyển hướng nên kết quả kiểm chứng headless dựa trên `EXIT_CODE=0` và lấy mẫu `Get-Process` (`WorkingSet64`/`PrivateMemorySize64`/`Threads`/`Modules`).
- Dry-run `.\scripts\package-portable.ps1 -SingleFile -SingleFileOutDir %TEMP%\vela_r6_sf_*`:
  - `Vela.exe` tạm: **`20,153,856 bytes`**, `2026-12-23 15:46:09`, PE subsystem `WINDOWS_GUI(2)`, `I18N_INCLUDE_STR=2` (`273/273` key EN/VI nhúng sẵn).
  - `SF_TEST_AUTO`: `READY=True`, `BOOT_MS=1227`, `vk=False gl=False ow=False`, `SHUT_RESP={"type":"ack"}`, `SHUTDOWN_EXITED_3S=True`, `SHUT_MS=100`, `EXIT_CODE=0`.
  - `SF_TEST_VULKAN`: `READY=True`, `BOOT_MS=119`, `vk=False gl=False ow=False`, `SHUT_RESP={"type":"ack"}`, `SHUTDOWN_EXITED_3S=True`, `SHUT_MS=74`, `EXIT_CODE=0`.
  - `SF_STARTUP_ERR_LOG_EXISTS=False`, `TMP_CLEANED=True`, `TODAY_TEMP_VELA=0`.

### Audit vệ sinh cuối & Bảo toàn môi trường
- `target\release\vela-engine.exe`: `8,108,032 bytes`, `2026-12-23 15:41:58`, `SUBSYSTEM=2`, mới hơn file `src\` mới nhất (`library.rs`, `2026-12-23 15:39:51`).
- `target\release\vela-ui.exe` (standard trước dry-run: `14,738,944 bytes`, `2026-12-23 15:42:21`, `SUBSYSTEM=2`; sau dry-run `--features single-file-portable`: `20,153,856 bytes`, `2026-12-23 15:46:09`, `SUBSYSTEM=2`).
- `AUDIT20_PROD_UNWRAP_EXPECT=0`, `UNSAFE_OUTSIDE_WIN=1` (string literal tại `crates/vela-core/src/error.rs:37`), `OVER_80_COUNT=0` (mọi hàm đã sửa `<= 74` dòng), `LOCALE_EN=273 LOCALE_VI=273 ONLY_EN=0 ONLY_VI=0 BANG_EN=0 BANG_VI=0 PH_MISMATCH=0 I18N_INCLUDE_STR=2`.
- `cargo fmt --check`: `PASS` (`FMT_EXIT=0`), `cargo clippy --workspace --all-targets -- -D warnings`: `PASS` (`CLIPPY_EXIT=0`, `1.48s`), `cargo test --workspace --no-fail-fast --quiet`: `PASS` (`TEST_EXIT=0`, `257 passed / 0 failed / 1 ignored`).
- Giữ nguyên tuyệt đối: `dist\Vela.exe` (`19,913,216 B`, `dist\config.toml` đang có `renderer = "vulkan"`), `test\Vela.exe` (`20,127,744 B`), `Desktop\vela-portable`, `docs/QA_BUG_LOG.md` (`65,744 B`), `FC ONLINE`, và `Vela.exe` PID `2404`. Chưa commit/push git.
- Lệnh cập nhật bản `dist\` sau khi người dùng thoát `Vela.exe`: `.\scripts\package-portable.ps1 -SingleFile -SingleFileOutDir dist`.
