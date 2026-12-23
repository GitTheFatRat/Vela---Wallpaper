# Quy tắc viết nội dung — Vela

## Nguyên tắc chung

- Ngắn, bình tĩnh, trung thực, nói thẳng vào việc. Nhãn nút bấm giữ trong 1-3 từ và bắt đầu bằng động từ rõ nghĩa.
- Tiếng Anh là ngôn ngữ gốc (`locales/en.toml`). Tiếng Việt (`locales/vi.toml`) là bản dịch tự nhiên, không dịch sát từng từ cứng nhắc.
- Không đổ lỗi cho người dùng và không xin lỗi dài dòng (tránh câu kiểu "Rất tiếc vì sự bất tiện này...").
- Không dùng dấu chấm than (`!`) trong thông báo kỹ thuật hay nhãn nút bấm.
- Không dùng từ ngữ quảng cáo hoặc sáo rỗng:
  - EN cấm: `blazingly fast`, `seamless`, `revolutionary`, `effortless`, `unleash`, `powerhouse`, `magic`, `next-gen`, `supercharged`.
  - VI cấm: `siêu mượt`, `đột phá`, `đỉnh cao`, `ma thuật`, `hoàn hảo tuyệt đối`, `thần tốc`.

## Công thức viết thông báo lỗi

```text
[Chuyện gì xảy ra] + [Nguyên nhân ngắn nếu biết] + [Bước xử lý cụ thể]
```

Ví dụ:
- `Không thể mở bộ giải mã D3D11VA trên adapter hiện tại. Đã chuyển sang giải mã CPU. Cập nhật driver GPU hoặc kiểm tra mục Graphics.`
- `Không đủ dung lượng ổ đĩa để Boost FPS (cần thêm 1.4 GB trong thư mục cache). Giải phóng bớt dung lượng hoặc xóa cache cũ tại Addons & Cache.`

## So sánh Trước / Sau

| Ngữ cảnh | Trước (AI / quảng cáo) | Sau (kỹ sư thực tế) |
| --- | --- | --- |
| Nút bấm | Khám phá sức mạnh Boost FPS ngay! | Boost FPS |
| Mô tả tính năng | Trải nghiệm hình nền siêu mượt, revolutionary và seamless trên mọi máy! | Chạy video và shader nền Windows bằng `wgpu` + `FFmpeg`, không dùng WebView. |
| Lỗi backend fallback | Rất tiếc, đã có sự cố bất ngờ xảy ra với đồ họa đỉnh cao của bạn! | DX12 khởi tạo thất bại (mã lỗi 0x887A0004). Đã chuyển sang Vulkan. |
| Hết dung lượng Boost FPS | Ôi không! Ổ đĩa đầy rồi, hãy dọn dẹp để unleash FPS nhé! | Cần thêm 2.1 GB trống để tiền xử lý 4K 120fps. Xóa cache cũ hoặc chọn ổ khác. |
| Empty state thư viện | Chưa có kiệt tác nào ở đây. Hãy thêm điều magic ngay hôm nay! | Chưa có hình nền nào. Kéo-thả file vào đây hoặc bấm Import. |
| Mô tả Safe Mode | Hệ thống bảo vệ powerhouse đã cứu máy bạn khỏi crash! | Engine crash 2 lần trong 10 giây nên đã bật Safe Mode và khôi phục nền gốc Windows. |
| Release note | Phiên bản đột phá, effortless, tối ưu hóa toàn diện! | Thêm fallback D3D11VA -> CPU và sửa lỗi gắn lại `WorkerW` sau khi restart `explorer.exe`. |
| Tóm tắt báo cáo agent | Đã hoàn thành xuất sắc phase này một cách mượt mà tuyệt đối! | Hoàn tất `V0-02`: thêm schema `config.toml`, atomic write và 5 unit test (pass). |

## Quy tắc viết docstring và tóm tắt task

- Dòng đầu ngắn gọn, nêu rõ thay đổi và lý do thực hiện.
- Không lặp lại tên hàm thành câu vô nghĩa; tập trung vào ràng buộc đầu vào, lỗi có thể trả về và side effect (ví dụ ghi file, gọi Win32 API).
- Không dùng từ hoa mỹ hoặc cảm thán trong commit message, docstring hay báo cáo tiến độ.
