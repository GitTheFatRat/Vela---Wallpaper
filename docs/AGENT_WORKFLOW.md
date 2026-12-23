# Quy trình làm việc 3 bên — Vela

## Vai trò

- **Gemini Web:** soạn và rà soát đặc tả, review kết quả từng bước, điều phối mã task tiếp theo.
- **Antigravity Pro:** triển khai đúng task được giao, chạy build/test thực tế, báo cáo lại kèm log thật.
- **Người dùng:** chốt các quyết định sản phẩm/kiến trúc và thực hiện kiểm tra trực quan trên màn hình Windows thật.

## Luật thực thi

1. **Đúng phạm vi task:** chỉ làm đúng mã task (`V0-01`, `V1-02`, ...) đang được giao. Không tự ý nhảy sang phase sau hoặc refactor các file ngoài phạm vi.
2. **Xác minh trước khi báo pass:** trước khi báo cáo `build_status="pass"`, bắt buộc chạy lại toàn bộ lệnh trong mục `VERIFY` và trích kết quả thật. Không suy đoán hoặc báo cáo lại kết quả cũ.
3. **Báo cáo gọn qua bridge:** gửi báo cáo qua tool MCP (`report_and_wait_next_task` / `send_report_to_gemini`) với thông tin trung thực, ngắn gọn. Phần `test_log` cắt còn tối đa `4000` ký tự, ưu tiên giữ dòng lỗi hoặc tóm tắt kết quả cuối cùng.
4. **Xử lý `[MANUAL CHECK]`:** với mọi task có nhãn `[MANUAL CHECK]`, sau khi code xong và build/test tự động pass, phải dừng lại và liệt kê rõ những gì người dùng cần nhìn hoặc thao tác trên desktop Windows. Chờ phản hồi thực tế thay vì tự đánh dấu hoàn tất.
5. **Quy tắc dừng sau 3 lần lỗi:** nếu một lỗi biên dịch hoặc test vẫn không qua sau 3 lần sửa, gửi báo cáo `build_status="fail"`, nêu giả thuyết nguyên nhân gốc rễ, liệt kê những hướng đã thử và dừng chờ chỉ đạo. Không tắt lint, không xóa test và không ép qua cổng kiểm duyệt.
6. **Cập nhật trạng thái:** chỉ đánh dấu `[x]` trong `TASKS.md` khi task và kiểm tra bắt buộc (kể cả xác nhận `[MANUAL CHECK]` nếu có) đã xong.
