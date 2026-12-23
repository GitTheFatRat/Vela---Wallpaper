# Checklist kiểm thử thủ công — Vela

Danh sách này gom toàn bộ các mục còn trạng thái `[~]` trong `TASKS.md`, sắp xếp từ nhẹ đến nặng để chạy an toàn sau khi kết thúc phiên chơi game.

## 1. Giao diện `vela-ui` (`V4-01`)
- [ ] Chạy `cargo run -p vela-ui`.
- [ ] Kiểm tra bố cục 3 vùng: sidebar trái `200px`, vùng chính thoáng, inspector phải `280px` chỉ mở khi chọn wallpaper.
- [ ] Chuyển đổi **Dark / Light** và đối chiếu bảng màu, border `1px`, radius `6/8/10px` theo `docs/DESIGN.md` (không gradient, không emoji, không bóng đổ dày).
- [ ] Đóng cửa sổ `vela-ui` và kiểm tra tiến trình thoát sạch trong Task Manager.

## 2. Gắn desktop & khôi phục `explorer.exe` (`V1-03`)
- [ ] Nếu dùng **RTSS / MSI Afterburner**: thêm cả `vela-engine.exe` lẫn `vela-ui.exe` và đặt `Application detection level = None` để tránh OSD đè lên wallpaper hoặc cửa sổ giao diện.
- [ ] Mở sẵn Task Manager -> tìm dòng **Windows Explorer**.
- [ ] Chạy `cargo run -p vela-engine -- --poc-shader --seconds 40`.
- [ ] Chuột phải **Windows Explorer -> Restart** trong lúc shader đang chạy.
- [ ] Xác nhận sau 2–3 giây: shader tự gắn lại phía sau icon desktop, terminal ghi `TaskbarCreated` / `WorkerW invalid` -> `reattach complete`, icon vẫn click bình thường, thoát xong về lại nền cũ.

## 3. Tích hợp FFmpeg thật (`V2-02`)
- [ ] Cài LLVM và đặt biến môi trường `LIBCLANG_PATH`.
- [ ] Tải bản FFmpeg shared dev libs (BtbN `win64-gpl-shared` hoặc `vcpkg install ffmpeg`) và đặt `FFMPEG_DIR`.
- [ ] Chạy `cargo check -p vela-engine --features ffmpeg` xác nhận biên dịch sạch.
- [ ] Kiểm tra fallback `D3D11VA -> CPU` trên video mẫu 1080p.

## 4. Video, màu sắc, âm thanh & Resource Guard (`V2-03`, `V2-04`, `V3-02`, `V3-03`, `V3-04`)
- [ ] **`V2-03`:** Kiểm tra lặp video, crossfade không nháy đen, `Brightness`/`Contrast`/`Saturation`, blur/dim và tốc độ `0.5x–2.0x`.
- [ ] **`V2-04`:** Kiểm tra mute thủ công, `auto_mute_fullscreen` và `auto_mute_other_audio`.
- [ ] **`V3-02`:** Mở app fullscreen hoặc process trong `process_blacklist` -> xác nhận engine tạm dừng (~0% CPU/GPU); kiểm tra `battery_pause` / `battery_saver_pause` trên laptop.
- [ ] **`V3-03`:** Kiểm tra `Crash Guard` (2 crash / 10s -> hạ backend -> Safe Mode) và nút đồng bộ 1 frame làm hình nền tĩnh Windows (hoàn tác bằng `Restore Windows Wallpaper`).
- [ ] **`V3-04`:** Kiểm tra đầy đủ menu System Tray (`Pause/Resume`, `Next`, `Mute`, `Open UI`, `Restore Windows Wallpaper`, `Quit`), phím tắt toàn cục và `Start with Windows`.

## 5. Addon Manager & Boost FPS (`V4-04`)
- [ ] Điền URL và mã `SHA-256` thật cho addon `ffmpeg` / `rife-ncnn-vulkan` / model; xác nhận từ chối cài khi sai checksum.
- [ ] Chạy thử Boost FPS `x2` trên clip ngắn; kiểm tra thanh tiến độ phẳng `4px`, nút `Cancel` hủy sạch, khóa `4K 240fps` trên iGPU và dọn cache LRU theo ngưỡng `boost_cache_max_mb`.

## 6. Đóng gói bản portable sạch (`V4-06`)
- [ ] Chạy `cargo build --release --workspace` (thêm `--features ffmpeg` nếu đã cài SDK).
- [ ] Chạy `.\scripts\package-portable.ps1` (nếu có FFmpeg DLL, chép kèm cạnh `vela-engine.exe`).
- [ ] Chép `dist\vela-portable\` sang thư mục sạch và xác nhận chạy được không cần Rust/`vcpkg`.
- [ ] Kiểm tra nút `Restore Windows Wallpaper` khôi phục đúng hình nền ban đầu sau khi thử nghiệm.
