# Lộ trình & Theo dõi công việc — Vela

Quy ước trạng thái: `[ ]` chưa làm, `[~]` đang làm / chờ kiểm tra thủ công, `[x]` hoàn tất.
Các task có nhãn `[MANUAL CHECK]` cần người dùng xác nhận trực tiếp trên desktop Windows trước khi đánh dấu `[x]`.

## Phase 0 — Khởi tạo Workspace & Hardware Probe

| Trạng thái | ID | Nội dung | Tiêu chí xong (Done When) | Lệnh kiểm tra |
| --- | --- | --- | --- | --- |
| [x] | V0-01 | Khởi tạo Cargo workspace (`vela-core`, `vela-engine`, `vela-ui`), cấu hình `rustfmt`/clippy và `tracing`. | Workspace biên dịch sạch, 3 crate liên kết đúng dependency hướng vào `vela-core`. | `cargo fmt --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace` |
| [x] | V0-02 | Schema & load/save `config.toml` + `portable_mode` (`portable.flag`) + atomic write. | Đọc/ghi đầy đủ các section trong `docs/SPEC.md`, file thiếu trường fallback mặc định, có unit test round-trip và file hỏng. | `cargo test -p vela-core config` |
| [x] | V0-03 | `HardwareProbe` (`wgpu::enumerate_adapters` + Win32 `GetSystemPowerStatus`), logic chấm điểm (desktop dGPU / laptop iGPU), cache `(vendor_id, device_id, driver_info)`, xác minh backend thực tế của phiên bản `wgpu` đã chọn. | Probe trả về backend hợp lệ (không giả định DX11 native), hit cache khi không đổi GPU/driver, có unit test chấm điểm desktop/laptop. | `cargo test -p vela-core probe tier` |
| [x] | V0-04 | Parser/validator gói `.vela` (`manifest.toml`, chống path traversal, giới hạn kích thước) + i18n loader (`locales/en.toml`, `locales/vi.toml`). | Chặn zip-slip, báo lỗi thiếu `entry`/field, fallback key về `en.toml`; có đủ unit test edge-case. | `cargo test -p vela-core package i18n` |

## Phase 1 — Desktop Attachment POC

| Trạng thái | ID | Nội dung | Tiêu chí xong (Done When) | Lệnh kiểm tra |
| --- | --- | --- | --- | --- |
| [x] | V1-01 | Trait `DesktopBackend` + Win32 `WorkerW` (`Progman` `0x052C`, nhánh Win 10 & Win 11 `24H2+`, RAII handle, `Per-Monitor DPI Aware v2`). `[MANUAL CHECK]` | Gắn được cửa sổ con đúng sau `SHELLDLL_DefView`, không rò handle, icon desktop vẫn click bình thường. | `cargo clippy --workspace --all-targets -- -D warnings && cargo build -p vela-engine` |
| [x] | V1-02 | Cửa sổ `winit` + swapchain `wgpu` độc lập theo monitor, chạy 1 WGSL shader mẫu trên nền desktop. `[MANUAL CHECK]` | Shader hiển thị phía sau icon, không che taskbar, tương tác desktop bình thường. | `cargo build -p vela-engine` + kiểm tra trực quan |
| [~] | V1-03 | Bắt thông điệp `TaskbarCreated` tự gắn lại khi restart `explorer.exe` + kiểm thử 2 màn hình lệch Hz/DPI (hoặc giả lập cấu hình). `[MANUAL CHECK]` | Kill/restart `explorer.exe` xong wallpaper tự hiện lại đúng vị trí; màn phụ 60Hz không kéo tụt màn chính. | `cargo build -p vela-engine` + restart `explorer.exe` |

## Phase 2 — Media & Shader Pipeline

| Trạng thái | ID | Nội dung | Tiêu chí xong (Done When) | Lệnh kiểm tra |
| --- | --- | --- | --- | --- |
| [x] | V2-01 | Nạp ảnh tĩnh & ảnh động (`PNG/JPG/GIF/WebP`) qua `wgpu` texture + fit mode (`fill`/`fit`/`stretch`/`center`). | Cả 4 fit mode căn tỉ lệ đúng, ảnh động lặp đều không tăng RAM dần. | `cargo test -p vela-engine media::image` |
| [~] | V2-02 | Tích hợp `ffmpeg-next` trên thread decode riêng, ưu tiên `D3D11VA` fallback CPU; ghi rõ hướng dẫn dev libs/DLL trong docs. | Video test giải mã được bằng `D3D11VA` và vẫn chạy khi ép fallback CPU; ring buffer giới hạn bộ nhớ ổn định. | `cargo build -p vela-engine && cargo test -p vela-engine media::video` |
| [~] | V2-03 | Lặp video ổn định + WGSL pass (`Brightness`/`Contrast`/`Saturation`, blur/dim, crossfade) + tốc độ `0.5x-2.0x`. `[MANUAL CHECK]` | Chuyển cảnh crossfade không nháy đen, chỉnh màu và tốc độ có hiệu lực ngay. | `cargo build -p vela-engine` + kiểm tra trực quan |
| [~] | V2-04 | Audio playback + volume riêng theo wallpaper + `auto_mute_fullscreen` & `auto_mute_other_audio`. `[MANUAL CHECK]` | Tắt tiếng nhanh qua IPC/tray hoạt động; mở app fullscreen có âm thanh thì wallpaper tự mute. | `cargo build -p vela-engine` + kiểm tra trực quan |

## Phase 3 — Daemon, IPC & Resource Guard

| Trạng thái | ID | Nội dung | Tiêu chí xong (Done When) | Lệnh kiểm tra |
| --- | --- | --- | --- | --- |
| [x] | V3-01 | IPC Named Pipe (`\\.\pipe\vela-engine`) giữa `vela-engine` và `vela-ui` + unit test giao thức command/state. | Serialize/deserialize command & state ổn định, xử lý client ngắt kết nối đột ngột không crash daemon. | `cargo test --workspace ipc` |
| [~] | V3-02 | Adaptive FPS (desktop max Hz / occluded 30fps / fullscreen pause), Auto-Tiering (Soft/Deep Pause), process blacklist, battery/Battery Saver pause (chỉ public Win32 API). `[MANUAL CHECK]` | Mở game fullscreen/app trong blacklist thì dừng render (~0% CPU/GPU); đóng lại tự tiếp tục. | `cargo test -p vela-engine guard` + kiểm tra trực quan |
| [~] | V3-03 | Crash Guard (2 crash / 10s -> hạ bậc backend -> Safe Mode khôi phục nền Windows gốc) + đồng bộ 1 frame làm ảnh nền tĩnh Windows. | Mô phỏng crash lặp lại kích hoạt đúng hạ bậc và Safe Mode; lệnh sync frame cập nhật được wallpaper Windows. | `cargo test -p vela-engine crash_guard` |
| [~] | V3-04 | System Tray (`Pause/Resume`, `Next`, `Mute`, `Open UI`, `Restore Windows Wallpaper`, `Quit`) + Global hotkeys + Start with Windows. `[MANUAL CHECK]` | Mọi mục menu tray phản hồi đúng, hotkey tắt/đổi được, thoát sạch không kẹt icon ma ở taskbar. | `cargo build -p vela-engine` + kiểm tra trực quan |

## Phase 4 — `vela-ui`, Library, Boost FPS & Bảo trì

| Trạng thái | ID | Nội dung | Tiêu chí xong (Done When) | Lệnh kiểm tra |
| --- | --- | --- | --- | --- |
| [~] | V4-01 | Khung `egui` theo `docs/DESIGN.md` & `docs/COPY_STYLE.md` (Dark/Light, sidebar `200px`, theme riêng không mặc định ImGui). `[MANUAL CHECK]` | Bố cục 3 vùng gọn gàng, đúng bảng màu/spacing/radius, đóng UI giải phóng hoàn toàn tiến trình. | `cargo build -p vela-ui` + kiểm tra trực quan |
| [x] | V4-02 | Trang `Library` (kéo-thả, thumbnail, tìm kiếm/tag/favorites, trạng thái `missing`, import/export `.vela`) + `Inspector` phải `280px`. | Import file lẻ và `.vela` hoạt động, xóa file gốc chỉ báo `missing` không crash UI. | `cargo test --workspace library package` |
| [x] | V4-03 | Trang `Playlists` (chu kỳ, shuffle, lịch sáng/tối, gán theo monitor) và các trang `Displays`/`Performance`/`Graphics`/`Audio`. | Mọi tùy chọn ghi xuống `config.toml` qua IPC và áp dụng đúng trên daemon. | `cargo test --workspace playlist config` |
| [~] | V4-04 | `Addons & Cache` (tải on-demand `ffmpeg` + `rife-ncnn-vulkan` + `SHA-256`) + Boost FPS (scene detection, HW encode fallback, disk check, cancel, khóa `4K 240fps` trên iGPU yếu) + LRU cache cleanup. `[MANUAL CHECK]` | Tải/gỡ addon verify checksum đúng, hủy Boost giữa chừng không để rác khóa luồng, LRU dọn đúng ngưỡng MB. | `cargo test -p vela-engine boost` + kiểm tra trực quan |
| [x] | V4-05 | Trang `About / Diagnostics` (xóa cache, khôi phục nền gốc, xuất System Report ẩn danh `<USER>\`, check update GitHub Releases tùy chọn). | System Report không lộ tên user Windows, check update chỉ chạy khi người dùng bật/bấm. | `cargo test -p vela-core report` |
| [~] | V4-06 | Smoke test bản portable sạch (không cần cài Rust/`vcpkg` trên máy đích) và rà soát toàn bộ chuỗi hiển thị theo `docs/COPY_STYLE.md`. `[MANUAL CHECK]` | Chạy được trên thư mục sạch kèm DLL đóng gói; không còn chuỗi hardcode hay từ cấm trong UI/locales. | `cargo build --release --workspace` + kiểm tra trực quan |
