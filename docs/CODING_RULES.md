# Quy tắc viết code — Vela

Mục tiêu: mã nguồn đọc rõ, dễ debug, ít lớp trừu tượng thừa và xử lý lỗi tường minh.

## Xử lý lỗi

- Cấm dùng `.unwrap()` và `.expect()` trong đường chạy production của `vela-core` và `vela-engine`. Chỉ được phép trong `#[cfg(test)]` hoặc tại bất biến chắc chắn kèm comment giải thích ngắn.
- `vela-core` và `vela-engine` dùng `thiserror` với enum lỗi có tên rõ nghĩa; `anyhow` chỉ dùng ở `main()` của binary.
- Lỗi từ Win32 FFI phải giữ nguyên mã lỗi gốc (`HRESULT` hoặc `GetLastError`) để đưa vào log và System Report.

## `unsafe` và Win32 FFI

- Toàn bộ code `unsafe` gọi Win32 gom gọn trong `crates/vela-engine/src/platform/windows/`.
- Mỗi khối `unsafe` bắt buộc có comment `// SAFETY:` nêu rõ lifetime, quyền sở hữu handle và điều kiện gọi hợp lệ.
- Mọi handle Win32 có quyền sở hữu (`HWND`, `HANDLE`) phải bọc trong kiểu RAII có `Drop` để không rò handle khi `explorer.exe` restart hoặc khi thoát `vela-engine`.

## Cấu trúc code và giới hạn trừu tượng

- Chỉ tạo trait khi có ranh giới thay thế thực sự (ví dụ `DesktopBackend`, `VideoDecoder`). Không bọc một struct duy nhất vào trait, Factory hoặc Manager không mang lại lợi ích cụ thể.
- Giữ độ dài hàm vừa phải (thường dưới khoảng 60-80 dòng). Nếu hàm dài hơn và gồm nhiều bước độc lập, tách thành các hàm con có tên nói đúng việc làm.
- Không viết comment lặp lại nội dung dòng code. Comment chỉ giải thích lý do: quirk của Windows 11 `24H2`, lý do đặt ngưỡng 10 giây của Crash Guard, công thức chấm điểm GPU.
- Đặt tên hàm và biến đầy đủ nghĩa, tránh viết tắt mơ hồ (`monitor_id` thay cho `mid`, `config_path` thay cho `cp`).

## Hiệu năng và Logging

- Không cấp phát `String`/`Vec` không cần thiết và không đọc file trong vòng lặp render 60/120/240 fps.
- Dùng `tracing`. Trong hot loop chỉ ghi log ở mức `trace` hoặc khi có thay đổi trạng thái (đổi backend, pause/resume, gắn lại `WorkerW`).
- Không thêm dependency mới nếu chưa ghi rõ lý do sử dụng, dung lượng kéo theo và tác động thời gian build.

## Kiểm tra và chống lặp lỗi

- Sau mỗi task code, bắt buộc chạy đủ 3 lệnh kiểm duyệt:
  - `cargo fmt --check`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - `cargo test --workspace`
- **Quy tắc 3 lần:** nếu một lỗi biên dịch hoặc test vẫn lặp lại sau 3 lần sửa, dừng lại, báo cáo nguyên nhân gốc rễ và đề xuất hướng xử lý khác. Không tắt lint để lách cảnh báo và không xóa test để đạt trạng thái pass.
- Không tự ý chạy `git push`, `git commit` hoặc tạo nhánh mới khi chưa có yêu cầu trực tiếp.
- Mọi module xử lý config, IPC và `.vela` manifest phải có unit test round-trip (serialize/deserialize) và test edge-case (thiếu trường, đường dẫn traversal, file TOML/JSON hỏng).
