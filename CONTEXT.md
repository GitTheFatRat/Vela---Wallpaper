# Context — Vela

## Lý do tồn tại

Vela giải quyết bài toán chạy hình nền động gọn nhẹ trên Windows để dùng cá nhân và chia sẻ cho nhiều cấu hình máy khác nhau: desktop có GPU rời, laptop 2 GPU (iGPU + dGPU), và máy cũ chỉ có iGPU. Mục tiêu là kiểm soát rõ mức tiêu thụ RAM/VRAM/GPU và tránh nhúng WebView hoặc chạy các dịch vụ nền không cần thiết.

## Các quyết định đã chốt cho v1

- **Tên dự án:** Vela.
- **Ba crate trong workspace:** `vela-core`, `vela-engine`, `vela-ui`.
- **Đuôi gói chia sẻ:** `.vela`.
- **Nền tảng v1:** Windows 10 và Windows 11 (bao gồm nhánh `24H2+`). Thiết kế sẵn trait `DesktopBackend` để mở rộng sang Linux (`Wayland wlr-layer-shell` / `X11`) ở v2.
- **Đồ họa:** `wgpu` với chuỗi dự phòng `DX12 -> Vulkan -> GL -> DX12 WARP`. Lưu ý `wgpu` hiện không có backend DX11 native riêng nên không giả định tồn tại `Backends::DX11`; danh sách backend thực tế sẽ được kiểm chứng lại trên đúng phiên bản `wgpu` được chọn ở Phase 0 (`V0-03`).
- **UI control panel:** `egui` (`eframe` + `wgpu`), áp dụng theme riêng theo `docs/DESIGN.md` để không mang dáng vẻ mặc định kiểu ImGui.
- **Video pipeline:** `ffmpeg-next` + `wgpu`, ưu tiên giải mã phần cứng `D3D11VA` và fallback về CPU khi lỗi hoặc thiếu hỗ trợ. Trên Windows cần chuẩn bị prebuilt FFmpeg shared dev libs (`vcpkg` hoặc BtbN shared build) và đóng gói kèm các DLL cần thiết khi phát hành.
- **Boost FPS (60 -> 120/240fps):** Tiền xử lý (pre-render) ra thư mục cache bằng `rife-ncnn-vulkan` (bật scene detection), sau đó mã hóa bằng chuỗi ưu tiên `hevc_nvenc -> hevc_amf -> hevc_qsv -> libx264`. Công cụ phụ trợ được tải on-demand từ GitHub Releases vào `tools/` khi người dùng bấm chạy lần đầu.

## Ranh giới phạm vi

### Có trong v1
- Video, WGSL shader, ảnh tĩnh (PNG/JPG), GIF và WebP động.
- Đa màn hình lệch tần số quét (Hz) và DPI.
- Adaptive FPS, Auto-Tiering, tạm dừng khi laptop dùng pin/Battery Saver, process blacklist, Safe Mode.
- Thư viện nội bộ, playlist, lịch đổi hình theo khung giờ.
- Chỉnh màu (Brightness/Contrast/Saturation), blur/dim nhẹ khi có cửa sổ active, crossfade.
- Âm thanh cho wallpaper và tự động tắt tiếng (auto-mute).
- Gói `.vela`, chế độ portable, phím tắt toàn cục (global hotkeys), khôi phục hình nền gốc Windows, xóa cache.
- Addon Manager (tải, cập nhật, gỡ công cụ phụ trợ).
- Xuất System Report ẩn danh phục vụ chẩn đoán lỗi.
- Kiểm tra cập nhật tùy chọn qua GitHub Releases.
- Đồng bộ 1 frame đang phát làm hình nền tĩnh của Windows.
- Đa ngôn ngữ EN/VI.

### Để dành cho v2
- Audio Visualizer dùng WASAPI loopback.
- Tương tác chuột và hiệu ứng parallax 2.5D.
- Backend Linux (`Wayland wlr-layer-shell` / `X11`).

### Không làm
- Wallpaper dạng Web/HTML/JS hoặc nhúng WebView (tốn nhiều RAM và mở rộng bề mặt bảo mật).
- Nội suy khung hình AI thời gian thực khi đang phát (gây nóng máy và chiếm dụng GPU liên tục).
- Kho tải đám mây, tài khoản người dùng, hoặc server riêng kiểu Workshop.

## Hiện trạng

Chưa có code Rust hay `Cargo.toml`. Hiện tại mới hoàn thiện bộ tài liệu nền. Bước tiếp theo là Phase 0, task `V0-01` trong `TASKS.md`.
