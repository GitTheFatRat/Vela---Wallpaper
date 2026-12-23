# Thiết kế giao diện — Vela

## Triết lý: Quiet Utility

Vela là công cụ hệ thống gọn gàng, bình tĩnh và đọc được thông tin chính trong khoảng 2 giây, gần với cảm giác ứng dụng Settings hiện đại trên Windows, Raycast hoặc Linear. Người dùng mở `vela-ui` để đổi hình nền, chỉnh vài thông số, rồi đóng lại.

## Những điều cấm

- Không dùng gradient tím-xanh, neon glow hoặc hiệu ứng glassmorphism mờ nhòe.
- Không bo tròn kiểu viên thuốc (`rounded-full`) cho panel hoặc card lớn.
- Không lồng card trong card trong card (tối đa 1 cấp bề mặt nổi trên nền cửa sổ).
- Không dùng drop-shadow dày; phân tách các vùng bằng border hairline `1px` và độ chênh sắc độ nền.
- Không dùng emoji trong tiêu đề, tab, nút bấm hay thông báo. Chỉ dùng icon nét mảnh đơn sắc (kiểu SVG/Lucide, cỡ `16px`, nét khoảng `1.5px`).
- Không đặt hero banner hoặc chữ giới thiệu cỡ lớn trong màn hình cài đặt.
- Không dùng màu hover gắt hoặc animation thừa làm chậm thao tác.

## Bảng màu

### Dark (mặc định)
| Thành phần | Hex |
| --- | --- |
| Window bg | `#141416` |
| Sidebar | `#19191C` |
| Surface | `#1E1E22` |
| Surface hover | `#25252A` |
| Border | `#2C2C32` |
| Text primary | `#EDEDEF` |
| Text secondary | `#A1A1AA` |
| Text muted | `#6E6E77` |
| Accent | `#5E8BFF` |
| Accent hover | `#729BFF` |
| Success | `#4BA67A` |
| Warning | `#C89445` |
| Danger | `#C75B5B` |

### Light
| Thành phần | Hex |
| --- | --- |
| Window bg | `#F5F5F7` |
| Sidebar | `#ECECEF` |
| Surface | `#FFFFFF` |
| Surface hover | `#F0F0F3` |
| Border | `#DFDFE4` |
| Text primary | `#18181B` |
| Text secondary | `#52525B` |
| Text muted | `#7C7C85` |
| Accent | `#2F63E0` |
| Success | `#2C7A57` |
| Warning | `#9E6E1E` |
| Danger | `#B53D3D` |

## Typography

- **Font chính:** `Segoe UI Variable` / `Segoe UI` (system sans).
- **Font mono:** `Cascadia Mono` / `Consolas`, chỉ dùng cho số FPS, VRAM, độ phân giải, đường dẫn và mã lỗi (bật `tabular-nums` để số không bị rung khi cập nhật).
- **Tỉ lệ chữ:**
  - Page title: `18px`, semibold.
  - Section heading: `13px`, semibold.
  - Body / control: `13px`, regular.
  - Helper / meta: `11-12px`, màu `Text secondary`.
  - Badge / status: `11px`, medium.
- Không in đậm cả đoạn văn dài.

## Bố cục và khoảng cách

- Lưới cơ sở `4px` (dùng các bước `4, 8, 12, 16, 20, 24px`).
- Bố cục 3 vùng:
  - Sidebar trái cố định `200px`: `Library`, `Playlists`, `Displays`, `Performance`, `Graphics`, `Addons & Cache`, `About / Diagnostics`.
  - Vùng nội dung chính thoáng, padding `20-24px`.
  - Inspector phải rộng `280px`, chỉ mở khi người dùng chọn một wallpaper trong `Library`.
- Bo góc (`border-radius`):
  - Input / button: `6px`.
  - Thumbnail card: `8px`.
  - Modal / dialog: `10px`.
- Kích thước cửa sổ mặc định: `1040x680` (tối thiểu `840x560`), co giãn không vỡ hàng.

## Component và trạng thái

- **Button:** 3 mức rõ ràng — `Primary` (nền accent), `Secondary` (nền surface + viền `1px`), `Ghost` / `Danger`.
- **Empty state:** 1 câu ngắn nêu rõ chưa có dữ liệu + 1 nút hành động (ví dụ `Import file` hoặc gợi ý kéo-thả).
- **Tiến độ tải / Boost FPS:** thanh tiến độ phẳng dày `4px`, kèm phần trăm và nút `Cancel`. Không dùng vòng xoay chờ che toàn màn hình.
- **Error banner:** đặt ngay tại khu vực phát sinh lỗi, nền tint đỏ nhạt + viền `1px`, kèm nút xem chi tiết hoặc sao chép lỗi.
- **Card wallpaper trong Library:** tỉ lệ `16:9`, hiển thị tên file tối đa 1 dòng (truncate), một badge nhỏ chỉ loại (`Video` / `Shader` / `Image`) và FPS gốc khi cần. Không nhồi nhiều chip thông số lên trên ảnh.
