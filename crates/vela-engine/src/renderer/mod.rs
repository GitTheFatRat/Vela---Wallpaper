pub mod post_renderer;

use std::sync::Arc;

use thiserror::Error;
use vela_core::config::GraphicsConfig;
use vela_core::probe::{enumerate_adapters, fallback_backends_after, select_adapter};
use winit::event_loop::OwnedDisplayHandle;
use winit::window::Window;

const SHADER_SOURCE: &str = include_str!("shader.wgsl");

#[derive(Debug, Error)]
pub enum RenderError {
    #[error("no monitors available for surface creation")]
    NoMonitors,

    #[error("no compatible graphics adapter found for any fallback backend")]
    NoCompatibleBackend,

    #[error("surface creation failed for backend '{backend}': {reason}")]
    SurfaceCreate { backend: String, reason: String },

    #[error("adapter request failed for backend '{backend}': {reason}")]
    AdapterRequest { backend: String, reason: String },

    #[error("device request failed for backend '{backend}': {reason}")]
    DeviceRequest { backend: String, reason: String },

    #[error("surface format unsupported for backend '{backend}'")]
    UnsupportedSurfaceFormat { backend: String },
}

pub struct MonitorSurface {
    pub monitor_name: String,
    pub surface: wgpu::Surface<'static>,
    pub config: wgpu::SurfaceConfiguration,
    pub frames_rendered: u64,
}

pub struct GpuContext {
    pub adapter_name: String,
    pub resolved_backend: String,
    pub used_fallback: bool,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub pipeline: wgpu::RenderPipeline,
    pub bind_group: wgpu::BindGroup,
    pub uniform_buffer: wgpu::Buffer,
    pub surfaces: Vec<MonitorSurface>,
}

/// Packs `(width, height, time_secs, 0.0)` into a 16-byte little-endian uniform payload.
pub fn build_uniform_bytes(width: u32, height: u32, time_secs: f32) -> [u8; 16] {
    let w = width.clamp(1, post_renderer::MAX_TEXTURE_DIM) as f32;
    let h = height.clamp(1, post_renderer::MAX_TEXTURE_DIM) as f32;
    let t = post_renderer::wrap_shader_time_f64(f64::from(time_secs));
    let mut bytes = [0u8; 16];
    bytes[0..4].copy_from_slice(&w.to_le_bytes());
    bytes[4..8].copy_from_slice(&h.to_le_bytes());
    bytes[8..12].copy_from_slice(&t.to_le_bytes());
    bytes[12..16].copy_from_slice(&0.0f32.to_le_bytes());
    bytes
}

pub(crate) fn backend_spec(key: &str) -> (wgpu::Backends, bool) {
    match key {
        "dx12" => (wgpu::Backends::DX12, false),
        "vulkan" => (wgpu::Backends::VULKAN, false),
        "gl" => (wgpu::Backends::GL, false),
        "dx12_warp" => (wgpu::Backends::DX12, true),
        _ => (wgpu::Backends::DX12, false),
    }
}

pub(crate) fn build_backend_order(
    graphics: &GraphicsConfig,
    is_laptop: bool,
) -> (Vec<String>, bool) {
    let candidates = enumerate_adapters();
    if let Some(selection) = select_adapter(&candidates, graphics, is_laptop, None, None) {
        let mut order = Vec::with_capacity(4);
        order.push(selection.resolved_backend.clone());
        for next in fallback_backends_after(&selection.resolved_backend) {
            if !order.iter().any(|existing| existing == next) {
                order.push(next.to_string());
            }
        }
        return (order, selection.used_fallback);
    }

    (
        vec![
            "dx12".to_string(),
            "vulkan".to_string(),
            "gl".to_string(),
            "dx12_warp".to_string(),
        ],
        true,
    )
}

fn create_pipeline_bundle(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
) -> (wgpu::RenderPipeline, wgpu::BindGroup, wgpu::Buffer) {
    let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("vela-poc-uniforms"),
        size: 16,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("vela-poc-bind-group-layout"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }],
    });

    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("vela-poc-bind-group"),
        layout: &bind_group_layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: uniform_buffer.as_entire_binding(),
        }],
    });

    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("vela-poc-shader"),
        source: wgpu::ShaderSource::Wgsl(SHADER_SOURCE.into()),
    });
    let info = pollster::block_on(shader.get_compilation_info());
    for msg in info.messages {
        tracing::error!(
            msg_type = ?msg.message_type,
            location = ?msg.location,
            "{}",
            msg.message
        );
    }

    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("vela-poc-pipeline-layout"),
        bind_group_layouts: &[Some(&bind_group_layout)],
        immediate_size: 0,
    });

    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("vela-poc-pipeline"),
        layout: Some(&pipeline_layout),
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

    (pipeline, bind_group, uniform_buffer)
}

fn try_init_backend(
    backend_key: &str,
    display_handle: OwnedDisplayHandle,
    windows: &[(String, Arc<Window>, u32, u32)],
    used_fallback: bool,
) -> Result<GpuContext, RenderError> {
    let (backends, force_fallback_adapter) = backend_spec(backend_key);
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends,
        ..wgpu::InstanceDescriptor::new_with_display_handle(Box::new(display_handle))
    });

    let mut raw_surfaces = Vec::with_capacity(windows.len());
    for (name, window, width, height) in windows {
        let surface = instance.create_surface(Arc::clone(window)).map_err(|err| {
            RenderError::SurfaceCreate {
                backend: backend_key.to_string(),
                reason: err.to_string(),
            }
        })?;
        raw_surfaces.push((name.clone(), surface, *width, *height));
    }

    let first_surface = &raw_surfaces[0].1;
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        force_fallback_adapter,
        compatible_surface: Some(first_surface),
        apply_limit_buckets: false,
    }))
    .map_err(|err| RenderError::AdapterRequest {
        backend: backend_key.to_string(),
        reason: err.to_string(),
    })?;

    let info = adapter.get_info();
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("vela-poc-device"),
        ..wgpu::DeviceDescriptor::default()
    }))
    .map_err(|err| RenderError::DeviceRequest {
        backend: backend_key.to_string(),
        reason: err.to_string(),
    })?;
    device.on_uncaptured_error(Arc::new(|err| {
        tracing::error!(error = %err, "wgpu uncaptured error");
    }));

    let caps = first_surface.get_capabilities(&adapter);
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
            present_mode: wgpu::PresentMode::AutoVsync,
            alpha_mode,
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&device, &config);
        surfaces.push(MonitorSurface {
            monitor_name,
            surface,
            config,
            frames_rendered: 0,
        });
    }

    let (pipeline, bind_group, uniform_buffer) = create_pipeline_bundle(&device, format);
    Ok(GpuContext {
        adapter_name: info.name,
        resolved_backend: backend_key.to_string(),
        used_fallback,
        device,
        queue,
        pipeline,
        bind_group,
        uniform_buffer,
        surfaces,
    })
}

/// Initializes `wgpu` using `vela-core::probe` ordering and `fallback_backends_after()`.
pub fn init_gpu_context(
    display_handle: OwnedDisplayHandle,
    windows: &[(String, Arc<Window>, u32, u32)],
    graphics: &GraphicsConfig,
    is_laptop: bool,
) -> Result<GpuContext, RenderError> {
    if windows.is_empty() {
        return Err(RenderError::NoMonitors);
    }

    let (order, initial_fallback) = build_backend_order(graphics, is_laptop);
    for (attempt, backend_key) in order.iter().enumerate() {
        let is_fallback = initial_fallback || attempt > 0;
        match try_init_backend(backend_key, display_handle.clone(), windows, is_fallback) {
            Ok(ctx) => return Ok(ctx),
            Err(err) => {
                tracing::warn!(backend = %backend_key, error = %err, "backend init failed; trying fallback");
            }
        }
    }

    Err(RenderError::NoCompatibleBackend)
}

impl GpuContext {
    /// Returns `(monitor_name, width, height)` for each configured swapchain.
    pub fn surface_sizes(&self) -> Vec<(String, u32, u32)> {
        self.surfaces
            .iter()
            .map(|s| (s.monitor_name.clone(), s.config.width, s.config.height))
            .collect()
    }

    /// Reconfigures an existing independent monitor swapchain to new physical dimensions.
    pub fn reconfigure_surface(&mut self, index: usize, width: u32, height: u32) {
        if let Some(surface) = self.surfaces.get_mut(index) {
            surface.config.width = width.max(1);
            surface.config.height = height.max(1);
            surface.surface.configure(&self.device, &surface.config);
        }
    }

    /// Renders one frame for every independent monitor swapchain.
    pub fn render_all(&mut self, time_secs: f32) {
        for idx in 0..self.surfaces.len() {
            let (width, height) = (
                self.surfaces[idx].config.width,
                self.surfaces[idx].config.height,
            );
            let uniforms = build_uniform_bytes(width, height, time_secs);
            self.queue.write_buffer(&self.uniform_buffer, 0, &uniforms);

            let (frame, reconfigure_after) = match self.surfaces[idx].surface.get_current_texture()
            {
                wgpu::CurrentSurfaceTexture::Success(tex) => (tex, false),
                wgpu::CurrentSurfaceTexture::Suboptimal(tex) => (tex, true),
                wgpu::CurrentSurfaceTexture::Lost | wgpu::CurrentSurfaceTexture::Outdated => {
                    self.surfaces[idx]
                        .surface
                        .configure(&self.device, &self.surfaces[idx].config);
                    continue;
                }
                wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                    continue;
                }
                wgpu::CurrentSurfaceTexture::Validation => {
                    tracing::warn!(
                        monitor = %self.surfaces[idx].monitor_name,
                        "surface validation error while acquiring texture"
                    );
                    continue;
                }
            };

            let view = frame
                .texture
                .create_view(&wgpu::TextureViewDescriptor::default());
            let mut encoder = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("vela-poc-encoder"),
                });
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("vela-poc-render-pass"),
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
            if reconfigure_after {
                self.surfaces[idx]
                    .surface
                    .configure(&self.device, &self.surfaces[idx].config);
            }
            self.surfaces[idx].frames_rendered += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uniform_bytes_pack_resolution_and_time() {
        let bytes = build_uniform_bytes(1920, 1080, 2.5);
        assert_eq!(
            f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            1920.0
        );
        assert_eq!(
            f32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
            1080.0
        );
        assert_eq!(
            f32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
            2.5
        );
        assert_eq!(
            f32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]),
            0.0
        );
    }
}
