# Đặc tả kỹ thuật — Vela

Lưu ý: Tài liệu này không dùng khối mã 3 dấu backtick để giữ cấu trúc schema dễ rà soát trực tiếp.

## 1. Schema `config.toml`

Các giá trị trong ngoặc vuông là tên section TOML; bên dưới mỗi section là tên trường, kiểu/tập giá trị hợp lệ và mặc định dự kiến.

    [graphics]
    renderer            = "auto"        # "auto" | "dx12" | "vulkan" | "gl"
    gpu_preference      = "auto"        # "auto" | "low_power" | "high_performance" | "<adapter name>"

    [graphics.cached_probe]
    resolved_backend    = ""            # "dx12" | "vulkan" | "gl" | "dx12_warp"
    adapter_name        = ""            # chuỗi tên GPU do wgpu trả về
    vendor_id           = 0             # u32
    device_id           = 0             # u32
    driver_info         = ""            # chuỗi phiên bản driver
    tier                = "medium"      # "low" | "medium" | "high"

    [performance]
    pause_mode          = "auto"        # "auto" | "soft" | "deep"
    adaptive_fps        = true          # bool
    max_fps             = 60            # u32 (0 = theo tần số quét màn hình)
    battery_pause       = true          # bool (tạm dừng khi rút sạc)
    battery_saver_pause = true          # bool (tạm dừng khi bật Battery Saver)
    process_blacklist   = []            # Vec<String>, tên file thực thi vd "game.exe"
    occlusion_fps       = 30            # u32, mặc định 30

    [display]
    mode                = "per_monitor" # "per_monitor" | "clone" | "span"
    fit_mode            = "fill"        # "fill" | "fit" | "stretch" | "center"
    crossfade_ms        = 400           # u32

    [audio]
    master_volume       = 0.5           # f32 trong khoảng 0.0..=1.0
    muted               = false         # bool
    auto_mute_fullscreen  = true        # bool
    auto_mute_other_audio = true        # bool

    [storage]
    portable_mode       = false         # bool
    auto_setup_addons   = true          # bool, tự kiểm tra/thiết lập runtime addon khi mở app
    boost_cache_max_mb  = 5120          # u64, mặc định 5120 (5 GB)
    addons_dir          = "tools"       # String, đường dẫn tương đối hoặc tuyệt đối
    cache_dir           = "cache"       # String, đường dẫn tương đối hoặc tuyệt đối

    [general]
    language            = "en"          # "en" | "vi"
    start_with_windows  = false         # bool
    check_updates       = true          # bool
    tray_hotkeys        = {}            # map action -> tổ hợp phím, để trống để tắt

Khi nạp file cũ hoặc file thiếu trường, mọi trường vắng mặt phải rơi về giá trị mặc định bằng `serde(default)`. Khi ghi file, ghi qua file tạm rồi rename để tránh hỏng cấu hình nếu mất điện hoặc bị đóng đột ngột.

## 2. Định dạng gói `.vela`

Gói `.vela` có thể là một thư mục giải nén hoặc một file zip đổi đuôi thành `.vela`, gồm:
- `manifest.toml` ở thư mục gốc gói.
- File nội dung media hoặc shader (`entry`).
- Ảnh đại diện `preview.png` (hoặc đường dẫn khai báo trong `preview`).

Các trường trong `manifest.toml`:

    id             = "example-rain"     # String, định danh duy nhất (slug ASCII)
    title          = "Rain Window"      # String, tên hiển thị
    author         = "author-name"      # String
    kind           = "video"            # "video" | "shader" | "image"
    entry          = "scene.mp4"        # String, đường dẫn tương đối bên trong gói
    preview        = "preview.png"      # String, đường dẫn tương đối
    default_fps    = 60                 # u32
    default_fit    = "fill"             # "fill" | "fit" | "stretch" | "center"
    default_volume = 0.0                # f32 trong khoảng 0.0..=1.0
    version        = "1.0.0"            # String (semver)

Quy tắc kiểm tra khi import:
- Chống path traversal (zip-slip): từ chối mọi đường dẫn chứa `..`, tiền tố ổ đĩa tuyệt đối (`C:\`), hoặc phân cách gốc (`/` hoặc `\`). Mọi file giải nén phải nằm gọn trong thư mục đích đã chuẩn hóa.
- Giới hạn dung lượng `manifest.toml` (ví dụ tối đa 64 KB) và `preview` (ví dụ tối đa 10 MB) để tránh đọc file bất thường vào RAM.
- Báo lỗi rõ ràng nếu thiếu `manifest.toml`, thiếu trường bắt buộc, `kind` không hợp lệ, hoặc file `entry` không tồn tại.

## 3. Auto-Tiering & Adaptive FPS

- **Low tier** (RAM <= 8 GB, hoặc VRAM <= 4 GB, hoặc chỉ có iGPU):
  - Mặc định `pause_mode = "deep"` (giải phóng decoder và texture lớn khi tạm dừng).
  - Khóa trần mặc định 30-60 fps.
  - Tắt hiệu ứng blur mặc định.
- **Medium / High tier** (RAM >= 16 GB và VRAM >= 6 GB):
  - Mặc định `pause_mode = "soft"` (giữ texture trong VRAM để tiếp tục hiển thị nhanh).
  - Cho phép mở khóa theo tần số quét màn hình và bật Boost FPS.
- **Adaptive FPS:**
  - Desktop hiển thị bình thường: chạy theo `max_fps` hoặc tần số quét màn hình.
  - Bị cửa sổ khác che phần lớn (`occluded`): giảm xuống `occlusion_fps` (mặc định 30 fps).
  - Ứng dụng toàn màn hình, process trong blacklist, hoặc pin yếu khi bật tùy chọn: tạm dừng render.
- **Ước tính tài nguyên mục tiêu (tham khảo để đo lại ở Phase 2/3, không phải cam kết cứng):**
  - Video 1080p60 giải mã phần cứng: khoảng 30-60 MB RAM, 80-150 MB VRAM, dưới 1% CPU.
  - Khi ở trạng thái Pause: 0% render CPU/GPU.

## 4. Boost FPS (Pre-render) & Addon Manager

- Hỗ trợ 2 hệ số nội suy: `x2` (60 -> 120 fps) và `x4` (60 -> 240 fps).
- Bắt buộc bật scene detection trong `rife-ncnn-vulkan` để tránh biến dạng hình ở điểm cắt cảnh.
- Chuỗi ưu tiên mã hóa video đầu ra: `hevc_nvenc -> hevc_amf -> hevc_qsv -> libx264`.
- Kiểm tra dung lượng ổ đĩa trống tối thiểu trước khi chạy dựa trên độ dài, độ phân giải và hệ số nội suy (ước lượng kích thước frame tạm + file xuất). Nếu thiếu dung lượng thì từ chối chạy ngay và nêu rõ số MB cần thêm.
- Cảnh báo hoặc khóa tùy chọn `4K 240fps` nếu đang chạy trên iGPU hoặc VRAM dưới 2 GB.
- Addon tải on-demand (`ffmpeg`, `rife-ncnn-vulkan` và model):
  - Xác minh mã kiểm tra `SHA-256` sau khi tải xong trước khi giải nén vào `addons_dir`.
  - Hỗ trợ nút cài đặt, kiểm tra cập nhật và gỡ bỏ trong `vela-ui`.
  - Mục tiêu dung lượng gói cài đặt gốc của Vela (chưa gồm addon): khoảng 10-20 MB.
- Quản lý cache theo chiến lược LRU dựa trên ngưỡng `boost_cache_max_mb` (mặc định 5120 MB).

## 5. Thư viện, Playlist, Điều chỉnh hình ảnh & Âm thanh

- **Thư viện:** kéo-thả để import file lẻ hoặc gói `.vela`, tự động tạo thumbnail, tìm kiếm theo tên/tag, đánh dấu yêu thích (favorites). Nếu file gốc bị xóa hoặc di chuyển, hiển thị trạng thái thiếu file (`missing`) thay vì làm crash danh sách.
- **Playlist:** chu kỳ đổi hình (`15m`, `1h`, `daily`), chế độ xáo trộn (shuffle), lịch đổi theo khung giờ (sáng/tối), gán wallpaper hoặc playlist riêng cho từng monitor.
- **Hình ảnh:** `fill`, `fit`, `stretch`, `center`; tốc độ phát `0.5x - 2.0x`; chỉnh `Brightness`, `Contrast`, `Saturation`; blur/dim nhẹ khi có cửa sổ active; crossfade theo `crossfade_ms`.
- **Âm thanh:** âm lượng riêng theo từng wallpaper nhân với `master_volume`, nút tắt tiếng nhanh trên System Tray, `auto_mute_fullscreen` và `auto_mute_other_audio`.

## 6. Bảo trì & Điều khiển

- **System Tray:** `Pause/Resume`, `Next`, `Mute`, `Open UI`, `Restore Windows Wallpaper`, `Quit`.
- **Global Hotkeys:** cho phép người dùng tự đặt tổ hợp phím hoặc tắt hẳn.
- **Portable mode:** nếu có file `portable.flag` nằm cạnh file thực thi (hoặc bật `portable_mode = true`), toàn bộ config, library, cache và addon lưu trong thư mục chứa exe thay vì `AppData`.
- **Đồng bộ hình nền tĩnh Windows:** trích 1 frame hiện tại ra ảnh tĩnh và gọi Win32 API đặt làm wallpaper mặc định của Windows để lúc khởi động/đăng nhập không bị chớp nền khác.
- **Export System Report (JSON/TXT):** bao gồm GPU, driver, backend đang dùng, OS build, tier, bản sao cấu hình và 100 dòng log cuối. Bắt buộc ẩn thông tin cá nhân: thay mọi tiền tố `C:\Users\<tên_user>\` (không phân biệt hoa thường) thành `<USER>\`.
- **Kiểm tra cập nhật:** tùy chọn gọi GitHub Releases API theo `check_updates`. Không tự động tải hoặc chạy installer khi người dùng chưa đồng ý.

## 7. Đa ngôn ngữ (EN/VI)

- File ngôn ngữ đặt trong `locales/en.toml` (gốc) và `locales/vi.toml` (bản dịch).
- Key phẳng theo nhóm chức năng: `nav.*`, `settings.graphics.*`, `settings.performance.*`, `error.*`, `tray.*`, `addons.*`, `diagnostics.*`.
- Không hardcode chuỗi hiển thị trực tiếp bên trong widget của `vela-ui`. Nếu thiếu key ở ngôn ngữ đang chọn, fallback về `en.toml` và log cảnh báo mức `warn`.
