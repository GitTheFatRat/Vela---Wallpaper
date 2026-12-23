# Kiến trúc — Vela

## Tổng quan 3 crate

```text
+-------------------+        Named Pipe         +----------------------+
|      vela-ui      |  (\\.\pipe\vela-engine)   |     vela-engine      |
|   egui + wgpu     | <-----------------------> |   background daemon  |
| (chỉ chạy khi mở) |   JSON command / state    |  tray + render loop  |
+---------+---------+                           +----------+-----------+
          |                                                |
          |                 dùng chung                     |
          +--------------------+   +-----------------------+
                               v   v
                        +-----------------+
                        |    vela-core    |
                        | config, probe,  |
                        | tier, .vela,    |
                        | library, ipc,   |
                        | i18n            |
                        +-----------------+
```

- **`vela-core` (library):** định nghĩa schema `config.toml`, logic `HardwareProbe`, chấm điểm Auto-Tiering, parser/validator gói `.vela`, chỉ mục thư viện và playlist, giao thức IPC, bộ nạp ngôn ngữ `i18n`. Không chứa code cửa sổ hay Win32 UI.
- **`vela-engine` (daemon nền):** định nghĩa trait `DesktopBackend`, hiện thực Win32 `WorkerW`, vòng lặp render `wgpu`, swapchain độc lập cho từng màn hình, thread giải mã video, Adaptive FPS, Resource Guard, System Tray và Safe Mode.
- **`vela-ui` (control panel):** ứng dụng `egui` chạy độc lập theo nhu cầu. Khi mở sẽ kết nối Named Pipe `\\.\pipe\vela-engine` để đọc trạng thái và gửi lệnh; khi người dùng đóng cửa sổ, tiến trình thoát hẳn và giải phóng RAM giao diện.

## Cây thư mục mục tiêu (v1)

```text
vela/
├── Cargo.toml
├── README.md
├── CONTEXT.md
├── TASKS.md
├── docs/
│   ├── ARCHITECTURE.md
│   ├── SPEC.md
│   ├── CODING_RULES.md
│   ├── DESIGN.md
│   ├── COPY_STYLE.md
│   └── AGENT_WORKFLOW.md
├── locales/
│   ├── en.toml
│   └── vi.toml
└── crates/
    ├── vela-core/
    │   └── src/
    │       ├── lib.rs
    │       ├── config.rs
    │       ├── error.rs
    │       ├── probe.rs
    │       ├── tier.rs
    │       ├── package.rs
    │       ├── library.rs
    │       ├── playlist.rs
    │       ├── ipc.rs
    │       ├── report.rs
    │       └── i18n.rs
    ├── vela-engine/
    │   └── src/
    │       ├── main.rs
    │       ├── backend.rs
    │       ├── platform/
    │       │   └── windows/
    │       │       ├── mod.rs
    │       │       ├── workerw.rs
    │       │       ├── power.rs
    │       │       ├── window_state.rs
    │       │       └── wallpaper.rs
    │       ├── renderer/
    │       │   ├── mod.rs
    │       │   ├── monitor.rs
    │       │   └── passes.rs
    │       ├── media/
    │       │   ├── mod.rs
    │       │   ├── image.rs
    │       │   ├── video.rs
    │       │   └── audio.rs
    │       ├── boost.rs
    │       ├── guard.rs
    │       ├── crash_guard.rs
    │       ├── ipc_server.rs
    │       ├── tray.rs
    │       └── hotkeys.rs
    └── vela-ui/
        └── src/
            ├── main.rs
            ├── theme.rs
            ├── ipc_client.rs
            ├── app.rs
            └── views/
                ├── library.rs
                ├── playlists.rs
                ├── displays.rs
                ├── performance.rs
                ├── graphics.rs
                ├── addons.rs
                └── diagnostics.rs
```

## Gắn cửa sổ lên Desktop Windows (`WorkerW`)

- Gửi thông điệp `0x052C` tới cửa sổ `Progman` để yêu cầu Windows tách lớp nền sau biểu tượng desktop.
- Duyệt cây cửa sổ để tìm `SHELLDLL_DefView` và xác định đúng cửa sổ `WorkerW` đích. Cần xử lý cả hai nhánh cấu trúc:
  - Windows 10 và các bản Windows 11 cũ: `WorkerW` nằm ngang hàng ngay sau cửa sổ chứa `SHELLDLL_DefView`.
  - Windows 11 `24H2+`: hierarchy của `Progman` và `WorkerW` có thay đổi, cần kiểm tra `WorkerW` là con trực tiếp bên trong `Progman` hoặc lớp nền đứng dưới `SHELLDLL_DefView` trước khi gắn cửa sổ con.
- Đăng ký thông điệp `TaskbarCreated` bằng `RegisterWindowMessageW` để tự động gắn lại cửa sổ render khi `explorer.exe` crash hoặc khởi động lại.
- Khai báo `Per-Monitor DPI Aware v2` trong manifest ứng dụng để kích thước và tọa độ vật lý trên các màn hình lệch scale khớp chính xác.
- Tạo một swapchain (`wgpu::Surface`) độc lập cho từng màn hình thay vì kéo chung một cửa sổ phủ toàn desktop. Cách này tránh việc màn hình 60Hz kéo tụt nhịp trình diễn của màn hình 144/240Hz thông qua DWM.

## Pre-flight Hardware Probe & Backend Fallback

1. Khởi tạo `wgpu::Instance` và gọi `enumerate_adapters` để liệt kê adapter khả dụng; đồng thời gọi Win32 `GetSystemPowerStatus` (`BatteryFlag != 128` được coi là thiết bị chạy pin/laptop).
2. Đối chiếu bộ khóa cache `(vendor_id, device_id, driver_info)` trong `config.toml`. Nếu trùng khớp, bỏ qua bước chấm điểm để khởi động nhanh (mục tiêu dưới khoảng 50ms). Khi người dùng đổi GPU hoặc cập nhật driver, hệ thống tự quét lại.
3. Quy tắc ưu tiên chọn GPU:
   - Desktop: ưu tiên `dGPU` (hiệu năng cao).
   - Laptop: ưu tiên `iGPU` (tiết kiệm điện và giữ thời lượng pin) trừ khi người dùng chủ động ép adapter khác.
4. Chuỗi dự phòng backend: `DX12 -> Vulkan -> GL -> DX12 (WARP)`. Không giả định có backend DX11 native trong `wgpu`.
5. **Crash Guard:** đếm số lần thoát bất thường trong cửa sổ 10 giây. Nếu crash 2 lần trong vòng 10 giây:
   - Lần đầu: hạ một bậc backend theo chuỗi dự phòng và ghi lại lý do vào log/config.
   - Khi hết backend khả dụng hoặc tiếp tục crash: kích hoạt **Safe Mode**, dừng render, khôi phục hình nền tĩnh gốc của Windows và hiển thị cảnh báo rõ trong `vela-ui`.

> **Ghi chú thực tế từ `V0-03` (`wgpu 31.0.1` trên RTX 3060 / driver 560.94):** `wgpu` không có backend DX11 native. Adapter `DX12` trả `driver_info = ""` rỗng, trong khi `Vulkan` trả đúng phiên bản driver (`560.94`) và `GL` trả `device_id = 0x0000`, `type = Other`. Khi triển khai cache invalidation nâng cao và truy vấn VRAM thật (DXGI / `GlobalMemoryStatusEx`) ở Phase 3 cần đối chiếu thêm thông tin driver/VRAM ngoài `AdapterInfo`. Ngoài ra, một số overlay bên thứ ba (OBS/Overwolf) ghi cảnh báo Vulkan API `1.2 < 1.3` trong lúc enumerate adapter.
>
> **Lưu ý RTSS / MSI Afterburner (`V1-02`, `QA-BUG-059`):** RivaTuner Statistics Server có thể tự hook vào swapchain của cả `vela-engine.exe` (D3D11/D3D12) lẫn `vela-ui.exe` (wgpu/Vulkan/DX12) và vẽ OSD đè lên wallpaper hoặc cửa sổ cấu hình. Khi phát hành cần hướng dẫn người dùng thêm cả `vela-engine.exe` và `vela-ui.exe` vào RTSS rồi đặt `Application detection level = None`.

## Luồng Video, Shader và Boost FPS

- **Video:** thread giải mã `ffmpeg-next` chạy độc lập với vòng lặp render, ưu tiên `D3D11VA` và fallback CPU khi khởi tạo thất bại. Frame giải mã xong đi qua ring buffer nhỏ (giới hạn số frame giữ sẵn để tránh nghẽn VRAM) rồi upload lên texture của `wgpu`.
  - **Cấu hình build FFmpeg trên Windows (`V2-02`):** hiện adapter `ffmpeg-next` được đặt sau feature tùy chọn `ffmpeg` (tắt mặc định) để workspace vẫn build/test sạch trên máy chưa cài SDK. Để bật build thật: cài LLVM (`LIBCLANG_PATH`), tải bản FFmpeg shared dev libs (BtbN `win64-gpl-shared` hoặc cài qua `vcpkg install ffmpeg`), đặt biến môi trường `FFMPEG_DIR` trỏ tới thư mục chứa `include/` và `lib/`, rồi build với `--features ffmpeg`. Khi phát hành, đóng gói kèm các DLL (`avcodec-*.dll`, `avformat-*.dll`, `avutil-*.dll`, `swscale-*.dll`, `swresample-*.dll`) cạnh `vela-engine.exe`.
  - **Runtime cho người dùng cuối:** người dùng không cần cài `vcpkg`, `LIBCLANG_PATH` hay Rust. `vela-ui` tự phát hiện `ffmpeg.exe` có sẵn trong `addons_dir` hoặc `PATH` hệ thống; nếu bật `auto_setup_addons` và thiếu, chỉ tải runtime binary sau khi xác minh URL + mã `SHA-256` từ manifest chính thức (nếu chưa có manifest xác minh thì báo thẳng trạng thái `missing_manifest`, không dùng hash giả).
- **Shader & xử lý ảnh:** pass WGSL áp dụng chỉnh màu (Brightness, Contrast, Saturation), blur/dim nhẹ khi có cửa sổ đang active, và crossfade khi chuyển wallpaper.
- **Boost FPS:** chạy hoàn toàn ngoài vòng lặp render bằng background subprocess (`ffmpeg` + `rife-ncnn-vulkan`). Giao diện theo dõi tiến độ qua IPC và có thể hủy giữa chừng mà không giật hoặc khóa render loop đang chạy.

## An toàn với phần mềm Anti-Cheat

`vela-engine` chỉ gọi các API công khai của Windows để quan sát trạng thái màn hình và pin (`SHQueryUserNotificationState`, `GetForegroundWindow`, `GetSystemPowerStatus`). Ứng dụng không cài hook hệ thống, không đọc bộ nhớ tiến trình khác và không inject DLL vào game hay ứng dụng bên thứ ba.
