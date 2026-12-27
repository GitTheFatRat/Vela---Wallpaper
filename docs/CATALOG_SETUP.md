# Thiết lập Remote Wallpaper Catalog trên GitHub Releases

Tài liệu này hướng dẫn cách tự host kho hình nền video MP4 miễn phí bằng GitHub Releases để duyệt, tải và áp dụng ngay trong trang **Kho nền / Catalog** của Vela v1.1.

## 1. Tạo kho GitHub công khai
1. Tạo một repository công khai (ví dụ `OWNER/REPO`, chỉ gồm chữ, số, `.`, `_`, `-`).
2. Không cần lưu file video trực tiếp trong cây git — đặt video và ảnh preview vào GitHub Releases để tải nhanh và không làm nặng repo.

## 2. Chuẩn bị video MP4 và ảnh preview
- Khuyến nghị encode H.264 `yuv420p` để Vela phát thẳng trên `mf-d3d11-zerocopy` (không cần `ffmpeg-pipe`):
  ```powershell
  ffmpeg -i input.mp4 -c:v libx264 -pix_fmt yuv420p -crf 20 -movflags +faststart -an rain-city-1080p.mp4
  ```
- Giữ kích thước mỗi video `<= 512 MiB` và ảnh preview (`.jpg`, `.png`, `.webp`, `.gif`) `<= 2 MiB`.
- Đặt ảnh preview cùng tên stem với video trong cùng thư mục (ví dụ `rain-city-1080p.mp4` đi kèm `rain-city-1080p.jpg`).

## 3. Tạo `catalog.json` bằng script
Chạy script cục bộ [build-catalog.ps1](../scripts/build-catalog.ps1) (tham khảo cấu trúc tại [catalog.example.json](../catalog.example.json)):

```powershell
.\scripts\build-catalog.ps1 -Repo "OWNER/REPO" -Tag "catalog-v1" -InputDir "D:\wallpapers" -OutFile "D:\wallpapers\catalog.json"
```

- Script tự tính `size_bytes` và `sha256` (chữ thường, 64 ký tự hex), xuất UTF-8 không BOM.
- Nếu có `dist\tools\ffmpeg\bin\ffprobe.exe` hoặc `ffprobe.exe` trong `PATH`, script tự đọc `resolution`, `fps`, `duration_sec`, `has_audio`.
- Mở lại `catalog.json` để sửa `title_en`, `title_vi`, `tags` và `license` nếu cần.

## 4. Upload lên GitHub Releases
1. Trên repo GitHub, tạo Release mới với tag cố định (ví dụ `catalog-v1`) và đánh dấu **Set as the latest release**.
2. Đính kèm tất cả file `.mp4`, ảnh preview và file `catalog.json` vào Release này.
3. Vela sẽ đọc manifest tại:
   ```text
   https://github.com/OWNER/REPO/releases/latest/download/catalog.json
   ```
   (Chỉ chấp nhận `https://` và tối đa 5 redirect trong allowlist host: `github.com`, `*.github.com`, `objects.githubusercontent.com`, `release-assets.githubusercontent.com`, `raw.githubusercontent.com`.)

## 5. Cấu hình trong Vela
1. Mở Vela -> mục **Màn hình / Displays** -> điền `OWNER/REPO` vào ô **Kho Catalog GitHub (owner/repo)** và bấm **Lưu kho Catalog**.
2. Chuyển sang tab **Kho nền / Catalog** (ứng dụng không tự gọi mạng lúc khởi động; chỉ tải khi bạn mở trang Catalog hoặc bấm **Làm mới**).
3. Dữ liệu tải về được lưu cục bộ dưới `<base_dir>\catalog\` (`catalog_cache.json`, `previews\`, `media\`), tự động theo `--portable` khi chạy bản portable.
