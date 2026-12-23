#![allow(clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};

use vela_core::config::{GraphicsConfig, RendererBackend};
use vela_core::probe::{
    enumerate_adapters, is_cache_valid, select_adapter, to_cached_probe, AdapterCandidate,
    ProbeBackend, ProbeDeviceType,
};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir")
        .parent()
        .expect("workspace root")
        .to_path_buf()
}

fn read_src(rel: &str) -> String {
    let path = workspace_root().join(rel);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("failed reading {}: {e}", path.display()))
}

fn try_headless_device(backend: wgpu::Backends, force_fallback: bool) -> Result<String, String> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: backend,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        force_fallback_adapter: force_fallback,
        compatible_surface: None,
        apply_limit_buckets: false,
    }))
    .map_err(|e| format!("request_adapter: {e}"))?;
    let info = adapter.get_info();
    let (_device, _queue) =
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
            .map_err(|e| format!("request_device: {e}"))?;
    Ok(format!(
        "{} | backend={:?} | type={:?} | vendor=0x{:04X} device=0x{:04X} | driver={}",
        info.name, info.backend, info.device_type, info.vendor, info.device, info.driver_info
    ))
}

#[test]
fn truth_r2_wgpu_backends_available_and_device_init_on_host() {
    let candidates = enumerate_adapters();
    assert!(!candidates.is_empty(), "expected at least 1 wgpu adapter");

    for (label, backends, warp) in [
        ("dx12", wgpu::Backends::DX12, false),
        ("vulkan", wgpu::Backends::VULKAN, false),
        ("gl", wgpu::Backends::GL, false),
        ("dx12_warp", wgpu::Backends::DX12, true),
    ] {
        let res = try_headless_device(backends, warp);
        println!("HEADLESS_WGPU[{label}] => {res:?}");
        if matches!(label, "dx12" | "vulkan" | "dx12_warp") {
            assert!(
                res.is_ok(),
                "expected {label} headless device to init: {res:?}"
            );
        }
    }
}

#[test]
fn truth_r2_probe_select_adapter_honors_renderer_and_gpu_pref() {
    let candidates = vec![
        AdapterCandidate {
            name: "Intel Iris Xe".to_string(),
            vendor_id: 0x8086,
            device_id: 0x9A49,
            device_type: ProbeDeviceType::IntegratedGpu,
            backend: ProbeBackend::Dx12,
            driver_info: "31.0".to_string(),
        },
        AdapterCandidate {
            name: "RTX 3060".to_string(),
            vendor_id: 0x10DE,
            device_id: 0x2503,
            device_type: ProbeDeviceType::DiscreteGpu,
            backend: ProbeBackend::Dx12,
            driver_info: "".to_string(),
        },
        AdapterCandidate {
            name: "RTX 3060".to_string(),
            vendor_id: 0x10DE,
            device_id: 0x2503,
            device_type: ProbeDeviceType::DiscreteGpu,
            backend: ProbeBackend::Vulkan,
            driver_info: "560.94".to_string(),
        },
        AdapterCandidate {
            name: "RTX 3060/PCIe/SSE2".to_string(),
            vendor_id: 0x10DE,
            device_id: 0x0000,
            device_type: ProbeDeviceType::Other,
            backend: ProbeBackend::Gl,
            driver_info: "4.6.0".to_string(),
        },
    ];

    for (renderer, expected) in [
        (RendererBackend::Auto, "dx12"),
        (RendererBackend::Dx12, "dx12"),
        (RendererBackend::Vulkan, "vulkan"),
        (RendererBackend::Gl, "gl"),
    ] {
        let cfg = GraphicsConfig {
            renderer,
            gpu_preference: "high_performance".to_string(),
            cached_probe: None,
        };
        let sel = select_adapter(&candidates, &cfg, false, Some(32768), Some(12288))
            .expect("selection exists");
        assert_eq!(sel.resolved_backend, expected);
        assert!(!sel.used_fallback);
    }

    let low_power = GraphicsConfig {
        renderer: RendererBackend::Auto,
        gpu_preference: "low_power".to_string(),
        cached_probe: None,
    };
    let sel_lp =
        select_adapter(&candidates, &low_power, false, None, None).expect("low_power selection");
    assert_eq!(sel_lp.candidate.name, "Intel Iris Xe");

    let by_name = GraphicsConfig {
        renderer: RendererBackend::Auto,
        gpu_preference: "3060/PCIe".to_string(),
        cached_probe: None,
    };
    let sel_name =
        select_adapter(&candidates, &by_name, true, None, None).expect("name match selection");
    assert_eq!(sel_name.resolved_backend, "gl");

    let cached = to_cached_probe(&sel_lp);
    assert!(is_cache_valid(&cached, &candidates));
}

#[test]
fn truth_r2_engine_ignores_graphics_renderer_in_gpu_init() {
    let post = read_src("crates/vela-engine/src/renderer/post_renderer.rs");
    let rmod = read_src("crates/vela-engine/src/renderer/mod.rs");
    let daemon = read_src("crates/vela-engine/src/daemon.rs");

    let post_accepts_renderer = post.contains("RendererBackend") || post.contains("GraphicsConfig");
    let post_hardcodes_dx12_vk =
        post.contains(r#"DAEMON_BACKEND_ORDER: [&str; 2] = ["dx12", "vulkan"]"#);
    let rmod_uses_default = rmod.contains("let graphics = GraphicsConfig::default();");
    let daemon_routes_renderer = daemon.contains("prefers_wgpu_renderer(");

    assert!(
        post_accepts_renderer && !post_hardcodes_dx12_vk && !rmod_uses_default && daemon_routes_renderer,
        "TRUTH-001: graphics.renderer must flow into MediaGpuRenderer::init, renderer::build_backend_order, and daemon routing"
    );
}

#[test]
fn truth_r2_engine_ignores_gpu_preference_and_cached_probe() {
    let mut gpu_pref_hits = 0usize;
    let mut cached_probe_hits = 0usize;
    let files = [
        "crates/vela-engine/src/daemon.rs",
        "crates/vela-engine/src/renderer/mod.rs",
        "crates/vela-engine/src/renderer/post_renderer.rs",
        "crates/vela-engine/src/platform/windows/d3d11_mf.rs",
    ];
    for f in files {
        let content = read_src(f);
        gpu_pref_hits += content.matches("gpu_preference").count();
        cached_probe_hits += content.matches("cached_probe").count();
    }
    assert!(
        gpu_pref_hits > 0 && cached_probe_hits > 0,
        "TRUTH-002: vela-engine must read/write gpu_preference ({gpu_pref_hits}) and cached_probe ({cached_probe_hits})"
    );
}

#[test]
fn truth_r2_reload_config_does_not_switch_video_backend_live() {
    let daemon = read_src("crates/vela-engine/src/daemon.rs");
    let start = daemon
        .find("fn apply_reloaded_config(")
        .expect("apply_reloaded_config exists");
    let slice = &daemon[start..(start + 1500).min(daemon.len())];
    let switches_backend = slice.contains("video_backend")
        && slice.contains("hwaccel_mode")
        && slice.contains("pending_reactivate_source");
    assert!(
        switches_backend,
        "TRUTH-003: apply_reloaded_config must queue re-activation when video_backend/hwaccel_mode/renderer changes"
    );
}

#[test]
fn truth_r2_ui_never_sends_ipc_set_sharpness() {
    let ipc = read_src("crates/vela-core/src/ipc.rs");
    let ui_state = read_src("crates/vela-ui/src/state.rs");
    assert!(
        ipc.contains("Legacy IPC shorthand alias of `UpdatePlaybackParams`")
            && ui_state.contains("UpdatePlaybackParams"),
        "TRUTH-004: SetSharpness must be documented as a retained IPC alias while UI uses UpdatePlaybackParams"
    );
}

#[test]
fn truth_r2_state_backend_label_lies_on_init_and_hides_hwaccel_fallback() {
    let daemon = read_src("crates/vela-engine/src/daemon.rs");
    let video = read_src("crates/vela-engine/src/media/video.rs");
    let sets_label_from_crash_state =
        daemon.contains("active_backend: crash_state.active_backend.clone()");
    let auto_eq_d3d11va =
        daemon.contains("!matches!(self.config.performance.hwaccel_mode, HwAccelMode::Sw)");
    let reports_cpu_fallback = video.contains("format_ffmpeg_backend_label")
        && video.contains("ffmpeg-pipe (sw fallback)")
        && daemon.contains("worker.active_backend()");
    assert!(
        !sets_label_from_crash_state && !auto_eq_d3d11va && reports_cpu_fallback,
        "TRUTH-005: initial EngineState.active_backend must be empty before GPU init, Auto vs D3d11va distinct, and fallback reported"
    );
}
