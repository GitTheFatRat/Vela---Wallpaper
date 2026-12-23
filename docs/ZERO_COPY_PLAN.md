# Zero-Copy Video Pipeline Plan (Windows 10/11)

Mục tiêu: thay tiến trình con `ffmpeg.exe` + Named/Anonymous stdout pipe (hiện tiêu tốn thêm ~65–123 MB RAM, 1 `conhost.exe` ẩn và chi phí copy GPU -> RAM -> GPU) bằng giải mã phần cứng **in-process zero-copy** trên Windows, hướng tới **~40–90 MB RAM tổng**, **~0% CPU khi phát 1080p60** và không còn `ffmpeg.exe` mồ côi.

## 1. Kiến trúc đích

```text
MP4/MKV/WMV (H.264/HEVC)
   │
   ▼
IMFSourceReader + IMFDXGIDeviceManager (Windows Media Foundation, in-process)
   │  (D3D11VA hardware decode trực tiếp trên GPU)
   ▼
ID3D11Texture2D (DXGI_FORMAT_NV12, D3D11_RESOURCE_MISC_SHARED_NTHANDLE)
   │  (IDXGIKeyedMutex hoặc ID3D11Fence sync)
   ▼
wgpu DX12 Interop (OpenSharedHandle / hal::dx12) hoặc D3D11-only render pass
   │  (sample plane Y + UV trực tiếp qua SRV, không copy qua RAM)
   ▼
post_pass.wgsl (BT.709 NV12 -> sRGB, CAS, BCS) -> WorkerW Swapchain
```

Fallback giữ nguyên: với định dạng Media Foundation không hỗ trợ sẵn (MKV/WebM/VP9/AV1 thiếu codec extension hoặc khi khởi tạo D3D11 fail), dùng `FfmpegPipeDecoder` hiện có làm nhánh dự phòng.

## 2. Crate & Feature cần thêm (chỉ trong `vela-engine` Windows)

- Chuyển hoặc bổ sung `windows` crate (chỉ bật feature tối thiểu, giữ cô lập toàn bộ `unsafe` trong `crates/vela-engine/src/platform/windows/`):
  - `Win32_System_Com` (`CoInitializeEx`, MTA thread riêng cho decoder)
  - `Win32_Media_MediaFoundation` (`MFStartup`, `MFCreateSourceReaderFromURL`, `MFCreateDXGIDeviceManager`, `IMFSourceReader`, `IMFSample`, `IMFDXGIBuffer`)
  - `Win32_Graphics_Direct3D`, `Win32_Graphics_Direct3D11`, `Win32_Graphics_Dxgi`, `Win32_Graphics_Dxgi_Common` (`D3D11CreateDevice` với `D3D11_CREATE_DEVICE_VIDEO_SUPPORT`, `ID3D11Multithread`, `IDXGIKeyedMutex`)
  - `Win32_Foundation` (`HANDLE`, `CloseHandle`, `S_OK`)
- Giữ `wgpu::hal::dx12` / `wgpu` API đúng theo phiên bản `wgpu 31.0.1` hiện dùng (kiểm chứng chữ ký `texture_from_raw` / `OpenSharedHandle` trực tiếp trước khi code).

## 3. Luồng thread & đồng bộ

- 1 thread decode chuyên biệt (khởi tạo COM `COINIT_MULTITHREADED` + `MFStartup`).
- Double-buffered shared `ID3D11Texture2D` NV12 (2 texture chia sẻ `Y` `R8_UNORM` + `UV` `R8G8_UNORM` qua SRV).
- Trước khi `ReadSample` ghi texture: acquire keyed mutex `0` -> copy GPU-to-GPU (`CopySubresourceRegion`) nếu buffer decode nội bộ dùng array slice -> release mutex `1`.
- Render thread chỉ mở fence/mutex khi `new_frame == true` rồi chạy pass `post_pass.wgsl`. Không giữ readback buffer trên CPU.
- Khi `Pause (Deep)` / đổi wallpaper / `Shutdown`: release `IMFSourceReader`, đóng shared `HANDLE` bằng RAII `Drop`, gọi `MFShutdown` + `CoUninitialize`.

## 4. Rủi ro chính trên Windows 10 & hướng xử lý

1. **DX12 ↔ D3D11 adapter mismatch (laptop 2 GPU / eGPU):** phải chọn cùng `LUID` adapter giữa `wgpu` và `ID3D11Device` (`EnumAdapterByLuid`); nếu khác adapter thì fallback về `FfmpegPipeDecoder`.
2. **Định dạng container / codec:** Media Foundation bản Windows 10 mặc định giải mã H.264 tốt; HEVC trên một số máy cần HEVC Video Extensions, MKV/WebM không phải lúc nào cũng mở được trực tiếp -> tự fallback về `FfmpegPipeDecoder` khi `MFCreateSourceReaderFromURL` lỗi.
3. **Đồng bộ `IDXGIKeyedMutex` / `wgpu::Device` loss:** Windows 10 cũ hoặc driver reset có thể gây `DXGI_ERROR_DEVICE_REMOVED` khi sleep/wake hoặc đổi DPI -> giữ nhánh `reattach`/fallback `crash_guard` và giải phóng shared handles đúng thứ tự.
4. **Loop mượt tại EOF:** seek `MFS_POSITION` về `0` khi `MF_SOURCE_READERF_ENDOFSTREAM` (cần kiểm tra keyframe delay để tránh khựng ~100ms ở đầu vòng lặp).
5. **RTSS / overlay hook:** vẫn cần hướng dẫn đặt `Application detection level = None` cho cả `vela-engine.exe` lẫn `vela-ui.exe`.
