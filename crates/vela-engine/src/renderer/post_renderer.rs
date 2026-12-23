use std::sync::Arc;
use std::time::Instant;

use vela_core::config::{FitMode, GraphicsConfig, RendererBackend};
use winit::event_loop::OwnedDisplayHandle;
use winit::window::Window;

use crate::media::image::compute_fit_uv_transform;
use crate::media::native_video::YuvMetadata;
use crate::media::playback::{PostProcessParams, POST_PASS_SHADER_SOURCE};
use crate::renderer::{backend_spec, RenderError};

/// Builds ordered `wgpu` backend attempts respecting `graphics.renderer` and crash-guard overrides.
pub fn build_daemon_backend_order(
    renderer: RendererBackend,
    preferred_override: Option<&str>,
) -> Vec<&'static str> {
    let first = match preferred_override {
        Some("dx12_warp") => "dx12_warp",
        Some("vulkan") => "vulkan",
        Some("gl") => "gl",
        Some("dx12") => "dx12",
        _ => match renderer {
            RendererBackend::Vulkan => "vulkan",
            RendererBackend::Gl => "gl",
            RendererBackend::Auto | RendererBackend::Dx12 => "dx12",
        },
    };
    let mut order = Vec::with_capacity(4);
    order.push(first);
    for candidate in ["dx12", "vulkan", "gl", "dx12_warp"] {
        if !order.contains(&candidate) {
            order.push(candidate);
        }
    }
    order
}

/// Packs `(width, height, time_secs, 0.0)` into the 80-byte shared uniform buffer for custom `.wgsl` shaders.
pub fn build_custom_shader_uniforms(width: u32, height: u32, time_secs: f32) -> [u8; 80] {
    let mut bytes = [0u8; 80];
    bytes[0..4].copy_from_slice(&(width.max(1) as f32).to_le_bytes());
    bytes[4..8].copy_from_slice(&(height.max(1) as f32).to_le_bytes());
    let t = if time_secs.is_finite() {
        time_secs.max(0.0)
    } else {
        0.0
    };
    bytes[8..12].copy_from_slice(&t.to_le_bytes());
    bytes
}

pub struct DaemonSurface {
    #[allow(dead_code)]
    pub monitor_name: String,
    pub surface: wgpu::Surface<'static>,
    pub config: wgpu::SurfaceConfiguration,
}

/// Renders RGBA images or NV12 video planes through `post_pass.wgsl` across monitor swapchains.
pub struct MediaGpuRenderer {
    pub adapter_name: String,
    pub resolved_backend: String,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    format: wgpu::TextureFormat,
    bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    uniform_buffer: wgpu::Buffer,
    texture: wgpu::Texture,
    texture_aux: Option<wgpu::Texture>,
    texture_size: (u32, u32),
    texture_is_nv12: bool,
    yuv_metadata: YuvMetadata,
    crossfade: f32,
    custom_shader_active: bool,
    shader_start: Instant,
    bind_group: wgpu::BindGroup,
    pipeline: wgpu::RenderPipeline,
    pub surfaces: Vec<DaemonSurface>,
}

fn create_plane_texture(
    device: &wgpu::Device,
    label: &str,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
) -> (wgpu::Texture, wgpu::TextureView) {
    let size = wgpu::Extent3d {
        width: width.max(1),
        height: height.max(1),
        depth_or_array_layers: 1,
    };
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    (texture, view)
}

fn create_media_texture(
    device: &wgpu::Device,
    width: u32,
    height: u32,
) -> (wgpu::Texture, wgpu::TextureView) {
    create_plane_texture(
        device,
        "vela-media-tex",
        width,
        height,
        wgpu::TextureFormat::Rgba8UnormSrgb,
    )
}

fn build_post_pipeline(
    device: &wgpu::Device,
    bind_group_layout: &wgpu::BindGroupLayout,
    format: wgpu::TextureFormat,
    wgsl_source: &str,
) -> Result<wgpu::RenderPipeline, String> {
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("vela-daemon-shader"),
        source: wgpu::ShaderSource::Wgsl(wgsl_source.into()),
    });
    let info = pollster::block_on(shader.get_compilation_info());
    for msg in info.messages {
        if msg.message_type == wgpu::CompilationMessageType::Error {
            let _ = pollster::block_on(scope.pop());
            return Err(format!("WGSL compile error: {}", msg.message));
        }
    }
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("vela-daemon-pipeline-layout"),
        bind_group_layouts: &[Some(bind_group_layout)],
        immediate_size: 0,
    });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("vela-daemon-pipeline"),
        layout: Some(&layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            buffers: &[],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_main"),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: Some(wgpu::BlendState::REPLACE),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    });
    if let Some(err) = pollster::block_on(scope.pop()) {
        return Err(format!("WGSL pipeline validation error: {err}"));
    }
    Ok(pipeline)
}

fn create_bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    uniform_buffer: &wgpu::Buffer,
    sampler: &wgpu::Sampler,
    view_a: &wgpu::TextureView,
    view_b: &wgpu::TextureView,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("vela-media-bg"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buffer.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::TextureView(view_a),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::TextureView(view_b),
            },
        ],
    })
}

fn try_init_media_backend(
    backend_key: &str,
    display_handle: OwnedDisplayHandle,
    windows: &[(String, Arc<Window>, u32, u32)],
    gpu_preference: &str,
    is_laptop: bool,
) -> Result<MediaGpuRenderer, RenderError> {
    let (backends, force_fallback_adapter) = backend_spec(backend_key);
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends,
        ..wgpu::InstanceDescriptor::new_with_display_handle(Box::new(display_handle))
    });
    let mut raw_surfaces = Vec::with_capacity(windows.len());
    for (name, win, w, h) in windows {
        let surface =
            instance
                .create_surface(Arc::clone(win))
                .map_err(|err| RenderError::SurfaceCreate {
                    backend: backend_key.to_string(),
                    reason: err.to_string(),
                })?;
        raw_surfaces.push((name.clone(), surface, *w, *h));
    }

    let pref = gpu_preference.trim().to_ascii_lowercase();
    let power_preference = match pref.as_str() {
        "low_power" => wgpu::PowerPreference::LowPower,
        "high_performance" => wgpu::PowerPreference::HighPerformance,
        _ if is_laptop => wgpu::PowerPreference::LowPower,
        _ => wgpu::PowerPreference::HighPerformance,
    };
    let wants_name =
        !pref.is_empty() && !matches!(pref.as_str(), "auto" | "low_power" | "high_performance");
    let matched_adapter = if wants_name && !force_fallback_adapter {
        let all = pollster::block_on(instance.enumerate_adapters(backends));
        all.into_iter().find(|a| {
            a.get_info().name.to_ascii_lowercase().contains(&pref)
                && a.is_surface_supported(&raw_surfaces[0].1)
        })
    } else {
        None
    };
    let adapter = match matched_adapter {
        Some(a) => a,
        None => pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference,
            force_fallback_adapter,
            compatible_surface: Some(&raw_surfaces[0].1),
            apply_limit_buckets: false,
        }))
        .map_err(|err| RenderError::AdapterRequest {
            backend: backend_key.to_string(),
            reason: err.to_string(),
        })?,
    };
    let info = adapter.get_info();
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("vela-daemon-device"),
        ..wgpu::DeviceDescriptor::default()
    }))
    .map_err(|err| RenderError::DeviceRequest {
        backend: backend_key.to_string(),
        reason: err.to_string(),
    })?;
    device.on_uncaptured_error(Arc::new(|err| {
        tracing::error!(error = %err, "wgpu uncaptured error");
    }));

    let caps = raw_surfaces[0].1.get_capabilities(&adapter);
    let format = caps
        .formats
        .iter()
        .copied()
        .find(|f| {
            matches!(
                f,
                wgpu::TextureFormat::Bgra8UnormSrgb | wgpu::TextureFormat::Rgba8UnormSrgb
            )
        })
        .or_else(|| caps.formats.first().copied())
        .ok_or_else(|| RenderError::UnsupportedSurfaceFormat {
            backend: backend_key.to_string(),
        })?;

    let mut surfaces = Vec::with_capacity(raw_surfaces.len());
    for (monitor_name, surface, width, height) in raw_surfaces {
        let mon_caps = surface.get_capabilities(&adapter);
        let alpha_mode = mon_caps
            .alpha_modes
            .first()
            .copied()
            .unwrap_or(wgpu::CompositeAlphaMode::Auto);
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width: width.max(1),
            height: height.max(1),
            present_mode: wgpu::PresentMode::Fifo,
            alpha_mode,
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&device, &config);
        surfaces.push(DaemonSurface {
            monitor_name,
            surface,
            config,
        });
    }

    let bind_group_layout = create_post_bind_group_layout(&device);
    let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("vela-media-sampler"),
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        ..Default::default()
    });
    let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("vela-media-uniforms"),
        size: 80,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let (texture, view) = create_media_texture(&device, 2, 2);
    let bind_group = create_bind_group(
        &device,
        &bind_group_layout,
        &uniform_buffer,
        &sampler,
        &view,
        &view,
    );
    let pipeline =
        build_post_pipeline(&device, &bind_group_layout, format, POST_PASS_SHADER_SOURCE).map_err(
            |reason| RenderError::DeviceRequest {
                backend: backend_key.to_string(),
                reason,
            },
        )?;

    Ok(MediaGpuRenderer {
        adapter_name: info.name,
        resolved_backend: backend_key.to_string(),
        device,
        queue,
        format,
        bind_group_layout,
        sampler,
        uniform_buffer,
        texture,
        texture_aux: None,
        texture_size: (2, 2),
        texture_is_nv12: false,
        yuv_metadata: YuvMetadata::default(),
        crossfade: 0.0,
        custom_shader_active: false,
        shader_start: Instant::now(),
        bind_group,
        pipeline,
        surfaces,
    })
}

fn create_post_bind_group_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("vela-media-bgl"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 3,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
        ],
    })
}

impl MediaGpuRenderer {
    pub fn init(
        display_handle: OwnedDisplayHandle,
        windows: &[(String, Arc<Window>, u32, u32)],
        graphics: &GraphicsConfig,
        preferred_override: Option<&str>,
        is_laptop: bool,
    ) -> Result<Self, RenderError> {
        if windows.is_empty() {
            return Err(RenderError::NoMonitors);
        }
        let order = build_daemon_backend_order(graphics.renderer, preferred_override);
        for key in order {
            match try_init_media_backend(
                key,
                display_handle.clone(),
                windows,
                &graphics.gpu_preference,
                is_laptop,
            ) {
                Ok(renderer) => return Ok(renderer),
                Err(err) => {
                    tracing::warn!(backend = %key, error = %err, "daemon backend init failed; trying fallback");
                }
            }
        }
        Err(RenderError::NoCompatibleBackend)
    }

    pub fn set_yuv_metadata(&mut self, yuv: YuvMetadata) {
        self.yuv_metadata = yuv;
    }

    #[allow(dead_code)]
    pub fn is_custom_shader_active(&self) -> bool {
        self.custom_shader_active
    }

    pub fn upload_rgba(&mut self, width: u32, height: u32, rgba: &[u8]) {
        let (w, h) = (width.max(1), height.max(1));
        if self.texture_size != (w, h) || self.texture_is_nv12 {
            let (tex, view) = create_media_texture(&self.device, w, h);
            self.bind_group = create_bind_group(
                &self.device,
                &self.bind_group_layout,
                &self.uniform_buffer,
                &self.sampler,
                &view,
                &view,
            );
            self.texture = tex;
            self.texture_aux = None;
            self.texture_size = (w, h);
            self.texture_is_nv12 = false;
        }
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4 * w),
                rows_per_image: Some(h),
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
    }

    /// Uploads compact NV12 `Y` (`R8Unorm`) and interleaved `UV` (`Rg8Unorm`) planes for GPU conversion.
    pub fn upload_nv12(&mut self, width: u32, height: u32, y_plane: &[u8], uv_plane: &[u8]) {
        let w = width.max(2) & !1;
        let h = height.max(2) & !1;
        let uv_w = w / 2;
        let uv_h = h / 2;
        if self.texture_size != (w, h) || !self.texture_is_nv12 || self.texture_aux.is_none() {
            let (tex_y, view_y) = create_plane_texture(
                &self.device,
                "vela-nv12-y",
                w,
                h,
                wgpu::TextureFormat::R8Unorm,
            );
            let (tex_uv, view_uv) = create_plane_texture(
                &self.device,
                "vela-nv12-uv",
                uv_w,
                uv_h,
                wgpu::TextureFormat::Rg8Unorm,
            );
            self.bind_group = create_bind_group(
                &self.device,
                &self.bind_group_layout,
                &self.uniform_buffer,
                &self.sampler,
                &view_y,
                &view_uv,
            );
            self.texture = tex_y;
            self.texture_aux = Some(tex_uv);
            self.texture_size = (w, h);
            self.texture_is_nv12 = true;
        }
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            y_plane,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w),
                rows_per_image: Some(h),
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        if let Some(ref tex_uv) = self.texture_aux {
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: tex_uv,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                uv_plane,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(uv_w * 2),
                    rows_per_image: Some(uv_h),
                },
                wgpu::Extent3d {
                    width: uv_w,
                    height: uv_h,
                    depth_or_array_layers: 1,
                },
            );
        }
    }

    pub fn try_replace_shader(&mut self, wgsl_source: &str) -> Result<(), String> {
        let next = build_post_pipeline(
            &self.device,
            &self.bind_group_layout,
            self.format,
            wgsl_source,
        )?;
        self.pipeline = next;
        self.custom_shader_active = true;
        self.shader_start = Instant::now();
        Ok(())
    }

    pub fn restore_default_shader(&mut self) {
        if let Ok(next) = build_post_pipeline(
            &self.device,
            &self.bind_group_layout,
            self.format,
            POST_PASS_SHADER_SOURCE,
        ) {
            self.pipeline = next;
            self.custom_shader_active = false;
        }
    }

    pub fn render_all(&mut self, params: PostProcessParams, fit_mode: FitMode) {
        let (media_w, media_h) = self.texture_size;
        let elapsed_secs = self.shader_start.elapsed().as_secs_f32();
        for idx in 0..self.surfaces.len() {
            let (sw, sh) = (
                self.surfaces[idx].config.width,
                self.surfaces[idx].config.height,
            );
            let uniform = if self.custom_shader_active {
                build_custom_shader_uniforms(sw, sh, elapsed_secs)
            } else {
                let uv = compute_fit_uv_transform(media_w, media_h, sw, sh, fit_mode);
                params.to_uniform_bytes_with_yuv(
                    uv,
                    uv,
                    self.crossfade,
                    self.texture_is_nv12,
                    self.texture_size,
                    self.yuv_metadata.is_bt601,
                    self.yuv_metadata.full_range,
                )
            };
            self.queue.write_buffer(&self.uniform_buffer, 0, &uniform);

            let (frame, reconf) = match self.surfaces[idx].surface.get_current_texture() {
                wgpu::CurrentSurfaceTexture::Success(tex) => (tex, false),
                wgpu::CurrentSurfaceTexture::Suboptimal(tex) => (tex, true),
                wgpu::CurrentSurfaceTexture::Lost | wgpu::CurrentSurfaceTexture::Outdated => {
                    self.surfaces[idx]
                        .surface
                        .configure(&self.device, &self.surfaces[idx].config);
                    continue;
                }
                _ => continue,
            };
            let view = frame
                .texture
                .create_view(&wgpu::TextureViewDescriptor::default());
            let mut encoder = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("vela-daemon-encoder"),
                });
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("vela-daemon-pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, &self.bind_group, &[]);
                pass.draw(0..3, 0..1);
            }
            self.queue.submit(std::iter::once(encoder.finish()));
            self.queue.present(frame);
            if reconf {
                self.surfaces[idx]
                    .surface
                    .configure(&self.device, &self.surfaces[idx].config);
            }
        }
    }
}

#[cfg(test)]
mod qa_round4_tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn create_headless_warp_device() -> Option<(wgpu::Device, wgpu::BindGroupLayout)> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::DX12,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            force_fallback_adapter: true,
            compatible_surface: None,
            apply_limit_buckets: false,
        }))
        .ok()?;
        let (device, _queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).ok()?;
        // Match production `try_init_media_backend` (post_renderer.rs:209) so wgpu validation
        // errors are captured instead of panicking via the default error handler.
        device.on_uncaptured_error(Arc::new(|_| {}));
        let bgl = create_post_bind_group_layout(&device);
        Some((device, bgl))
    }

    #[test]
    fn qa_r4_default_wgsl_compiles_and_rejects_bad_syntax_and_huge_source() {
        let Some((device, bgl)) = create_headless_warp_device() else {
            return;
        };
        let fmt = wgpu::TextureFormat::Bgra8UnormSrgb;
        assert!(build_post_pipeline(&device, &bgl, fmt, POST_PASS_SHADER_SOURCE).is_ok());
        assert!(build_post_pipeline(&device, &bgl, fmt, "not valid wgsl @@@ {{{{").is_err());
        let huge = format!(
            "{}\n// {}",
            POST_PASS_SHADER_SOURCE,
            "A".repeat(2 * 1024 * 1024)
        );
        assert!(build_post_pipeline(&device, &bgl, fmt, &huge).is_ok());
    }

    #[test]
    fn qa_r4_bug_025_empty_or_missing_entrypoint_wgsl_passes_compile_check() {
        let Some((device, bgl)) = create_headless_warp_device() else {
            return;
        };
        let errors = Arc::new(AtomicUsize::new(0));
        let err_clone = Arc::clone(&errors);
        device.on_uncaptured_error(Arc::new(move |_| {
            err_clone.fetch_add(1, Ordering::Relaxed);
        }));
        let fmt = wgpu::TextureFormat::Bgra8UnormSrgb;
        // Empty 0-byte WGSL is syntactically valid to Naga -> compilation_info has 0 errors!
        let res = build_post_pipeline(&device, &bgl, fmt, "");
        assert!(
            res.is_err(),
            "expected empty WGSL missing vs_main/fs_main to return Err, got Ok (uncaptured_errors={})",
            errors.load(Ordering::Relaxed)
        );
    }
}

#[cfg(test)]
mod truth_r4_wgsl_tests {
    use super::*;

    #[allow(clippy::too_many_arguments)]
    fn render_wgsl_readback(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        bgl: &wgpu::BindGroupLayout,
        tex_w: u32,
        tex_h: u32,
        rgba: &[u8],
        out_w: u32,
        out_h: u32,
        params: PostProcessParams,
        fit: FitMode,
    ) -> Vec<u8> {
        let fmt = wgpu::TextureFormat::Rgba8UnormSrgb;
        let pipeline =
            build_post_pipeline(device, bgl, fmt, POST_PASS_SHADER_SOURCE).expect("pipe");
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let (src_tex, src_view) = create_media_texture(device, tex_w, tex_h);
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &src_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4 * tex_w),
                rows_per_image: Some(tex_h),
            },
            wgpu::Extent3d {
                width: tex_w,
                height: tex_h,
                depth_or_array_layers: 1,
            },
        );
        let ubuf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("tr4-u"),
            size: 80,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let uv = compute_fit_uv_transform(tex_w, tex_h, out_w, out_h, fit);
        let uniform = params.to_uniform_bytes_full(uv, uv, 0.0, false, (tex_w, tex_h));
        queue.write_buffer(&ubuf, 0, &uniform);
        let bg = create_bind_group(device, bgl, &ubuf, &sampler, &src_view, &src_view);

        let rt = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("tr4-rt"),
            size: wgpu::Extent3d {
                width: out_w,
                height: out_h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: fmt,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let rt_view = rt.create_view(&wgpu::TextureViewDescriptor::default());
        let row_bytes = 4 * out_w;
        let padded_row = row_bytes.div_ceil(256) * 256;
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("tr4-staging"),
            size: u64::from(padded_row) * u64::from(out_h),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &rt_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &bg, &[]);
            pass.draw(0..3, 0..1);
        }
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &rt,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_row),
                    rows_per_image: Some(out_h),
                },
            },
            wgpu::Extent3d {
                width: out_w,
                height: out_h,
                depth_or_array_layers: 1,
            },
        );
        queue.submit(std::iter::once(enc.finish()));
        let slice = staging.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        let _ = device.poll(wgpu::PollType::wait_indefinitely());
        rx.recv().expect("map recv").expect("map ok");
        let mapped = slice.get_mapped_range().expect("mapped range");
        let mut out = Vec::with_capacity((row_bytes * out_h) as usize);
        for y in 0..out_h as usize {
            let start = y * padded_row as usize;
            out.extend_from_slice(&mapped[start..start + row_bytes as usize]);
        }
        drop(mapped);
        staging.unmap();
        out
    }

    fn stats_rgba(px: &[u8], w: u32, h: u32) -> (f64, f64, f64, f64, f64) {
        let n = (w * h) as f64;
        let (mut sum_l, mut sum_c, mut min_l, mut max_l, mut black) =
            (0.0, 0.0, 255.0_f64, 0.0_f64, 0.0);
        for p in px.as_chunks::<4>().0 {
            let (r, g, b) = (f64::from(p[0]), f64::from(p[1]), f64::from(p[2]));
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
                let l0 = 0.2126 * f64::from(px[i])
                    + 0.7152 * f64::from(px[i + 1])
                    + 0.0722 * f64::from(px[i + 2]);
                let l1 = 0.2126 * f64::from(px[i + 4])
                    + 0.7152 * f64::from(px[i + 5])
                    + 0.0722 * f64::from(px[i + 6]);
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

    fn warp_device() -> (wgpu::Device, wgpu::Queue, wgpu::BindGroupLayout) {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::DX12,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            force_fallback_adapter: true,
            compatible_surface: None,
            apply_limit_buckets: false,
        }))
        .expect("adapter");
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
                .expect("device");
        device.on_uncaptured_error(Arc::new(|_| {}));
        let bgl = create_post_bind_group_layout(&device);
        (device, queue, bgl)
    }

    #[test]
    fn truth_r4_wgsl_readback_all_inspector_controls_and_fit_modes() {
        let (device, queue, bgl) = warp_device();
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
        let run = |p: PostProcessParams| {
            let px = render_wgsl_readback(
                &device,
                &queue,
                &bgl,
                64,
                64,
                &rgba,
                64,
                64,
                p,
                FitMode::Fill,
            );
            stats_rgba(&px, 64, 64)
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
            "WGSL_BRIGHT: -0.3={:.1} 0.0={:.1} +0.3={:.1}",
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
            "WGSL_CONTRAST_SPREAD: 0.5={:.1} 1.0={:.1} 1.5={:.1}",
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
            "WGSL_SAT_CHROMA: 0.0={:.1} 1.0={:.1} 1.8={:.1}",
            s_low.2, b_mid.2, s_high.2
        );
        assert!(s_low.2 < 1.5 && s_high.2 > b_mid.2 + 20.0);

        let sh_mid = run(PostProcessParams {
            sharpness: 0.5,
            ..Default::default()
        });
        let sh_high = run(PostProcessParams {
            sharpness: 1.0,
            ..Default::default()
        });
        println!(
            "WGSL_CAS_GRAD: 0.0={:.3} 0.5={:.3} 1.0={:.3}",
            b_mid.3, sh_mid.3, sh_high.3
        );
        assert!(sh_mid.3 > b_mid.3 && sh_high.3 > sh_mid.3);

        let portrait = vec![200u8; 32 * 64 * 4];
        for mode in [
            FitMode::Fill,
            FitMode::Fit,
            FitMode::Stretch,
            FitMode::Center,
        ] {
            let px = render_wgsl_readback(
                &device,
                &queue,
                &bgl,
                32,
                64,
                &portrait,
                64,
                32,
                PostProcessParams::default(),
                mode,
            );
            let st = stats_rgba(&px, 64, 32);
            println!(
                "WGSL_FIT[{mode:?}]: luma={:.1} black_pct={:.1}%",
                st.0, st.4
            );
            if matches!(mode, FitMode::Fill | FitMode::Stretch) {
                assert!(st.4 < 1.0);
            } else {
                assert!(st.4 > 40.0);
            }
        }
    }

    #[test]
    fn truth_r4_custom_wgsl_shader_gets_uv_uniform_instead_of_resolution_and_time() {
        let (device, queue, bgl) = warp_device();
        let own_shader = include_str!("shader.wgsl");
        let pipe = build_post_pipeline(
            &device,
            &bgl,
            wgpu::TextureFormat::Rgba8UnormSrgb,
            own_shader,
        )
        .expect("wgpu accepts subset binding 0");
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor::default());
        let (_, view) = create_media_texture(&device, 2, 2);
        let ubuf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("tr4-s-u"),
            size: 80,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bg = create_bind_group(&device, &bgl, &ubuf, &sampler, &view, &view);
        let draw_once = |bytes: &[u8; 80]| -> Vec<u8> {
            queue.write_buffer(&ubuf, 0, bytes);
            let rt = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("tr4-s-rt"),
                size: wgpu::Extent3d {
                    width: 16,
                    height: 16,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8UnormSrgb,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
                texture_binding_view_dimension: None,
            });
            let rtv = rt.create_view(&wgpu::TextureViewDescriptor::default());
            let staging = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("tr4-s-st"),
                size: 256 * 16,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            {
                let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: None,
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &rtv,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_pipeline(&pipe);
                pass.set_bind_group(0, &bg, &[]);
                pass.draw(0..3, 0..1);
            }
            enc.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo {
                    texture: &rt,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyBufferInfo {
                    buffer: &staging,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(256),
                        rows_per_image: Some(16),
                    },
                },
                wgpu::Extent3d {
                    width: 16,
                    height: 16,
                    depth_or_array_layers: 1,
                },
            );
            queue.submit(std::iter::once(enc.finish()));
            let sl = staging.slice(..);
            let (tx, rx) = std::sync::mpsc::channel();
            sl.map_async(wgpu::MapMode::Read, move |r| {
                let _ = tx.send(r);
            });
            let _ = device.poll(wgpu::PollType::wait_indefinitely());
            rx.recv().expect("recv").expect("ok");
            let mapped = sl.get_mapped_range().expect("map");
            let mut out = Vec::with_capacity(16 * 16 * 4);
            for y in 0..16 {
                out.extend_from_slice(&mapped[y * 256..y * 256 + 64]);
            }
            drop(mapped);
            staging.unmap();
            out
        };
        let bytes_t0 = build_custom_shader_uniforms(16, 16, 0.0);
        let bytes_t1 = build_custom_shader_uniforms(16, 16, 2.5);
        let frame_t0 = draw_once(&bytes_t0);
        let frame_t1 = draw_once(&bytes_t1);

        let diff_t0_t1: u64 = frame_t0
            .iter()
            .zip(&frame_t1)
            .map(|(a, b)| u64::from(a.abs_diff(*b)))
            .sum();
        assert!(
            diff_t0_t1 > 0,
            "expected custom shader uniform (resolution, time) to animate frame (diff={diff_t0_t1})"
        );
        assert_eq!(
            build_daemon_backend_order(RendererBackend::Gl, None)[0],
            "gl"
        );
        assert_eq!(
            build_daemon_backend_order(RendererBackend::Auto, Some("dx12_warp"))[0],
            "dx12_warp"
        );
    }
}
