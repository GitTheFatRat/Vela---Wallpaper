#![allow(unsafe_code)]

use std::collections::HashMap;
use std::ffi::c_void;
use std::path::Path;
use std::ptr;
use std::time::{Duration, Instant};

use vela_core::config::FitMode;
use windows::core::{Interface, GUID, PCSTR, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{
    ID3DBlob, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0,
    D3D_FEATURE_LEVEL_11_1, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Buffer, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread,
    ID3D11PixelShader, ID3D11RasterizerState, ID3D11RenderTargetView, ID3D11SamplerState,
    ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader, D3D11_BIND_CONSTANT_BUFFER,
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_BUFFER_DESC,
    D3D11_CPU_ACCESS_READ, D3D11_CPU_ACCESS_WRITE, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_CULL_NONE, D3D11_FILL_SOLID,
    D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ,
    D3D11_MAP_WRITE_DISCARD, D3D11_RASTERIZER_DESC, D3D11_SAMPLER_DESC, D3D11_SDK_VERSION,
    D3D11_SHADER_RESOURCE_VIEW_DESC, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC,
    D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC, D3D11_USAGE_STAGING,
    D3D11_VIEWPORT,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_FORMAT_R8G8B8A8_UNORM,
    DXGI_FORMAT_R8G8_UNORM, DXGI_FORMAT_R8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIDevice, IDXGIDevice1, IDXGIFactory1, IDXGIFactory2,
    IDXGISwapChain1, DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::Media::MediaFoundation::{
    IMFDXGIBuffer, IMFDXGIDeviceManager, IMFMediaType, IMFSample, IMFSourceReader,
    MFCreateAttributes, MFCreateDXGIDeviceManager, MFCreateFile, MFCreateMediaType,
    MFCreateSourceReaderFromByteStream, MFMediaType_Video, MFNominalRange_Wide, MFShutdown,
    MFStartup, MFVideoFormat_NV12, MFVideoTransferMatrix_BT601, MFSTARTUP_LITE, MF_ACCESSMODE_READ,
    MF_API_VERSION, MF_FILEFLAGS_NONE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE,
    MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE,
    MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_YUV_MATRIX, MF_OPENMODE_FAIL_IF_NOT_EXIST,
    MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED,
    MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READER_D3D_MANAGER,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::Variant::VT_I8;

use crate::media::image::compute_fit_uv_transform;
use crate::media::native_video::{
    compute_hns_frame_delay, is_device_removed_hr, should_present_frame, HlslPostConstants,
    YuvMetadata, POST_PASS_HLSL_SOURCE,
};
use crate::media::playback::PostProcessParams;

const D3DCOMPILE_OPT_LEVEL3: u32 = 1 << 15;
const RPC_E_CHANGED_MODE_HR: i32 = 0x8001_0106u32 as i32;
const S_OK_HR: i32 = 0;
const S_FALSE_HR: i32 = 1;
const D3D11_SRV_DIM_TEXTURE2D: i32 = 4;
const D3D11_SRV_DIM_TEXTURE2DARRAY: i32 = 5;

#[derive(Debug, Clone)]
pub enum MfError {
    DeviceRemoved { hr: i32, context: String },
    Other(String),
}

impl std::fmt::Display for MfError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DeviceRemoved { hr, context } => {
                write!(
                    f,
                    "D3D11 device removed/reset during {context} (0x{hr:08X})"
                )
            }
            Self::Other(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for MfError {}

fn map_win_err(context: &str, err: windows::core::Error) -> MfError {
    let hr = err.code().0;
    if is_device_removed_hr(hr) {
        MfError::DeviceRemoved {
            hr,
            context: context.to_string(),
        }
    } else {
        MfError::Other(format!("{context}: {err}"))
    }
}

/// Summary printed by `--probe-mf` and logged on first decoded frame.
#[derive(Debug, Clone)]
pub struct MfProbeSummary {
    pub path: String,
    pub mode: &'static str,
    pub width: u32,
    pub height: u32,
    pub coded_width: u32,
    pub coded_height: u32,
    pub array_size: u32,
    pub fps: u32,
    pub yuv: YuvMetadata,
    pub decoded_frames: u32,
    pub elapsed: Duration,
    pub mean_rgb: (f32, f32, f32),
    pub mean_luma: f32,
}

#[derive(Debug, Clone)]
pub struct DecodedMfFrame {
    pub pts_hns: i64,
    pub mode: &'static str,
    pub coded_width: u32,
    pub coded_height: u32,
    pub array_size: u32,
}

struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn init_mta() -> Result<Self, MfError> {
        // SAFETY: Initializes COM apartment for the calling thread; STA already set by winit is allowed.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.0;
        if hr == S_OK_HR || hr == S_FALSE_HR {
            Ok(Self {
                should_uninit: true,
            })
        } else if hr == RPC_E_CHANGED_MODE_HR {
            Ok(Self {
                should_uninit: false,
            })
        } else {
            Err(MfError::Other(format!("CoInitializeEx failed: 0x{hr:08X}")))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: Matches a successful CoInitializeEx on this thread that returned S_OK/S_FALSE.
            unsafe { CoUninitialize() };
        }
    }
}

struct MfGuard;

impl MfGuard {
    fn startup() -> Result<Self, MfError> {
        // SAFETY: Starts Media Foundation platform with matching MFShutdown in Drop.
        unsafe { MFStartup(MF_API_VERSION, MFSTARTUP_LITE) }
            .map_err(|err| map_win_err("MFStartup", err))?;
        Ok(Self)
    }
}

impl Drop for MfGuard {
    fn drop(&mut self) {
        // SAFETY: Balances MFStartup call after all MF interfaces have been dropped.
        let _ = unsafe { MFShutdown() };
    }
}

fn compile_hlsl_blob(entry: &[u8], target: &[u8]) -> Result<ID3DBlob, MfError> {
    let mut code: Option<ID3DBlob> = None;
    let mut error_blob: Option<ID3DBlob> = None;
    let src = POST_PASS_HLSL_SOURCE.as_bytes();
    // SAFETY: All pointers reference valid NUL-terminated static byte slices and live HLSL source bytes.
    let res = unsafe {
        D3DCompile(
            src.as_ptr().cast::<c_void>(),
            src.len(),
            PCSTR(c"post_pass.hlsl".as_ptr().cast::<u8>()),
            None,
            None,
            PCSTR(entry.as_ptr()),
            PCSTR(target.as_ptr()),
            D3DCOMPILE_OPT_LEVEL3,
            0,
            &mut code,
            Some(&mut error_blob),
        )
    };
    if let Err(err) = res {
        let detail = error_blob
            .map(|blob| blob_to_string(&blob))
            .unwrap_or_else(|| err.to_string());
        return Err(MfError::Other(format!("D3DCompile failed: {detail}")));
    }
    code.ok_or_else(|| MfError::Other("D3DCompile returned empty shader blob".to_string()))
}

fn blob_to_bytes(blob: &ID3DBlob) -> &[u8] {
    // SAFETY: Valid compiled ID3DBlob exposes contiguous readable bytecode of GetBufferSize bytes.
    unsafe {
        let ptr = blob.GetBufferPointer().cast::<u8>();
        let len = blob.GetBufferSize();
        std::slice::from_raw_parts(ptr, len)
    }
}

fn blob_to_string(blob: &ID3DBlob) -> String {
    String::from_utf8_lossy(blob_to_bytes(blob))
        .trim()
        .to_string()
}

struct D3d11Context {
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    rasterizer: ID3D11RasterizerState,
    sampler: ID3D11SamplerState,
    cbuffer: ID3D11Buffer,
    context: ID3D11DeviceContext,
    device: ID3D11Device,
}

impl D3d11Context {
    #[cfg(test)]
    fn new() -> Result<Self, MfError> {
        Self::new_with_preference("auto")
    }

    fn new_with_preference(gpu_preference: &str) -> Result<Self, MfError> {
        let (device, context) = create_d3d11_device_for_preference(gpu_preference)?;
        let (vs, ps) = create_hlsl_shaders(&device)?;
        let rasterizer = create_cull_none_rasterizer(&device)?;
        let sampler = create_linear_sampler(&device)?;
        let cbuffer = create_constant_buffer(&device)?;
        Ok(Self {
            vs,
            ps,
            rasterizer,
            sampler,
            cbuffer,
            context,
            device,
        })
    }

    fn update_constants(&self, constants: &HlslPostConstants) -> Result<(), MfError> {
        let bytes = constants.to_le_bytes();
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: Dynamic 80-byte constant buffer mapped exclusively with WRITE_DISCARD.
        unsafe {
            self.context
                .Map(
                    &self.cbuffer,
                    0,
                    D3D11_MAP_WRITE_DISCARD,
                    0,
                    Some(&mut mapped),
                )
                .map_err(|err| map_win_err("Map(cbuffer)", err))?;
            ptr::copy_nonoverlapping(bytes.as_ptr(), mapped.pData.cast::<u8>(), bytes.len());
            self.context.Unmap(&self.cbuffer, 0);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_post_pass(
        &self,
        rtv: &ID3D11RenderTargetView,
        target_w: u32,
        target_h: u32,
        uv_a: [f32; 4],
        params: PostProcessParams,
        is_nv12: bool,
        yuv: YuvMetadata,
        tex_size: (u32, u32),
        srvs: &[Option<ID3D11ShaderResourceView>; 3],
    ) -> Result<(), MfError> {
        let cb = HlslPostConstants::build(uv_a, params, is_nv12, yuv, tex_size);
        self.update_constants(&cb)?;
        let viewport = D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: target_w.max(1) as f32,
            Height: target_h.max(1) as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let cb_slot = [Some(self.cbuffer.clone())];
        let samp_slot = [Some(self.sampler.clone())];
        let empty_srvs = [None, None, None];
        // SAFETY: Rebinds full pipeline state (including CULL_NONE rasterizer, default blend/depth,
        // live RTV, shaders, cbuffer, sampler, and SRVs) after Present(), draws fullscreen triangle, unbinds SRVs.
        unsafe {
            self.context
                .OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
            self.context.OMSetBlendState(None, None, u32::MAX);
            self.context.OMSetDepthStencilState(None, 0);
            self.context.RSSetState(&self.rasterizer);
            self.context.RSSetViewports(Some(&[viewport]));
            self.context
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            self.context.IASetInputLayout(None);
            self.context.VSSetShader(&self.vs, None);
            self.context.PSSetShader(&self.ps, None);
            self.context.VSSetConstantBuffers(0, Some(&cb_slot));
            self.context.PSSetConstantBuffers(0, Some(&cb_slot));
            self.context.PSSetSamplers(0, Some(&samp_slot));
            self.context.PSSetShaderResources(0, Some(srvs));
            self.context.Draw(3, 0);
            self.context.PSSetShaderResources(0, Some(&empty_srvs));
        }
        Ok(())
    }

    fn render_mean_rgb(
        &self,
        is_nv12: bool,
        yuv: YuvMetadata,
        tex_size: (u32, u32),
        srvs: &[Option<ID3D11ShaderResourceView>; 3],
        params: PostProcessParams,
        fit: FitMode,
    ) -> Result<(f32, f32, f32, f32), MfError> {
        let rt_w = tex_size.0.clamp(2, 320);
        let rt_h = tex_size.1.clamp(2, 180);
        let (rt, rtv, staging) = create_readback_target(&self.device, rt_w, rt_h)?;
        let clear = [0.0f32, 0.0, 0.0, 1.0];
        // SAFETY: Clears offscreen RT to opaque black before rendering so culled pixels read back as (0,0,0).
        unsafe {
            self.context.ClearRenderTargetView(&rtv, &clear);
        }
        let uv_a = compute_fit_uv_transform(tex_size.0, tex_size.1, rt_w, rt_h, fit);
        self.draw_post_pass(&rtv, rt_w, rt_h, uv_a, params, is_nv12, yuv, tex_size, srvs)?;
        readback_mean_rgb_bgra(&self.context, &rt, &staging, rt_w, rt_h)
    }
}

fn create_readback_target(
    device: &ID3D11Device,
    width: u32,
    height: u32,
) -> Result<(ID3D11Texture2D, ID3D11RenderTargetView, ID3D11Texture2D), MfError> {
    let rt_desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        ..Default::default()
    };
    let staging_desc = D3D11_TEXTURE2D_DESC {
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        ..rt_desc
    };
    let mut rt: Option<ID3D11Texture2D> = None;
    let mut rtv: Option<ID3D11RenderTargetView> = None;
    let mut staging: Option<ID3D11Texture2D> = None;
    // SAFETY: Creates matching default BGRA8 render target, RTV, and CPU-readable staging texture.
    unsafe {
        device
            .CreateTexture2D(&rt_desc, None, Some(&mut rt))
            .map_err(|err| map_win_err("CreateTexture2D(readback RT)", err))?;
        let rt_ref = rt
            .as_ref()
            .ok_or_else(|| MfError::Other("readback RT null".into()))?;
        device
            .CreateRenderTargetView(rt_ref, None, Some(&mut rtv))
            .map_err(|err| map_win_err("CreateRenderTargetView(readback RT)", err))?;
        device
            .CreateTexture2D(&staging_desc, None, Some(&mut staging))
            .map_err(|err| map_win_err("CreateTexture2D(readback staging)", err))?;
    }
    let rt = rt.ok_or_else(|| MfError::Other("readback RT null".into()))?;
    let rtv = rtv.ok_or_else(|| MfError::Other("readback RTV null".into()))?;
    let staging = staging.ok_or_else(|| MfError::Other("readback staging null".into()))?;
    Ok((rt, rtv, staging))
}

fn readback_mean_rgb_bgra(
    context: &ID3D11DeviceContext,
    rt: &ID3D11Texture2D,
    staging: &ID3D11Texture2D,
    width: u32,
    height: u32,
) -> Result<(f32, f32, f32, f32), MfError> {
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    // SAFETY: Copies rendered RT into staging texture and maps for CPU read respecting RowPitch.
    let (sum_r, sum_g, sum_b) = unsafe {
        context.CopyResource(staging, rt);
        context
            .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .map_err(|err| map_win_err("Map(readback staging)", err))?;
        let pitch = mapped.RowPitch as usize;
        let base = mapped.pData.cast::<u8>();
        let mut r_acc = 0u64;
        let mut g_acc = 0u64;
        let mut b_acc = 0u64;
        for y in 0..height as usize {
            let row = std::slice::from_raw_parts(base.add(y * pitch), width as usize * 4);
            for px in row.as_chunks::<4>().0 {
                b_acc += u64::from(px[0]);
                g_acc += u64::from(px[1]);
                r_acc += u64::from(px[2]);
            }
        }
        context.Unmap(staging, 0);
        (r_acc, g_acc, b_acc)
    };
    let count = (u64::from(width) * u64::from(height)).max(1) as f64;
    let mr = (sum_r as f64 / count) as f32;
    let mg = (sum_g as f64 / count) as f32;
    let mb = (sum_b as f64 / count) as f32;
    let luma = 0.2126 * mr + 0.7152 * mg + 0.0722 * mb;
    Ok((mr, mg, mb, luma))
}

/// Classifies a DXGI hardware adapter without creating a `wgpu::Instance`.
pub fn classify_dxgi_adapter_type(
    vendor_id: u32,
    dedicated_vram_mb: u64,
    is_software: bool,
) -> vela_core::probe::ProbeDeviceType {
    use vela_core::probe::ProbeDeviceType;
    if is_software {
        return ProbeDeviceType::Cpu;
    }
    if dedicated_vram_mb >= 2048 || vendor_id == 0x10DE {
        return ProbeDeviceType::DiscreteGpu;
    }
    if matches!(vendor_id, 0x8086 | 0x1002) {
        return ProbeDeviceType::IntegratedGpu;
    }
    ProbeDeviceType::Other
}

/// Enumerates DXGI adapters directly via `CreateDXGIFactory1` without loading `vulkan-1.dll`
/// or OpenGL ICDs (`nvoglv64.dll`).
pub fn enumerate_dxgi_adapters() -> Vec<vela_core::probe::AdapterCandidate> {
    use vela_core::probe::{AdapterCandidate, ProbeBackend};
    let mut out = Vec::new();
    // SAFETY: Creates temporary IDXGIFactory1 to read adapter descriptors without creating a device.
    unsafe {
        let Ok(factory): Result<IDXGIFactory1, _> = CreateDXGIFactory1() else {
            return out;
        };
        let mut idx = 0u32;
        while let Ok(adapter) = factory.EnumAdapters1(idx) {
            idx = idx.saturating_add(1);
            let Ok(desc) = adapter.GetDesc1() else {
                continue;
            };
            let end = desc
                .Description
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(desc.Description.len());
            let name = String::from_utf16_lossy(&desc.Description[..end]);
            let vram_mb = (desc.DedicatedVideoMemory as u64) / (1024 * 1024);
            let is_software = (desc.Flags & 2) != 0;
            out.push(AdapterCandidate {
                name,
                vendor_id: desc.VendorId,
                device_id: desc.DeviceId,
                device_type: classify_dxgi_adapter_type(desc.VendorId, vram_mb, is_software),
                backend: ProbeBackend::Dx12,
                driver_info: String::new(),
            });
        }
    }
    out
}

/// Queries dedicated VRAM in MiB for the preferred DXGI adapter without creating a D3D device.
pub fn query_adapter_vram_mb(gpu_preference: &str) -> Option<u64> {
    // SAFETY: Creates temporary IDXGIFactory1 to inspect adapter descriptors only.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let pref = gpu_preference.trim().to_ascii_lowercase();
        let mut best_vram: Option<u64> = None;
        let mut idx = 0u32;
        while let Ok(adapter) = factory.EnumAdapters1(idx) {
            idx = idx.saturating_add(1);
            let Ok(desc) = adapter.GetDesc1() else {
                continue;
            };
            // Skip Microsoft Basic Render Driver (software, flags & 2).
            if (desc.Flags & 2) != 0 {
                continue;
            }
            let name = {
                let end = desc
                    .Description
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(desc.Description.len());
                String::from_utf16_lossy(&desc.Description[..end]).to_ascii_lowercase()
            };
            let vram = (desc.DedicatedVideoMemory as u64) / (1024 * 1024);
            if !pref.is_empty()
                && !matches!(pref.as_str(), "auto" | "low_power" | "high_performance")
                && name.contains(&pref)
            {
                return Some(vram);
            }
            best_vram = Some(match (best_vram, pref.as_str()) {
                (Some(prev), "low_power") => prev.min(vram),
                (Some(prev), _) => prev.max(vram),
                (None, _) => vram,
            });
        }
        best_vram
    }
}

fn select_dxgi_adapter(gpu_preference: &str) -> Option<(IDXGIAdapter1, String)> {
    // SAFETY: Enumerates DXGI hardware adapters using read-only GetDesc1 descriptors.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let pref = gpu_preference.trim().to_ascii_lowercase();
        let mut best: Option<(IDXGIAdapter1, String, u64)> = None;
        let mut idx = 0u32;
        while let Ok(adapter) = factory.EnumAdapters1(idx) {
            idx = idx.saturating_add(1);
            let Ok(desc) = adapter.GetDesc1() else {
                continue;
            };
            if (desc.Flags & 2) != 0 {
                continue;
            }
            let end = desc
                .Description
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(desc.Description.len());
            let name = String::from_utf16_lossy(&desc.Description[..end]);
            let vram = (desc.DedicatedVideoMemory as u64) / (1024 * 1024);
            if !pref.is_empty()
                && !matches!(pref.as_str(), "auto" | "low_power" | "high_performance")
                && name.to_ascii_lowercase().contains(&pref)
            {
                return Some((adapter, name));
            }
            let take = match (&best, pref.as_str()) {
                (None, _) => true,
                (Some((_, _, prev)), "low_power") => vram < *prev,
                (Some((_, _, prev)), _) => vram > *prev,
            };
            if take {
                best = Some((adapter, name, vram));
            }
        }
        best.map(|(a, n, _)| (a, n))
    }
}

fn create_d3d11_device_for_preference(
    gpu_preference: &str,
) -> Result<(ID3D11Device, ID3D11DeviceContext), MfError> {
    let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
    let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
    let selected = select_dxgi_adapter(gpu_preference);
    let (adapter_param, driver_type) = if let Some((ref adapter, ref name)) = selected {
        tracing::info!(adapter = %name, gpu_preference, "selected DXGI adapter for native D3D11");
        let base_adapter = adapter
            .cast::<windows::Win32::Graphics::Dxgi::IDXGIAdapter>()
            .map_err(|e| map_win_err("cast IDXGIAdapter", e))?;
        (Some(base_adapter), D3D_DRIVER_TYPE_UNKNOWN)
    } else {
        (None, D3D_DRIVER_TYPE_HARDWARE)
    };
    let mut device: Option<ID3D11Device> = None;
    let mut context: Option<ID3D11DeviceContext> = None;
    // SAFETY: Creates hardware D3D11 device (D3D_DRIVER_TYPE_UNKNOWN required when passing explicit adapter).
    unsafe {
        D3D11CreateDevice(
            adapter_param.as_ref(),
            driver_type,
            windows::Win32::Foundation::HMODULE::default(),
            flags,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
        .map_err(|err| map_win_err("D3D11CreateDevice", err))?;
    }
    let device = device.ok_or_else(|| MfError::Other("D3D11CreateDevice returned null".into()))?;
    let context =
        context.ok_or_else(|| MfError::Other("D3D11CreateDevice context was null".into()))?;
    if let Ok(mt) = device.cast::<ID3D11Multithread>() {
        // SAFETY: Enables multithread protection for shared D3D11/MF video decoder access.
        let _ = unsafe { mt.SetMultithreadProtected(true) };
    }
    if let Ok(dxgi_dev1) = device.cast::<IDXGIDevice1>() {
        // SAFETY: Caps queued flip-discard frames to 1 to reduce 4K backpressure/memory latency.
        let _ = unsafe { dxgi_dev1.SetMaximumFrameLatency(1) };
    }
    Ok((device, context))
}

fn create_hlsl_shaders(
    device: &ID3D11Device,
) -> Result<(ID3D11VertexShader, ID3D11PixelShader), MfError> {
    let vs_blob = compile_hlsl_blob(b"vs_main\0", b"vs_5_0\0")?;
    let ps_blob = compile_hlsl_blob(b"ps_main\0", b"ps_5_0\0")?;
    let mut vs: Option<ID3D11VertexShader> = None;
    let mut ps: Option<ID3D11PixelShader> = None;
    // SAFETY: Passes valid bytecode slices produced by D3DCompile for the matching shader stage.
    unsafe {
        device
            .CreateVertexShader(blob_to_bytes(&vs_blob), None, Some(&mut vs))
            .map_err(|err| map_win_err("CreateVertexShader", err))?;
        device
            .CreatePixelShader(blob_to_bytes(&ps_blob), None, Some(&mut ps))
            .map_err(|err| map_win_err("CreatePixelShader", err))?;
    }
    let vs = vs.ok_or_else(|| MfError::Other("vertex shader was null".into()))?;
    let ps = ps.ok_or_else(|| MfError::Other("pixel shader was null".into()))?;
    Ok((vs, ps))
}

fn create_cull_none_rasterizer(device: &ID3D11Device) -> Result<ID3D11RasterizerState, MfError> {
    let desc = D3D11_RASTERIZER_DESC {
        FillMode: D3D11_FILL_SOLID,
        CullMode: D3D11_CULL_NONE,
        DepthClipEnable: true.into(),
        ..Default::default()
    };
    let mut state: Option<ID3D11RasterizerState> = None;
    // SAFETY: Creates solid CULL_NONE rasterizer state so fullscreen post-pass never gets back-face culled.
    unsafe {
        device
            .CreateRasterizerState(&desc, Some(&mut state))
            .map_err(|err| map_win_err("CreateRasterizerState", err))?;
    }
    state.ok_or_else(|| MfError::Other("rasterizer state was null".into()))
}

fn create_linear_sampler(device: &ID3D11Device) -> Result<ID3D11SamplerState, MfError> {
    let desc = D3D11_SAMPLER_DESC {
        Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
        AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
        AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
        AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
        MaxLOD: f32::MAX,
        ..Default::default()
    };
    let mut sampler: Option<ID3D11SamplerState> = None;
    // SAFETY: Descriptor points to valid stack memory initialized with safe clamp/linear defaults.
    unsafe {
        device
            .CreateSamplerState(&desc, Some(&mut sampler))
            .map_err(|err| map_win_err("CreateSamplerState", err))?;
    }
    sampler.ok_or_else(|| MfError::Other("sampler state was null".into()))
}

fn create_constant_buffer(device: &ID3D11Device) -> Result<ID3D11Buffer, MfError> {
    let desc = D3D11_BUFFER_DESC {
        ByteWidth: 80,
        Usage: D3D11_USAGE_DYNAMIC,
        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
        CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
        ..Default::default()
    };
    let mut buf: Option<ID3D11Buffer> = None;
    // SAFETY: 80-byte dynamic constant buffer descriptor is 16-byte aligned as required by D3D11.
    unsafe {
        device
            .CreateBuffer(&desc, None, Some(&mut buf))
            .map_err(|err| map_win_err("CreateBuffer(cbuffer)", err))?;
    }
    buf.ok_or_else(|| MfError::Other("constant buffer was null".into()))
}

pub struct D3d11Swapchain {
    pub monitor_name: String,
    pub width: u32,
    pub height: u32,
    rtv: ID3D11RenderTargetView,
    swapchain: IDXGISwapChain1,
}

impl D3d11Swapchain {
    fn create(
        device: &ID3D11Device,
        monitor_name: String,
        hwnd_raw: usize,
        width: u32,
        height: u32,
    ) -> Result<Self, MfError> {
        let w = width.max(1);
        let h = height.max(1);
        let dxgi_device: IDXGIDevice = device
            .cast()
            .map_err(|err| map_win_err("cast IDXGIDevice", err))?;
        // SAFETY: Walks live D3D11 device -> adapter -> IDXGIFactory2 hierarchy to create HWND swapchain.
        let factory: IDXGIFactory2 = unsafe {
            let adapter = dxgi_device
                .GetAdapter()
                .map_err(|err| map_win_err("GetAdapter", err))?;
            adapter
                .GetParent()
                .map_err(|err| map_win_err("GetParent(IDXGIFactory2)", err))?
        };
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: w,
            Height: h,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            ..Default::default()
        };
        let hwnd = HWND(hwnd_raw as *mut c_void);
        // SAFETY: Caller guarantees `hwnd_raw` is a live child window owned by this process.
        let swapchain = unsafe { factory.CreateSwapChainForHwnd(device, hwnd, &desc, None, None) }
            .map_err(|err| map_win_err("CreateSwapChainForHwnd", err))?;
        let rtv = create_backbuffer_rtv(device, &swapchain)?;
        Ok(Self {
            monitor_name,
            width: w,
            height: h,
            rtv,
            swapchain,
        })
    }
}

fn create_backbuffer_rtv(
    device: &ID3D11Device,
    swapchain: &IDXGISwapChain1,
) -> Result<ID3D11RenderTargetView, MfError> {
    // SAFETY: Fetches buffer 0 of the freshly created swapchain and binds its RTV.
    let backbuffer: ID3D11Texture2D = unsafe { swapchain.GetBuffer(0) }
        .map_err(|err| map_win_err("swapchain.GetBuffer(0)", err))?;
    let mut rtv: Option<ID3D11RenderTargetView> = None;
    // SAFETY: Passing None creates a default RTV matching DXGI_FORMAT_B8G8R8A8_UNORM backbuffer.
    unsafe {
        device
            .CreateRenderTargetView(&backbuffer, None, Some(&mut rtv))
            .map_err(|err| map_win_err("CreateRenderTargetView", err))?;
    }
    rtv.ok_or_else(|| MfError::Other("backbuffer RTV was null".into()))
}

fn create_nv12_srv(
    device: &ID3D11Device,
    texture: &ID3D11Texture2D,
    format: DXGI_FORMAT,
    array_size: u32,
    subresource_index: u32,
) -> Result<ID3D11ShaderResourceView, MfError> {
    let mut desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ..Default::default()
    };
    if array_size > 1 {
        desc.ViewDimension =
            windows::Win32::Graphics::Direct3D::D3D_SRV_DIMENSION(D3D11_SRV_DIM_TEXTURE2DARRAY);
        desc.Anonymous.Texture2DArray.MostDetailedMip = 0;
        desc.Anonymous.Texture2DArray.MipLevels = 1;
        desc.Anonymous.Texture2DArray.FirstArraySlice = subresource_index;
        desc.Anonymous.Texture2DArray.ArraySize = 1;
    } else {
        desc.ViewDimension =
            windows::Win32::Graphics::Direct3D::D3D_SRV_DIMENSION(D3D11_SRV_DIM_TEXTURE2D);
        desc.Anonymous.Texture2D.MostDetailedMip = 0;
        desc.Anonymous.Texture2D.MipLevels = 1;
    }
    let mut srv: Option<ID3D11ShaderResourceView> = None;
    // SAFETY: Valid D3D11_SHADER_RESOURCE_VIEW_DESC targeting plane Y (R8) or UV (R8G8) of NV12 texture.
    unsafe {
        device
            .CreateShaderResourceView(texture, Some(&desc), Some(&mut srv))
            .map_err(|err| map_win_err("CreateShaderResourceView(NV12)", err))?;
    }
    srv.ok_or_else(|| MfError::Other("NV12 SRV was null".into()))
}

fn create_staging_nv12(
    device: &ID3D11Device,
    width: u32,
    height: u32,
) -> Result<
    (
        ID3D11Texture2D,
        ID3D11ShaderResourceView,
        ID3D11ShaderResourceView,
    ),
    MfError,
> {
    let w = (width.max(2) + 1) & !1;
    let h = (height.max(2) + 1) & !1;
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_NV12,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        ..Default::default()
    };
    let mut tex: Option<ID3D11Texture2D> = None;
    // SAFETY: Allocates persistent single-slice VRAM NV12 texture for GPU-to-GPU CopySubresourceRegion.
    unsafe {
        device
            .CreateTexture2D(&desc, None, Some(&mut tex))
            .map_err(|err| map_win_err("CreateTexture2D(staging NV12)", err))?;
    }
    let tex = tex.ok_or_else(|| MfError::Other("staging NV12 texture was null".into()))?;
    let y_srv = create_nv12_srv(device, &tex, DXGI_FORMAT_R8_UNORM, 1, 0)?;
    let uv_srv = create_nv12_srv(device, &tex, DXGI_FORMAT_R8G8_UNORM, 1, 0)?;
    Ok((tex, y_srv, uv_srv))
}

/// Reconciles unreliable Windows 10 Media Foundation container frame rates (e.g. MKV/WebM reporting 13fps for 25fps).
pub fn reconcile_mf_fps(
    container_ext: &str,
    mf_fps: u32,
    sample_duration_hns: Option<i64>,
    probed_fps: Option<u32>,
) -> (u32, bool) {
    let clamped_mf = mf_fps.clamp(1, 240);
    let sample_fps = sample_duration_hns
        .filter(|&d| d > 0 && d <= 10_000_000)
        .map(|d| (10_000_000.0 / d as f64).round().clamp(1.0, 240.0) as u32);
    let is_suspect_container = matches!(
        container_ext.to_ascii_lowercase().as_str(),
        "webm" | "mkv" | "mka"
    );
    if let Some(p) = probed_fps.filter(|&v| v > 0 && v <= 240) {
        if is_suspect_container || clamped_mf.abs_diff(p) > 2 {
            return (p, p != clamped_mf);
        }
    }
    if let Some(sf) = sample_fps {
        if is_suspect_container || clamped_mf.abs_diff(sf) > 2 {
            return (sf, sf != clamped_mf);
        }
    }
    (clamped_mf, false)
}

#[derive(Debug, Clone, Copy)]
struct VideoMediaMeta {
    width: u32,
    height: u32,
    aperture_offset: (u32, u32),
    pixel_aspect: (u32, u32),
    fps: u32,
    yuv: YuvMetadata,
}

/// Extracts `(offset_x, offset_y, width, height)` from a 16-byte `MFVideoArea` aperture blob.
///
/// Each `MFOffset` stores `[fract: u16, value: i16]` in little-endian layout.
pub fn extract_visible_aperture(blob: &[u8], coded_w: u32, coded_h: u32) -> (u32, u32, u32, u32) {
    if blob.len() < 16 {
        return (0, 0, coded_w, coded_h);
    }
    let off_x = i16::from_le_bytes([blob[2], blob[3]]);
    let off_y = i16::from_le_bytes([blob[6], blob[7]]);
    let cx = i32::from_le_bytes([blob[8], blob[9], blob[10], blob[11]]);
    let cy = i32::from_le_bytes([blob[12], blob[13], blob[14], blob[15]]);
    if off_x < 0 || off_y < 0 || cx < 2 || cy < 2 {
        return (0, 0, coded_w, coded_h);
    }
    let (ox, oy, w, h) = (off_x as u32, off_y as u32, cx as u32, cy as u32);
    if ox.checked_add(w).is_some_and(|r| r <= coded_w)
        && oy.checked_add(h).is_some_and(|b| b <= coded_h)
    {
        (ox, oy, w, h)
    } else {
        (0, 0, coded_w, coded_h)
    }
}

/// Extracts visible `(width, height)` from a 16-byte `MFVideoArea` aperture blob when valid.
pub fn extract_visible_aperture_size(blob: &[u8], coded_w: u32, coded_h: u32) -> (u32, u32) {
    let (_, _, w, h) = extract_visible_aperture(blob, coded_w, coded_h);
    (w, h)
}

/// Converts stored pixel dimensions into display aspect dimensions using `MF_MT_PIXEL_ASPECT_RATIO`.
pub fn compute_display_aspect_size(
    width: u32,
    height: u32,
    par_num: u32,
    par_den: u32,
) -> (u32, u32) {
    let w = width.clamp(1, 16_384);
    let h = height.clamp(1, 16_384);
    if par_num == 0 || par_den == 0 || par_num == par_den {
        return (w, h);
    }
    let ratio = (f64::from(par_num) / f64::from(par_den)).clamp(0.1, 10.0);
    if ratio >= 1.0 {
        (
            (f64::from(w) * ratio).round().clamp(1.0, 16_384.0) as u32,
            h,
        )
    } else {
        (
            w,
            (f64::from(h) / ratio).round().clamp(1.0, 16_384.0) as u32,
        )
    }
}

/// Computes an even-aligned NV12 `D3D11_BOX` `(left, top, right, bottom)` clamped within coded bounds.
pub fn compute_even_nv12_copy_box(
    off_x: u32,
    off_y: u32,
    visible_w: u32,
    visible_h: u32,
    coded_w: u32,
    coded_h: u32,
) -> (u32, u32, u32, u32) {
    let cw = coded_w.max(2) & !1;
    let ch = coded_h.max(2) & !1;
    let left = (off_x & !1).min(cw.saturating_sub(2));
    let top = (off_y & !1).min(ch.saturating_sub(2));
    let avail_w = cw.saturating_sub(left);
    let avail_h = ch.saturating_sub(top);
    let (w, h) = compute_even_nv12_copy_size(visible_w, visible_h, avail_w, avail_h);
    (left, top, left + w, top + h)
}

fn read_media_type_metadata(mt: &IMFMediaType) -> VideoMediaMeta {
    // SAFETY: Queries standard integer and 16-byte `MFVideoArea` attributes on a live video IMFMediaType.
    unsafe {
        let size = mt.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
        let coded_w = ((size >> 32) as u32).max(2);
        let coded_h = ((size & 0xFFFF_FFFF) as u32).max(2);
        let mut ap_buf = [0u8; 16];
        let mut ap_len = 0u32;
        let (off_x, off_y, width, height) = if mt
            .GetBlob(
                &MF_MT_MINIMUM_DISPLAY_APERTURE,
                &mut ap_buf,
                Some(&mut ap_len),
            )
            .is_ok()
        {
            extract_visible_aperture(&ap_buf[..(ap_len as usize).min(16)], coded_w, coded_h)
        } else {
            (0, 0, coded_w, coded_h)
        };
        let par = mt.GetUINT64(&MF_MT_PIXEL_ASPECT_RATIO).unwrap_or(0);
        let par_num = (par >> 32) as u32;
        let par_den = (par & 0xFFFF_FFFF) as u32;
        let pixel_aspect = if par_num > 0 && par_den > 0 {
            (par_num, par_den)
        } else {
            (1, 1)
        };
        let rate = mt.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(0);
        let num = (rate >> 32) as u32;
        let den = (rate & 0xFFFF_FFFF) as u32;
        let fps = if num > 0 && den > 0 {
            ((num as f64) / (den as f64)).round().clamp(1.0, 240.0) as u32
        } else {
            30
        };
        let matrix = mt.GetUINT32(&MF_MT_YUV_MATRIX).unwrap_or(0);
        let nominal = mt.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE).unwrap_or(0);
        let yuv = YuvMetadata {
            is_bt601: matrix == MFVideoTransferMatrix_BT601.0 as u32,
            full_range: nominal == MFNominalRange_Wide.0 as u32,
        };
        VideoMediaMeta {
            width,
            height,
            aperture_offset: (off_x, off_y),
            pixel_aspect,
            fps,
            yuv,
        }
    }
}

/// Converts a Windows filesystem path into a percent-encoded `file:///` URI for Media Foundation.
///
/// Prevents `#`, `%`, `?`, spaces, `&`, brackets, and Vietnamese UTF-8 characters from being
/// misread as URL fragments/escapes by `MFCreateSourceReaderFromURL`.
#[cfg(test)]
pub fn windows_path_to_file_uri(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let (is_unc, body) = if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        (true, rest)
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        (false, rest)
    } else if let Some(rest) = raw.strip_prefix(r"\\") {
        (true, rest)
    } else {
        (false, raw.as_ref())
    };
    let normalized = body.replace('\\', "/");
    let mut uri = String::with_capacity(normalized.len() + 16);
    uri.push_str(if is_unc { "file://" } else { "file:///" });
    let bytes = normalized.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        let is_drive_colon = !is_unc && idx == 1 && b == b':' && bytes[0].is_ascii_alphabetic();
        let unreserved = b.is_ascii_alphanumeric()
            || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/')
            || is_drive_colon;
        if unreserved {
            uri.push(b as char);
        } else {
            uri.push('%');
            let hex = b"0123456789ABCDEF";
            uri.push(hex[(b >> 4) as usize] as char);
            uri.push(hex[(b & 0x0F) as usize] as char);
        }
    }
    uri
}

fn open_source_reader(
    path: &Path,
    manager: &IMFDXGIDeviceManager,
) -> Result<(IMFSourceReader, VideoMediaMeta), MfError> {
    let mut attrs = None;
    // SAFETY: Creates IMFAttributes bag for hardware-accelerated DXGI-backed SourceReader.
    unsafe {
        MFCreateAttributes(&mut attrs, 2).map_err(|err| map_win_err("MFCreateAttributes", err))?;
    }
    let attrs = attrs.ok_or_else(|| MfError::Other("MFCreateAttributes returned null".into()))?;
    // SAFETY: Binds DXGI device manager and enables hardware video decoder transforms.
    unsafe {
        attrs
            .SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, manager)
            .map_err(|err| map_win_err("SetUnknown(D3D_MANAGER)", err))?;
        attrs
            .SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)
            .map_err(|err| map_win_err("SetUINT32(ENABLE_HW)", err))?;
    }
    let wide: Vec<u16> = path
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `MFCreateFile` opens the raw UTF-16 path directly (bypassing URL parsing so `#`, `%`,
    // `?`, `&`, brackets, and Vietnamese Unicode work reliably). `wide` stays alive during the call.
    let byte_stream = unsafe {
        MFCreateFile(
            MF_ACCESSMODE_READ,
            MF_OPENMODE_FAIL_IF_NOT_EXIST,
            MF_FILEFLAGS_NONE,
            PCWSTR(wide.as_ptr()),
        )
    }
    .map_err(|err| map_win_err("MFCreateFile", err))?;
    // SAFETY: Creates hardware-backed SourceReader directly from `byte_stream`.
    let reader = unsafe { MFCreateSourceReaderFromByteStream(&byte_stream, &attrs) }
        .map_err(|err| map_win_err("MFCreateSourceReaderFromByteStream", err))?;

    // SAFETY: Requests NV12 video output without CPU RGB conversion.
    let req_mt =
        unsafe { MFCreateMediaType() }.map_err(|err| map_win_err("MFCreateMediaType", err))?;
    unsafe {
        req_mt
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(|err| map_win_err("SetGUID(MAJOR_TYPE)", err))?;
        req_mt
            .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
            .map_err(|err| map_win_err("SetGUID(NV12)", err))?;
        reader
            .SetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, None, &req_mt)
            .map_err(|err| {
                if err.code().0 == 0xC00D_5212u32 as i32 {
                    MfError::Other(
                        "SetCurrentMediaType(NV12): 0xC00D5212 (missing Windows HEVC/codec extension); falling back to ffmpeg-pipe"
                            .into(),
                    )
                } else {
                    map_win_err("SetCurrentMediaType(NV12)", err)
                }
            })?;
    }
    // SAFETY: Reads back negotiated output media type for real resolution, FPS, and YUV color metadata.
    let actual_mt =
        unsafe { reader.GetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32) }
            .map_err(|err| map_win_err("GetCurrentMediaType", err))?;
    let meta = read_media_type_metadata(&actual_mt);
    Ok((reader, meta))
}

/// Computes safe even NV12 copy dimensions bounded by both visible and coded surface sizes.
pub fn compute_even_nv12_copy_size(
    visible_w: u32,
    visible_h: u32,
    coded_w: u32,
    coded_h: u32,
) -> (u32, u32) {
    (
        visible_w.min(coded_w).max(2) & !1,
        visible_h.min(coded_h).max(2) & !1,
    )
}

/// Returns whether the direct zero-copy SRV cache should be cleared before lookup.
pub fn should_reset_srv_cache(cached_tex_ptr: usize, new_tex_ptr: usize) -> bool {
    cached_tex_ptr != new_tex_ptr
}

/// Hardware Media Foundation decoder outputting D3D11 NV12 SRVs with zero CPU readback.
/// Field order guarantees `IMFSourceReader` drops before SRVs/textures and `IMFDXGIDeviceManager`.
struct MfZeroCopyDecoder {
    source_reader: Option<IMFSourceReader>,
    current_sample: Option<IMFSample>,
    direct_y_srv: Option<ID3D11ShaderResourceView>,
    direct_uv_srv: Option<ID3D11ShaderResourceView>,
    direct_srv_cache_tex: usize,
    direct_srv_cache: HashMap<u32, (ID3D11ShaderResourceView, ID3D11ShaderResourceView)>,
    active_is_direct: bool,
    staging: Option<(
        ID3D11Texture2D,
        ID3D11ShaderResourceView,
        ID3D11ShaderResourceView,
    )>,
    staging_size: (u32, u32),
    dxgi_manager: IMFDXGIDeviceManager,
    pub width: u32,
    pub height: u32,
    pub aperture_offset: (u32, u32),
    pub pixel_aspect: (u32, u32),
    pub fps: u32,
    container_ext: String,
    fps_reconciled: bool,
    pub yuv: YuvMetadata,
    pub has_frame: bool,
    pub last_pts_hns: Option<i64>,
}

impl MfZeroCopyDecoder {
    fn open(device: &ID3D11Device, path: &Path) -> Result<Self, MfError> {
        let mut reset_token = 0u32;
        let mut manager = None;
        // SAFETY: Creates IMFDXGIDeviceManager bound to our D3D11 hardware device.
        unsafe {
            MFCreateDXGIDeviceManager(&mut reset_token, &mut manager)
                .map_err(|err| map_win_err("MFCreateDXGIDeviceManager", err))?;
        }
        let manager =
            manager.ok_or_else(|| MfError::Other("IMFDXGIDeviceManager was null".into()))?;
        // SAFETY: Resets manager with the live D3D11 device using the returned reset token.
        unsafe {
            manager
                .ResetDevice(device, reset_token)
                .map_err(|err| map_win_err("IMFDXGIDeviceManager::ResetDevice", err))?;
        }
        let (reader, meta) = open_source_reader(path, &manager)?;
        let container_ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();
        Ok(Self {
            source_reader: Some(reader),
            current_sample: None,
            direct_y_srv: None,
            direct_uv_srv: None,
            direct_srv_cache_tex: 0,
            direct_srv_cache: HashMap::new(),
            active_is_direct: false,
            staging: None,
            staging_size: (0, 0),
            dxgi_manager: manager,
            width: meta.width,
            height: meta.height,
            aperture_offset: meta.aperture_offset,
            pixel_aspect: meta.pixel_aspect,
            fps: meta.fps,
            container_ext,
            fps_reconciled: false,
            yuv: meta.yuv,
            has_frame: false,
            last_pts_hns: None,
        })
    }

    fn seek_to_start(&mut self) -> Result<(), MfError> {
        let Some(ref reader) = self.source_reader else {
            return Err(MfError::Other("source reader dropped".into()));
        };
        let mut pos = PROPVARIANT::default();
        // SAFETY: Initializes VT_I8 = 0 PROPVARIANT matching GUID_NULL (100ns presentation timeline).
        unsafe {
            (*pos.Anonymous.Anonymous).vt = VT_I8;
            (*pos.Anonymous.Anonymous).Anonymous.hVal = 0;
            reader
                .SetCurrentPosition(&GUID::zeroed(), &pos)
                .map_err(|err| map_win_err("SetCurrentPosition(0)", err))?;
        }
        self.last_pts_hns = None;
        Ok(())
    }

    fn release_sample_refs(&mut self) {
        self.direct_y_srv = None;
        self.direct_uv_srv = None;
        self.current_sample = None;
    }

    fn clear_direct_srv_cache(&mut self) {
        self.direct_srv_cache.clear();
        self.direct_srv_cache_tex = 0;
    }

    fn get_or_create_direct_srvs(
        &mut self,
        device: &ID3D11Device,
        tex: &ID3D11Texture2D,
        array_size: u32,
        subresource: u32,
    ) -> Option<(ID3D11ShaderResourceView, ID3D11ShaderResourceView)> {
        let tex_ptr = tex.as_raw() as usize;
        if array_size > 1 {
            if should_reset_srv_cache(self.direct_srv_cache_tex, tex_ptr) {
                self.direct_srv_cache.clear();
                self.direct_srv_cache_tex = tex_ptr;
            }
            if let Some((y, uv)) = self.direct_srv_cache.get(&subresource) {
                return Some((y.clone(), uv.clone()));
            }
        }
        let y_srv =
            create_nv12_srv(device, tex, DXGI_FORMAT_R8_UNORM, array_size, subresource).ok()?;
        let uv_srv =
            create_nv12_srv(device, tex, DXGI_FORMAT_R8G8_UNORM, array_size, subresource).ok()?;
        if array_size > 1 && self.direct_srv_cache.len() < 32 {
            self.direct_srv_cache
                .insert(subresource, (y_srv.clone(), uv_srv.clone()));
        }
        Some((y_srv, uv_srv))
    }

    fn copy_sample_to_staging_nv12(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        tex: &ID3D11Texture2D,
        subresource: u32,
        coded_w: u32,
        coded_h: u32,
    ) -> Result<(), MfError> {
        let (left, top, right, bottom) = compute_even_nv12_copy_box(
            self.aperture_offset.0,
            self.aperture_offset.1,
            self.width,
            self.height,
            coded_w,
            coded_h,
        );
        let (copy_w, copy_h) = (right - left, bottom - top);
        if self.staging.is_none() || self.staging_size != (copy_w, copy_h) {
            self.staging = Some(create_staging_nv12(device, copy_w, copy_h)?);
            self.staging_size = (copy_w, copy_h);
        }
        if let Some((ref dst, _, _)) = self.staging {
            let src_box = D3D11_BOX {
                left,
                top,
                front: 0,
                right,
                bottom,
                back: 1,
            };
            // SAFETY: GPU-to-GPU copy inside VRAM from decoded NV12 subresource into persistent SRV texture.
            unsafe {
                context.CopySubresourceRegion(dst, 0, 0, 0, 0, tex, subresource, Some(&src_box));
            }
        }
        Ok(())
    }

    fn bind_sample_nv12(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        sample: IMFSample,
    ) -> Result<(&'static str, u32, u32, u32), MfError> {
        self.release_sample_refs();
        // SAFETY: Queries buffer 0 for IMFDXGIBuffer to verify zero-copy GPU-resident NV12 output.
        let buffer = unsafe { sample.GetBufferByIndex(0) }
            .map_err(|err| map_win_err("GetBufferByIndex(0)", err))?;
        let dxgi_buf: IMFDXGIBuffer = buffer.cast().map_err(|_| {
            MfError::Other("MF sample lacked IMFDXGIBuffer (software memory); falling back".into())
        })?;
        // SAFETY: Retrieves backing ID3D11Texture2D and array subresource slice owned by the sample.
        let (tex, subresource) = unsafe {
            let mut raw_tex: Option<ID3D11Texture2D> = None;
            dxgi_buf
                .GetResource(
                    &ID3D11Texture2D::IID,
                    (&mut raw_tex as *mut Option<ID3D11Texture2D>).cast(),
                )
                .map_err(|err| map_win_err("IMFDXGIBuffer::GetResource", err))?;
            let tex = raw_tex
                .ok_or_else(|| MfError::Other("IMFDXGIBuffer::GetResource returned null".into()))?;
            let idx = dxgi_buf
                .GetSubresourceIndex()
                .map_err(|err| map_win_err("GetSubresourceIndex", err))?;
            (tex, idx)
        };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: Reads texture description into initialized stack struct.
        unsafe { tex.GetDesc(&mut desc) };
        if desc.Format != DXGI_FORMAT_NV12 {
            return Err(MfError::Other(format!(
                "unexpected DXGI surface format {:?}; expected NV12",
                desc.Format
            )));
        }

        let has_srv = (desc.BindFlags & D3D11_BIND_SHADER_RESOURCE.0 as u32) != 0;
        let matches_visible = self.aperture_offset == (0, 0)
            && desc.Width == self.width
            && desc.Height == self.height;
        if has_srv && matches_visible {
            if let Some((y_srv, uv_srv)) =
                self.get_or_create_direct_srvs(device, &tex, desc.ArraySize, subresource)
            {
                self.direct_y_srv = Some(y_srv);
                self.direct_uv_srv = Some(uv_srv);
                self.current_sample = Some(sample);
                self.active_is_direct = true;
                self.has_frame = true;
                return Ok(("zero-copy-direct", desc.Width, desc.Height, desc.ArraySize));
            }
        }

        self.copy_sample_to_staging_nv12(
            device,
            context,
            &tex,
            subresource,
            desc.Width,
            desc.Height,
        )?;
        self.active_is_direct = false;
        self.has_frame = true;
        Ok(("gpu-copy-nv12", desc.Width, desc.Height, desc.ArraySize))
    }

    fn refresh_media_type(&mut self) {
        let Some(ref reader) = self.source_reader else {
            return;
        };
        // SAFETY: Reads updated output media type after `MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED`.
        if let Ok(mt) =
            unsafe { reader.GetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32) }
        {
            let meta = read_media_type_metadata(&mt);
            self.width = meta.width;
            self.height = meta.height;
            self.aperture_offset = meta.aperture_offset;
            self.pixel_aspect = meta.pixel_aspect;
            self.fps = meta.fps;
            self.yuv = meta.yuv;
            self.fps_reconciled = false;
            self.clear_direct_srv_cache();
            self.staging = None;
            self.staging_size = (0, 0);
        }
    }

    fn read_next_frame(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        upload_gpu: bool,
    ) -> Result<DecodedMfFrame, MfError> {
        for attempt in 0..4 {
            let reader = self
                .source_reader
                .as_ref()
                .ok_or_else(|| MfError::Other("source reader dropped".into()))?;
            let mut flags = 0u32;
            let mut timestamp = 0i64;
            let mut sample: Option<IMFSample> = None;
            // SAFETY: Synchronous ReadSample on first video stream; outputs populated by MF.
            unsafe {
                reader
                    .ReadSample(
                        MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                        0,
                        None,
                        Some(&mut flags),
                        Some(&mut timestamp),
                        Some(&mut sample),
                    )
                    .map_err(|err| map_win_err("IMFSourceReader::ReadSample", err))?;
            }
            if (flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32) != 0 {
                self.refresh_media_type();
            }
            if (flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
                if attempt < 2 {
                    self.seek_to_start()?;
                    continue;
                }
                return Err(MfError::Other(
                    "MF stream ended repeatedly after seek".into(),
                ));
            }
            let Some(sample) = sample else {
                continue;
            };
            if !self.fps_reconciled {
                // SAFETY: Reads optional 100ns duration from the live decoded sample.
                let dur = unsafe { sample.GetSampleDuration().ok() };
                let (next_fps, changed) =
                    reconcile_mf_fps(&self.container_ext, self.fps, dur, None);
                if changed {
                    tracing::warn!(
                        ext = %self.container_ext,
                        mf_fps = self.fps,
                        sample_fps = next_fps,
                        "reconciled unreliable MF_MT_FRAME_RATE from sample duration"
                    );
                    self.fps = next_fps;
                }
                self.fps_reconciled = true;
            }
            if !upload_gpu && self.has_frame {
                return Ok(DecodedMfFrame {
                    pts_hns: timestamp,
                    mode: if self.active_is_direct {
                        "zero-copy-direct-skip"
                    } else {
                        "gpu-copy-nv12-skip"
                    },
                    coded_width: self.width,
                    coded_height: self.height,
                    array_size: 1,
                });
            }
            let (mode, coded_width, coded_height, array_size) =
                self.bind_sample_nv12(device, context, sample)?;
            return Ok(DecodedMfFrame {
                pts_hns: timestamp,
                mode,
                coded_width,
                coded_height,
                array_size,
            });
        }
        Err(MfError::Other(
            "MF returned no video sample after retries".into(),
        ))
    }

    fn active_srvs(
        &self,
    ) -> (
        Option<ID3D11ShaderResourceView>,
        Option<ID3D11ShaderResourceView>,
    ) {
        if self.active_is_direct {
            (self.direct_y_srv.clone(), self.direct_uv_srv.clone())
        } else if let Some((_, ref y, ref uv)) = self.staging {
            (Some(y.clone()), Some(uv.clone()))
        } else {
            (None, None)
        }
    }

    fn keep_last_frame_release_sample(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
    ) {
        // On direct zero-copy path, copy the active frame once to VRAM staging so IMFSample
        // can be freed during deep pause without blacking out the desktop.
        if self.active_is_direct {
            if let Some(sample) = self.current_sample.take() {
                if let Some((tex, idx)) = extract_sample_dxgi_texture(&sample) {
                    let (cw, ch) = compute_even_nv12_copy_size(
                        self.width,
                        self.height,
                        self.width,
                        self.height,
                    );
                    if self.staging.is_none() || self.staging_size != (cw, ch) {
                        self.staging = create_staging_nv12(device, cw, ch).ok();
                        self.staging_size = if self.staging.is_some() {
                            (cw, ch)
                        } else {
                            (0, 0)
                        };
                    }
                    if let Some((ref dst, _, _)) = self.staging {
                        let src_box = D3D11_BOX {
                            left: 0,
                            top: 0,
                            front: 0,
                            right: cw,
                            bottom: ch,
                            back: 1,
                        };
                        // SAFETY: Single VRAM-to-VRAM copy preserves visible frame across deep pause.
                        unsafe {
                            context.CopySubresourceRegion(
                                dst,
                                0,
                                0,
                                0,
                                0,
                                &tex,
                                idx,
                                Some(&src_box),
                            );
                        }
                        self.active_is_direct = false;
                    }
                }
            }
        }
        self.release_sample_refs();
        self.clear_direct_srv_cache();
    }

    #[allow(dead_code)]
    fn _keep_manager_alive(&self) -> &IMFDXGIDeviceManager {
        &self.dxgi_manager
    }
}

fn extract_sample_dxgi_texture(sample: &IMFSample) -> Option<(ID3D11Texture2D, u32)> {
    // SAFETY: Queries IMFDXGIBuffer on a live MF sample to retrieve its backing D3D11 texture.
    unsafe {
        let buffer = sample.GetBufferByIndex(0).ok()?;
        let dxgi_buf = buffer.cast::<IMFDXGIBuffer>().ok()?;
        let mut raw_tex: Option<ID3D11Texture2D> = None;
        dxgi_buf
            .GetResource(
                &ID3D11Texture2D::IID,
                (&mut raw_tex as *mut Option<ID3D11Texture2D>).cast(),
            )
            .ok()?;
        let idx = dxgi_buf.GetSubresourceIndex().unwrap_or(0);
        raw_tex.map(|t| (t, idx))
    }
}

struct D3d11StaticRenderer {
    _texture: ID3D11Texture2D,
    srv: ID3D11ShaderResourceView,
    width: u32,
    height: u32,
}

impl D3d11StaticRenderer {
    fn upload(
        device: &ID3D11Device,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Result<Self, MfError> {
        let Some(pitch) = width.checked_mul(4) else {
            return Err(MfError::Other("RGBA pitch overflow".into()));
        };
        let Some(expected) = (pitch as usize).checked_mul(height as usize) else {
            return Err(MfError::Other("RGBA buffer size overflow".into()));
        };
        if width == 0 || height == 0 || width > 16384 || height > 16384 || rgba.len() < expected {
            return Err(MfError::Other(
                "invalid RGBA image dimensions or buffer".into(),
            ));
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: rgba.as_ptr().cast::<c_void>(),
            SysMemPitch: pitch,
            SysMemSlicePitch: 0,
        };
        let mut tex: Option<ID3D11Texture2D> = None;
        let mut srv: Option<ID3D11ShaderResourceView> = None;
        // SAFETY: `rgba` is validated to hold at least width*height*4 bytes for synchronous upload.
        unsafe {
            device
                .CreateTexture2D(&desc, Some(&init), Some(&mut tex))
                .map_err(|err| map_win_err("CreateTexture2D(RGBA)", err))?;
            let tex_ref = tex
                .as_ref()
                .ok_or_else(|| MfError::Other("RGBA texture null".into()))?;
            device
                .CreateShaderResourceView(tex_ref, None, Some(&mut srv))
                .map_err(|err| map_win_err("CreateShaderResourceView(RGBA)", err))?;
        }
        let texture = tex.ok_or_else(|| MfError::Other("RGBA texture was null".into()))?;
        let srv = srv.ok_or_else(|| MfError::Other("RGBA SRV was null".into()))?;
        Ok(Self {
            _texture: texture,
            srv,
            width,
            height,
        })
    }
}

/// Native D3D11 + Media Foundation host replacing both `wgpu` and `ffmpeg.exe` for video & images.
/// Drop order is strict: video decoder -> static texture -> swapchains -> D3D11 context -> MF -> COM.
pub struct D3d11WallpaperHost {
    decoder: Option<MfZeroCopyDecoder>,
    static_image: Option<D3d11StaticRenderer>,
    swapchains: Vec<D3d11Swapchain>,
    gpu: D3d11Context,
    _mf: MfGuard,
    _com: ComGuard,
}

impl D3d11WallpaperHost {
    #[allow(dead_code)]
    pub fn init(targets: &[(String, usize, u32, u32)]) -> Result<Self, MfError> {
        Self::init_with_preference(targets, "auto")
    }

    pub fn init_with_preference(
        targets: &[(String, usize, u32, u32)],
        gpu_preference: &str,
    ) -> Result<Self, MfError> {
        let com = ComGuard::init_mta()?;
        let mf = MfGuard::startup()?;
        let gpu = D3d11Context::new_with_preference(gpu_preference)?;
        let mut swapchains = Vec::with_capacity(targets.len());
        for (name, hwnd, w, h) in targets {
            swapchains.push(D3d11Swapchain::create(
                &gpu.device,
                name.clone(),
                *hwnd,
                *w,
                *h,
            )?);
        }
        Ok(Self {
            decoder: None,
            static_image: None,
            swapchains,
            gpu,
            _mf: mf,
            _com: com,
        })
    }

    pub fn open_video(&mut self, path: &Path) -> Result<(u32, u32, u32, YuvMetadata), MfError> {
        self.static_image = None;
        self.decoder = None;
        let dec = MfZeroCopyDecoder::open(&self.gpu.device, path)?;
        let info = (dec.width, dec.height, dec.fps, dec.yuv);
        self.decoder = Some(dec);
        Ok(info)
    }

    pub fn set_fps_hint(&mut self, probed_fps: Option<u32>) -> u32 {
        if let Some(ref mut dec) = self.decoder {
            let (next_fps, changed) =
                reconcile_mf_fps(&dec.container_ext, dec.fps, None, probed_fps);
            if changed {
                tracing::warn!(
                    ext = %dec.container_ext,
                    mf_fps = dec.fps,
                    probed_fps = next_fps,
                    "overriding unreliable MF_MT_FRAME_RATE with probed container FPS"
                );
                dec.fps = next_fps;
                dec.fps_reconciled = true;
            }
            return dec.fps;
        }
        probed_fps.unwrap_or(30)
    }

    pub fn upload_image(&mut self, width: u32, height: u32, rgba: &[u8]) -> Result<(), MfError> {
        self.decoder = None;
        let img = D3d11StaticRenderer::upload(&self.gpu.device, width, height, rgba)?;
        self.static_image = Some(img);
        Ok(())
    }

    pub fn release_video_sample_for_pause(&mut self) {
        if let Some(ref mut dec) = self.decoder {
            dec.keep_last_frame_release_sample(&self.gpu.device, &self.gpu.context);
        }
    }

    pub fn step_video_frame(&mut self) -> Result<DecodedMfFrame, MfError> {
        self.step_video_frame_ex(true)
    }

    pub fn step_video_frame_ex(&mut self, upload_gpu: bool) -> Result<DecodedMfFrame, MfError> {
        let Some(ref mut dec) = self.decoder else {
            return Err(MfError::Other("no active MF video decoder".into()));
        };
        dec.read_next_frame(&self.gpu.device, &self.gpu.context, upload_gpu)
    }

    pub fn video_last_pts(&self) -> Option<i64> {
        self.decoder.as_ref().and_then(|d| d.last_pts_hns)
    }

    pub fn video_fps(&self) -> Option<u32> {
        self.decoder.as_ref().map(|d| d.fps)
    }

    pub fn set_video_last_pts(&mut self, pts_hns: i64) {
        if let Some(ref mut dec) = self.decoder {
            dec.last_pts_hns = Some(pts_hns);
        }
    }

    pub fn has_renderable_media(&self) -> bool {
        self.decoder.as_ref().is_some_and(|d| d.has_frame) || self.static_image.is_some()
    }

    pub fn render_all(&self, params: PostProcessParams, fit: FitMode) -> Result<(), MfError> {
        let (is_nv12, yuv, tex_size, display_size, y_srv, uv_srv, rgba_srv) =
            if let Some(ref dec) = self.decoder {
                if !dec.has_frame {
                    return Ok(());
                }
                let (y, uv) = dec.active_srvs();
                let dar_size = compute_display_aspect_size(
                    dec.width,
                    dec.height,
                    dec.pixel_aspect.0,
                    dec.pixel_aspect.1,
                );
                (
                    true,
                    dec.yuv,
                    (dec.width, dec.height),
                    dar_size,
                    y,
                    uv,
                    None,
                )
            } else if let Some(ref img) = self.static_image {
                (
                    false,
                    YuvMetadata::default(),
                    (img.width, img.height),
                    (img.width, img.height),
                    None,
                    None,
                    Some(img.srv.clone()),
                )
            } else {
                return Ok(());
            };

        let srv_slots = [y_srv, uv_srv, rgba_srv];
        // Never draw a black frame over the desktop when NV12 SRVs are temporarily unavailable.
        if is_nv12 && (srv_slots[0].is_none() || srv_slots[1].is_none()) {
            return Ok(());
        }
        if !is_nv12 && srv_slots[2].is_none() {
            return Ok(());
        }

        for sc in &self.swapchains {
            let uv_a =
                compute_fit_uv_transform(display_size.0, display_size.1, sc.width, sc.height, fit);
            self.gpu.draw_post_pass(
                &sc.rtv, sc.width, sc.height, uv_a, params, is_nv12, yuv, tex_size, &srv_slots,
            )?;
            // SAFETY: Presents the rendered frame to the child HWND swapchain.
            let hr = unsafe { sc.swapchain.Present(0, DXGI_PRESENT(0)) };
            if is_device_removed_hr(hr.0) {
                return Err(MfError::DeviceRemoved {
                    hr: hr.0,
                    context: "IDXGISwapChain1::Present".into(),
                });
            }
            if hr.0 < 0 {
                tracing::warn!(hr = %format!("0x{:08X}", hr.0), "IDXGISwapChain1::Present failed");
            }
        }
        Ok(())
    }
}

/// Summary printed by `--probe-mf <video> --bench-secs N` (offscreen RT, no `WorkerW`/pipe).
#[derive(Debug, Clone)]
pub struct MfBenchSummary {
    pub path: String,
    pub mode: &'static str,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub array_size: u32,
    pub decoded_frames: u32,
    pub uploaded_frames: u32,
    pub skipped_frames: u32,
    pub elapsed: Duration,
    pub mean_luma: f32,
}

/// Paced headless MF+D3D11 benchmark rendering into an offscreen 1080p RT (no `WorkerW` or pipe).
pub fn bench_mf_headless(
    path: &Path,
    secs: u64,
    speed: f32,
    cap_fps: u32,
    pause_secs: u64,
) -> Result<MfBenchSummary, MfError> {
    let com = ComGuard::init_mta()?;
    let mf = MfGuard::startup()?;
    let gpu = D3d11Context::new_with_preference("auto")?;
    let mut decoder = MfZeroCopyDecoder::open(&gpu.device, path)?;
    let (rt_w, rt_h) = (1920u32, 1080u32);
    let (_rt, rtv, _staging) = create_readback_target(&gpu.device, rt_w, rt_h)?;
    let uv_a = compute_fit_uv_transform(decoder.width, decoder.height, rt_w, rt_h, FitMode::Fill);
    let params = PostProcessParams::default();
    let deadline = Instant::now() + Duration::from_secs(secs.max(1));
    let started = Instant::now();
    let mut decoded = 0u32;
    let mut uploaded = 0u32;
    let mut skipped = 0u32;
    let mut last_mode = "unknown";
    let mut array_size = 0u32;
    let mut last_presented: Option<Instant> = None;
    let mut next_frame_at = Instant::now();

    while Instant::now() < deadline {
        let now = Instant::now();
        if now < next_frame_at {
            std::thread::sleep((next_frame_at - now).min(Duration::from_millis(5)));
            continue;
        }
        let prev_pts = decoder.last_pts_hns;
        let do_present = should_present_frame(last_presented, now, cap_fps.max(1), false);
        let frame = decoder.read_next_frame(&gpu.device, &gpu.context, do_present)?;
        decoder.last_pts_hns = Some(frame.pts_hns);
        let delay = compute_hns_frame_delay(prev_pts, frame.pts_hns, speed, decoder.fps);
        next_frame_at = now + delay;
        decoded = decoded.saturating_add(1);
        last_mode = frame.mode;
        if do_present {
            array_size = frame.array_size;
            let (y_srv, uv_srv) = decoder.active_srvs();
            gpu.draw_post_pass(
                &rtv,
                rt_w,
                rt_h,
                uv_a,
                params,
                true,
                decoder.yuv,
                (decoder.width, decoder.height),
                &[y_srv, uv_srv, None],
            )?;
            last_presented = Some(now);
            uploaded = uploaded.saturating_add(1);
        } else {
            skipped = skipped.saturating_add(1);
        }
    }
    let elapsed = started.elapsed();
    let (y_srv, uv_srv) = decoder.active_srvs();
    let (_r, _g, _b, mean_luma) = gpu.render_mean_rgb(
        true,
        decoder.yuv,
        (decoder.width, decoder.height),
        &[y_srv, uv_srv, None],
        params,
        FitMode::Fill,
    )?;
    if pause_secs > 0 {
        decoder.keep_last_frame_release_sample(&gpu.device, &gpu.context);
        eprintln!("BENCH_PHASE=deep_pause secs={pause_secs}");
        std::thread::sleep(Duration::from_secs(pause_secs));
    }
    let summary = MfBenchSummary {
        path: path.display().to_string(),
        mode: last_mode,
        width: decoder.width,
        height: decoder.height,
        fps: decoder.fps,
        array_size,
        decoded_frames: decoded,
        uploaded_frames: uploaded,
        skipped_frames: skipped,
        elapsed,
        mean_luma,
    };
    drop(decoder);
    drop(gpu);
    drop(mf);
    drop(com);
    Ok(summary)
}

/// Headless Media Foundation + D3D11 probe (`--probe-mf <video_path>`): never touches `WorkerW`.
pub fn probe_mf_headless(path: &Path, max_frames: u32) -> Result<MfProbeSummary, MfError> {
    let com = ComGuard::init_mta()?;
    let mf = MfGuard::startup()?;
    let gpu = D3d11Context::new_with_preference("auto")?;
    let mut decoder = MfZeroCopyDecoder::open(&gpu.device, path)?;
    let target = max_frames.max(1);
    let started = Instant::now();
    let mut decoded = 0u32;
    let mut last_mode = "unknown";
    let mut coded_size = (0u32, 0u32);
    let mut array_size = 0u32;
    for _ in 0..target {
        let frame = decoder.read_next_frame(&gpu.device, &gpu.context, true)?;
        last_mode = frame.mode;
        coded_size = (frame.coded_width, frame.coded_height);
        array_size = frame.array_size;
        decoded = decoded.saturating_add(1);
    }
    let elapsed = started.elapsed();
    let (y_srv, uv_srv) = decoder.active_srvs();
    let (mr, mg, mb, mean_luma) = gpu.render_mean_rgb(
        true,
        decoder.yuv,
        (decoder.width, decoder.height),
        &[y_srv, uv_srv, None],
        PostProcessParams::default(),
        FitMode::Fill,
    )?;
    let summary = MfProbeSummary {
        path: path.display().to_string(),
        mode: last_mode,
        width: decoder.width,
        height: decoder.height,
        coded_width: coded_size.0,
        coded_height: coded_size.1,
        array_size,
        fps: decoder.fps,
        yuv: decoder.yuv,
        decoded_frames: decoded,
        elapsed,
        mean_rgb: (mr, mg, mb),
        mean_luma,
    };
    drop(decoder);
    drop(gpu);
    drop(mf);
    drop(com);
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn post_pass_hlsl_compiles_with_d3dcompile() {
        let vs = compile_hlsl_blob(b"vs_main\0", b"vs_5_0\0");
        assert!(vs.is_ok(), "vs_main compile failed: {vs:?}");
        let ps = compile_hlsl_blob(b"ps_main\0", b"ps_5_0\0");
        assert!(ps.is_ok(), "ps_main compile failed: {ps:?}");
        if let (Ok(v), Ok(p)) = (vs, ps) {
            assert!(!blob_to_bytes(&v).is_empty());
            assert!(!blob_to_bytes(&p).is_empty());
        }
    }

    #[test]
    fn post_pass_hlsl_renders_bright_rgba_and_nv12_without_black_screen() {
        let _com = ComGuard::init_mta().expect("init COM");
        let _mf = MfGuard::startup().expect("init MF");
        let gpu = D3d11Context::new().expect("create D3D11 device");

        // 1. Bright yellow RGBA static image through exact production post_pass.hlsl pipeline.
        let mut rgba = Vec::with_capacity(64 * 64 * 4);
        for _ in 0..(64 * 64) {
            rgba.extend_from_slice(&[240, 220, 40, 255]);
        }
        let static_img = D3d11StaticRenderer::upload(&gpu.device, 64, 64, &rgba).expect("upload");
        let (r, g, b, luma) = gpu
            .render_mean_rgb(
                false,
                YuvMetadata::default(),
                (64, 64),
                &[None, None, Some(static_img.srv)],
                PostProcessParams::default(),
                FitMode::Fill,
            )
            .expect("render RGBA");
        println!("READBACK_RGBA: mean_rgb=({r:.1}, {g:.1}, {b:.1}) mean_luma={luma:.1}");
        assert!(
            luma > 40.0,
            "RGBA post_pass rendered black frame: rgb=({r:.1}, {g:.1}, {b:.1}), luma={luma:.1}"
        );

        // 2. Synthetic bright yellow H.264 MP4 (320x180 -> coded height 192 > display 180).
        let local_ff = std::env::var_os("LOCALAPPDATA")
            .map(|d| std::path::PathBuf::from(d).join(r"Vela\tools\ffmpeg\bin\ffmpeg.exe"));
        let portable_ff = std::path::PathBuf::from(
            r"C:\Users\gitth\Desktop\vela-portable\tools\ffmpeg\bin\ffmpeg.exe",
        );
        let ffmpeg = local_ff
            .filter(|p| p.is_file())
            .or_else(|| portable_ff.is_file().then_some(portable_ff));
        let Some(ffmpeg_exe) = ffmpeg else {
            println!("SKIP_NV12_SYNTH: ffmpeg not found");
            return;
        };

        let dir = std::env::temp_dir().join(format!("vela_d3d11_readback_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir temp");
        let mp4 = dir.join("bright_yellow.mp4");
        let status = std::process::Command::new(&ffmpeg_exe)
            .args([
                "-nostdin",
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "color=c=0xF0DC28:s=320x180:r=25:d=0.5",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(&mp4)
            .status()
            .expect("run ffmpeg");
        assert!(status.success(), "ffmpeg synthetic clip failed");

        let mut dec = MfZeroCopyDecoder::open(&gpu.device, &mp4).expect("open MF");
        let frame = dec
            .read_next_frame(&gpu.device, &gpu.context, true)
            .expect("decode");
        let (y_srv, uv_srv) = dec.active_srvs();
        let (nr, ng, nb, nluma) = gpu
            .render_mean_rgb(
                true,
                dec.yuv,
                (dec.width, dec.height),
                &[y_srv, uv_srv, None],
                PostProcessParams::default(),
                FitMode::Fill,
            )
            .expect("render NV12");
        let _ = std::fs::remove_dir_all(&dir);
        println!(
            "READBACK_NV12: mode={} size={}x{} coded={}x{} mean_rgb=({nr:.1}, {ng:.1}, {nb:.1}) mean_luma={nluma:.1}",
            frame.mode, dec.width, dec.height, frame.coded_width, frame.coded_height
        );
        assert!(
            nluma > 40.0,
            "NV12 post_pass rendered black frame: rgb=({nr:.1}, {ng:.1}, {nb:.1}), luma={nluma:.1}"
        );
    }

    #[test]
    fn classify_dxgi_adapter_type_handles_discrete_igpu_and_warp() {
        use vela_core::probe::ProbeDeviceType;
        assert_eq!(
            classify_dxgi_adapter_type(0x10DE, 12115, false),
            ProbeDeviceType::DiscreteGpu
        );
        assert_eq!(
            classify_dxgi_adapter_type(0x1002, 8192, false),
            ProbeDeviceType::DiscreteGpu
        );
        assert_eq!(
            classify_dxgi_adapter_type(0x8086, 128, false),
            ProbeDeviceType::IntegratedGpu
        );
        assert_eq!(
            classify_dxgi_adapter_type(0x1002, 512, false),
            ProbeDeviceType::IntegratedGpu
        );
        assert_eq!(
            classify_dxgi_adapter_type(0x1414, 0, true),
            ProbeDeviceType::Cpu
        );
        let adapters = enumerate_dxgi_adapters();
        assert!(
            !adapters.is_empty(),
            "expected at least one DXGI adapter on Windows"
        );
    }

    #[test]
    fn r3_mf_eof_loop_skip_copy_and_pause_release_test() {
        let local_ff = std::env::var_os("LOCALAPPDATA")
            .map(|d| std::path::PathBuf::from(d).join(r"Vela\tools\ffmpeg\bin\ffmpeg.exe"));
        let dist_ff = std::path::PathBuf::from(
            r"C:\Users\gitth\Desktop\extension\dist\tools\ffmpeg\bin\ffmpeg.exe",
        );
        let Some(ffmpeg_exe) = local_ff
            .filter(|p| p.is_file())
            .or_else(|| dist_ff.is_file().then_some(dist_ff))
        else {
            println!("SKIP_R3_LOOP: ffmpeg not found");
            return;
        };
        let dir = std::env::temp_dir().join(format!("vela_r3_loop_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir temp");
        let mp4 = dir.join("short.mp4");
        let status = std::process::Command::new(&ffmpeg_exe)
            .args([
                "-nostdin",
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=s=640x360:r=30:d=0.35",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(&mp4)
            .status()
            .expect("ffmpeg");
        assert!(status.success());

        let _com = ComGuard::init_mta().expect("COM");
        let _mf = MfGuard::startup().expect("MF");
        let gpu = D3d11Context::new().expect("D3D11");
        let mut dec = MfZeroCopyDecoder::open(&gpu.device, &mp4).expect("open MF");
        let f0 = dec
            .read_next_frame(&gpu.device, &gpu.context, true)
            .expect("f0");
        let initial_array = f0.array_size;
        for _ in 0..25 {
            let f = dec
                .read_next_frame(&gpu.device, &gpu.context, true)
                .expect("loop frame");
            assert_eq!(f.array_size, initial_array, "EOF loop grew decoder pool");
        }
        let skipped = dec
            .read_next_frame(&gpu.device, &gpu.context, false)
            .expect("skip frame");
        assert!(
            skipped.mode.ends_with("-skip"),
            "expected skip mode without copy/bind, got {}",
            skipped.mode
        );
        dec.keep_last_frame_release_sample(&gpu.device, &gpu.context);
        assert!(dec.current_sample.is_none());
        assert!(dec.direct_srv_cache.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sl_r13_nv12_bounds_120_frame_loop_1frame_clip_and_switch_reset() {
        assert_eq!(compute_even_nv12_copy_size(321, 181, 322, 192), (320, 180));
        assert_eq!(compute_even_nv12_copy_size(1, 1, 1, 1), (2, 2));
        assert_eq!(compute_even_nv12_copy_size(0, 0, 1920, 1080), (2, 2));
        assert_eq!(
            compute_even_nv12_copy_size(3840, 400, 3840, 416),
            (3840, 400)
        );
        assert!(should_reset_srv_cache(0x1000, 0x2000));
        assert!(!should_reset_srv_cache(0x1000, 0x1000));

        let dist_ff = std::path::PathBuf::from(
            r"C:\Users\gitth\Desktop\extension\dist\tools\ffmpeg\bin\ffmpeg.exe",
        );
        if !dist_ff.is_file() {
            return;
        }
        struct TempDirGuard(std::path::PathBuf);
        impl Drop for TempDirGuard {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let guard = TempDirGuard(
            std::env::temp_dir().join(format!("vela_sl_r13_mf_{}", std::process::id())),
        );
        let _ = std::fs::remove_dir_all(&guard.0);
        std::fs::create_dir_all(&guard.0).expect("mkdir temp");

        let short_mp4 = guard.0.join("loop_short.mp4");
        let one_frame_mp4 = guard.0.join("one_frame.mp4");
        let wide_mp4 = guard.0.join("ultrawide.mp4");
        let gen = |vf: &str, frames: &str, out: &Path| {
            let mut cmd = std::process::Command::new(&dist_ff);
            cmd.args([
                "-nostdin",
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                vf,
                "-frames:v",
                frames,
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(out)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
            assert!(cmd.status().expect("run ffmpeg").success());
        };
        gen("testsrc2=s=320x180:r=30:d=0.4", "10", &short_mp4);
        gen("color=c=0x40A0E0:s=320x180:r=30:d=0.1", "1", &one_frame_mp4);
        gen("color=c=0xE08040:s=640x68:r=30:d=0.2", "4", &wide_mp4);

        let _com = ComGuard::init_mta().expect("COM");
        let _mf = MfGuard::startup().expect("MF");
        let gpu = D3d11Context::new().expect("D3D11");

        // 1. 120-frame EOF loop stays bounded in direct_srv_cache and pool array_size.
        let mut dec = MfZeroCopyDecoder::open(&gpu.device, &short_mp4).expect("open short");
        for _ in 0..120 {
            let _ = dec
                .read_next_frame(&gpu.device, &gpu.context, true)
                .expect("120 loop frame");
            assert!(dec.direct_srv_cache.len() <= 32);
        }
        // 2. Deep pause -> Resume keeps valid frame without stale cache.
        dec.keep_last_frame_release_sample(&gpu.device, &gpu.context);
        assert!(dec.direct_srv_cache.is_empty());
        assert!(dec.current_sample.is_none());
        let resumed = dec
            .read_next_frame(&gpu.device, &gpu.context, true)
            .expect("resume frame");
        assert!(resumed.coded_width >= 320);

        // 3. 1-frame clip loops cleanly without infinite spin (or returns honest error).
        let mut one = MfZeroCopyDecoder::open(&gpu.device, &one_frame_mp4).expect("open 1f");
        let _ = one
            .read_next_frame(&gpu.device, &gpu.context, true)
            .expect("1f 0");
        for _ in 0..5 {
            let _ = one.read_next_frame(&gpu.device, &gpu.context, true);
        }

        // 4. Switch to ultrawide clip resets decoder/staging cleanly (no dirty resolution carryover).
        drop(one);
        drop(dec);
        let mut wide = MfZeroCopyDecoder::open(&gpu.device, &wide_mp4).expect("open wide");
        let wf = wide
            .read_next_frame(&gpu.device, &gpu.context, true)
            .expect("wide frame");
        assert_eq!((wide.width, wide.height), (640, 68));
        assert!(wf.coded_width >= 640);
        assert!(D3d11StaticRenderer::upload(&gpu.device, 0, 10, &[]).is_err());
        assert!(D3d11StaticRenderer::upload(&gpu.device, 20_000, 10, &[]).is_err());
    }
}

#[cfg(test)]
mod truth_r4_hlsl_tests {
    use super::*;

    #[allow(clippy::too_many_arguments)]
    fn render_readback_bgra(
        gpu: &D3d11Context,
        w: u32,
        h: u32,
        is_nv12: bool,
        tex_size: (u32, u32),
        srvs: &[Option<ID3D11ShaderResourceView>; 3],
        params: PostProcessParams,
        fit: FitMode,
    ) -> Vec<u8> {
        let (rt, rtv, staging) = create_readback_target(&gpu.device, w, h).expect("rt");
        let uv_a = compute_fit_uv_transform(tex_size.0, tex_size.1, w, h, fit);
        gpu.draw_post_pass(
            &rtv,
            w,
            h,
            uv_a,
            params,
            is_nv12,
            YuvMetadata::default(),
            tex_size,
            srvs,
        )
        .expect("draw_post_pass");
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        // SAFETY: Copies rendered BGRA8 texture to staging and reads packed rows respecting RowPitch.
        unsafe {
            gpu.context.CopyResource(&staging, &rt);
            gpu.context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .expect("map");
            let base = mapped.pData.cast::<u8>();
            let pitch = mapped.RowPitch as usize;
            for y in 0..h as usize {
                let row = std::slice::from_raw_parts(base.add(y * pitch), (w * 4) as usize);
                out.extend_from_slice(row);
            }
            gpu.context.Unmap(&staging, 0);
        }
        out
    }

    fn stats_bgra(px: &[u8], w: u32, h: u32) -> (f64, f64, f64, f64, f64) {
        let n = (w * h) as f64;
        let (mut sum_l, mut sum_c, mut min_l, mut max_l, mut black) =
            (0.0, 0.0, 255.0_f64, 0.0_f64, 0.0);
        for p in px.as_chunks::<4>().0 {
            let (b, g, r) = (f64::from(p[0]), f64::from(p[1]), f64::from(p[2]));
            let l = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            let c = r.max(g).max(b) - r.min(g).min(b);
            sum_l += l;
            sum_c += c;
            min_l = min_l.min(l);
            max_l = max_l.max(l);
            if r < 2.0 && g < 2.0 && b < 2.0 {
                black += 1.0;
            }
        }
        let mut grad = 0.0;
        let mut gcnt = 0.0;
        for y in 0..h as usize {
            for x in 0..(w as usize - 1) {
                let i = (y * w as usize + x) * 4;
                let l0 = 0.2126 * f64::from(px[i + 2])
                    + 0.7152 * f64::from(px[i + 1])
                    + 0.0722 * f64::from(px[i]);
                let l1 = 0.2126 * f64::from(px[i + 6])
                    + 0.7152 * f64::from(px[i + 5])
                    + 0.0722 * f64::from(px[i + 4]);
                grad += (l1 - l0).abs();
                gcnt += 1.0;
            }
        }
        (
            sum_l / n,
            max_l - min_l,
            sum_c / n,
            grad / gcnt,
            black * 100.0 / n,
        )
    }

    #[test]
    fn truth_r4_hlsl_readback_all_inspector_controls_and_fit_modes() {
        let _com = ComGuard::init_mta().expect("init COM");
        let _mf = MfGuard::startup().expect("init MF");
        let gpu = D3d11Context::new().expect("create D3D11 device");

        // 64x64 colorful edge image: dark blue left half, warm orange right half, thin mid-stripe.
        let mut rgba = Vec::with_capacity(64 * 64 * 4);
        for y in 0..64 {
            for x in 0..64 {
                let rgb = if (y / 4 + x / 4) % 2 == 0 && (24..40).contains(&x) {
                    [200u8, 200, 200]
                } else if x < 32 {
                    [45, 75, 145]
                } else {
                    [205, 115, 55]
                };
                rgba.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
        }
        let img = D3d11StaticRenderer::upload(&gpu.device, 64, 64, &rgba).expect("upload");
        let srvs = [None, None, Some(img.srv)];

        let run = |p: PostProcessParams| {
            let px = render_readback_bgra(&gpu, 64, 64, false, (64, 64), &srvs, p, FitMode::Fill);
            stats_bgra(&px, 64, 64)
        };

        let b_low = run(PostProcessParams {
            brightness: -0.3,
            ..Default::default()
        });
        let b_mid = run(PostProcessParams::default());
        let b_high = run(PostProcessParams {
            brightness: 0.3,
            ..Default::default()
        });
        println!(
            "HLSL_BRIGHT: -0.3={:.1} 0.0={:.1} +0.3={:.1}",
            b_low.0, b_mid.0, b_high.0
        );
        assert!(b_low.0 < b_mid.0 - 40.0 && b_high.0 > b_mid.0 + 40.0);

        let c_low = run(PostProcessParams {
            contrast: 0.5,
            ..Default::default()
        });
        let c_high = run(PostProcessParams {
            contrast: 1.5,
            ..Default::default()
        });
        println!(
            "HLSL_CONTRAST_SPREAD: 0.5={:.1} 1.0={:.1} 1.5={:.1}",
            c_low.1, b_mid.1, c_high.1
        );
        assert!(c_low.1 < b_mid.1 && c_high.1 > b_mid.1);

        let s_low = run(PostProcessParams {
            saturation: 0.0,
            ..Default::default()
        });
        let s_high = run(PostProcessParams {
            saturation: 1.8,
            ..Default::default()
        });
        println!(
            "HLSL_SAT_CHROMA: 0.0={:.1} 1.0={:.1} 1.8={:.1}",
            s_low.2, b_mid.2, s_high.2
        );
        assert!(s_low.2 < 1.0 && s_high.2 > b_mid.2 + 20.0);

        let sh_mid = run(PostProcessParams {
            sharpness: 0.5,
            ..Default::default()
        });
        let sh_high = run(PostProcessParams {
            sharpness: 1.0,
            ..Default::default()
        });
        println!(
            "HLSL_CAS_GRAD: 0.0={:.3} 0.5={:.3} 1.0={:.3}",
            b_mid.3, sh_mid.3, sh_high.3
        );
        assert!(sh_mid.3 > b_mid.3 && sh_high.3 > sh_mid.3);

        // FitMode check: 32x64 bright portrait on 64x32 wide target.
        let portrait = vec![200u8; 32 * 64 * 4];
        let pimg = D3d11StaticRenderer::upload(&gpu.device, 32, 64, &portrait).expect("portrait");
        let psrvs = [None, None, Some(pimg.srv)];
        for mode in [
            FitMode::Fill,
            FitMode::Fit,
            FitMode::Stretch,
            FitMode::Center,
        ] {
            let px = render_readback_bgra(
                &gpu,
                64,
                32,
                false,
                (32, 64),
                &psrvs,
                PostProcessParams::default(),
                mode,
            );
            let st = stats_bgra(&px, 64, 32);
            println!(
                "HLSL_FIT[{mode:?}]: luma={:.1} black_pct={:.1}%",
                st.0, st.4
            );
            if matches!(mode, FitMode::Fill | FitMode::Stretch) {
                assert!(st.4 < 1.0, "{mode:?} should not have black bars");
            } else {
                assert!(st.4 > 40.0, "{mode:?} should show pillarbox black bars");
            }
        }
    }

    #[test]
    fn sl_r17_aperture_offset_copy_box_and_pixel_aspect_ratio() {
        use super::{
            compute_display_aspect_size, compute_even_nv12_copy_box, extract_visible_aperture,
        };
        let make_area = |ox: i16, oy: i16, cx: i32, cy: i32| -> [u8; 16] {
            let mut b = [0u8; 16];
            b[2..4].copy_from_slice(&ox.to_le_bytes());
            b[6..8].copy_from_slice(&oy.to_le_bytes());
            b[8..12].copy_from_slice(&cx.to_le_bytes());
            b[12..16].copy_from_slice(&cy.to_le_bytes());
            b
        };
        // Non-zero OffsetX/OffsetY parsed faithfully inside coded bounds.
        assert_eq!(
            extract_visible_aperture(&make_area(16, 12, 640, 360), 704, 400),
            (16, 12, 640, 360)
        );
        // Negative offset, overflow past coded_w, tiny cx, and short blob fall back safely.
        assert_eq!(
            extract_visible_aperture(&make_area(-4, 0, 640, 360), 704, 400),
            (0, 0, 704, 400)
        );
        assert_eq!(
            extract_visible_aperture(&make_area(100, 0, 640, 360), 704, 400),
            (0, 0, 704, 400)
        );
        assert_eq!(
            extract_visible_aperture(&make_area(0, 0, 1, 360), 704, 400),
            (0, 0, 704, 400)
        );
        assert_eq!(
            extract_visible_aperture(&[0u8; 8], 704, 400),
            (0, 0, 704, 400)
        );

        // Even-aligned NV12 D3D11_BOX with odd offset and clamped coded bounds.
        assert_eq!(
            compute_even_nv12_copy_box(15, 11, 640, 360, 704, 400),
            (14, 10, 654, 370)
        );
        assert_eq!(
            compute_even_nv12_copy_box(999, 999, 640, 360, 320, 180),
            (318, 178, 320, 180)
        );
        assert_eq!(
            compute_even_nv12_copy_box(0, 0, 640, 68, 640, 80),
            (0, 0, 640, 68)
        );

        // Anamorphic SAR / pixel aspect ratio math (including 0 and extreme ratios).
        assert_eq!(compute_display_aspect_size(1920, 1080, 1, 1), (1920, 1080));
        assert_eq!(compute_display_aspect_size(1920, 1080, 0, 0), (1920, 1080));
        assert_eq!(compute_display_aspect_size(1920, 1080, 4, 0), (1920, 1080));
        assert_eq!(compute_display_aspect_size(1440, 1080, 4, 3), (1920, 1080));
        assert_eq!(compute_display_aspect_size(720, 480, 32, 27), (853, 480));
        assert_eq!(compute_display_aspect_size(640, 480, 1, 2), (640, 960));
        assert_eq!(
            compute_display_aspect_size(2000, 1000, 1000, 1),
            (16_384, 1000)
        );
        assert_eq!(
            compute_display_aspect_size(1000, 2000, 1, 1000),
            (1000, 16_384)
        );
    }
}
