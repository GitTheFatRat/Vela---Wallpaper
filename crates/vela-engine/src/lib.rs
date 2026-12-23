#[allow(dead_code)]
mod crash_guard;
mod daemon;
mod guard;
mod media;
mod platform;
mod poc_shader;
mod renderer;
#[allow(dead_code)]
mod shell;

use std::sync::atomic::{AtomicBool, Ordering};

use tracing_subscriber::EnvFilter;
use vela_core::config::GraphicsConfig;
use vela_core::probe::{enumerate_adapters, fallback_backends_after, select_adapter};

use crate::platform::desktop::{compute_virtual_span_rect, DesktopBackend};
use crate::platform::windows::workerw::Win32DesktopBackend;

static SELF_HOSTS_UI: AtomicBool = AtomicBool::new(false);

pub(crate) fn self_hosts_ui() -> bool {
    SELF_HOSTS_UI.load(Ordering::Relaxed)
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
}

fn run_probe(use_wgpu: bool) {
    let detected_laptop = platform::windows::power::detect_is_laptop();
    let is_laptop = match detected_laptop {
        Some(value) => value,
        None => {
            tracing::warn!("could not determine battery status; defaulting to desktop profile");
            false
        }
    };

    let ram_mb = platform::windows::system_guard::query_system_memory_mb();
    let vram_mb = platform::windows::d3d11_mf::query_adapter_vram_mb("auto");
    let candidates = if use_wgpu {
        enumerate_adapters()
    } else {
        platform::windows::d3d11_mf::enumerate_dxgi_adapters()
    };
    println!(
        "probe_mode: {}",
        if use_wgpu { "wgpu-all" } else { "dxgi-light" }
    );
    println!("is_laptop: {is_laptop} (raw={detected_laptop:?})");
    println!("system_ram_mb: {ram_mb:?} | primary_vram_mb: {vram_mb:?}");
    println!("adapters found: {}", candidates.len());
    for (idx, adapter) in candidates.iter().enumerate() {
        println!(
            "  [{idx}] {} | backend={} | type={:?} | vendor=0x{:04X} device=0x{:04X} | driver={}",
            adapter.name,
            adapter.resolved_backend_key(),
            adapter.device_type,
            adapter.vendor_id,
            adapter.device_id,
            adapter.driver_info
        );
    }

    match select_adapter(
        &candidates,
        &GraphicsConfig::default(),
        is_laptop,
        ram_mb,
        vram_mb,
    ) {
        Some(sel) => {
            println!(
                "selected: {} | resolved_backend={} | tier={:?} | used_fallback={}",
                sel.candidate.name, sel.resolved_backend, sel.tier, sel.used_fallback
            );
            if let Some(reason) = sel.fallback_reason {
                println!("fallback_reason: {reason}");
            }
            println!(
                "fallback_after({}): {:?}",
                sel.resolved_backend,
                fallback_backends_after(&sel.resolved_backend)
            );
        }
        None => {
            println!("selected: none");
        }
    }
}

fn run_probe_desktop() -> Result<(), Box<dyn std::error::Error>> {
    let backend = Win32DesktopBackend::new();
    let dpi_set = backend.enable_dpi_awareness()?;
    println!("os: {}", std::env::consts::OS);
    println!("dpi_per_monitor_v2_applied: {dpi_set}");

    let monitors = backend.enumerate_monitors()?;
    println!("monitors found: {}", monitors.len());
    for (idx, monitor) in monitors.iter().enumerate() {
        println!(
            "  [{idx}] {} | rect=({}, {}) {}x{} | work=({}, {}) {}x{} | scale={:.2} | primary={}",
            monitor.device_name,
            monitor.x,
            monitor.y,
            monitor.width,
            monitor.height,
            monitor.work_rect.x,
            monitor.work_rect.y,
            monitor.work_rect.width,
            monitor.work_rect.height,
            monitor.dpi_scale,
            monitor.is_primary
        );
    }

    if let Some(span) = compute_virtual_span_rect(&monitors) {
        println!(
            "virtual_span: ({}, {}) {}x{}",
            span.x, span.y, span.width, span.height
        );
    }

    let target = backend.resolve_target()?;
    println!("desktop_topology: {:?}", target.topology);
    println!("  progman:        0x{:X}", target.progman);
    println!("  defview_host:   0x{:X}", target.defview_host);
    println!("  defview:        0x{:X}", target.defview);
    println!("  target_workerw: 0x{:X}", target.workerw);
    Ok(())
}

fn parse_u64_flag(args: &[String], flag: &str) -> Option<u64> {
    let pos = args.iter().position(|a| a == flag)?;
    args.get(pos + 1)?.parse::<u64>().ok()
}

fn parse_f32_flag(args: &[String], flag: &str) -> Option<f32> {
    let pos = args.iter().position(|a| a == flag)?;
    args.get(pos + 1)?.parse::<f32>().ok()
}

fn run_probe_mf(path_str: &str, args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(secs) = parse_u64_flag(args, "--bench-secs") {
        let speed = parse_f32_flag(args, "--speed").unwrap_or(1.0);
        let cap_fps = parse_u64_flag(args, "--cap-fps").unwrap_or(60) as u32;
        let pause_secs = parse_u64_flag(args, "--pause-secs").unwrap_or(0);
        let b = platform::windows::d3d11_mf::bench_mf_headless(
            std::path::Path::new(path_str),
            secs,
            speed,
            cap_fps,
            pause_secs,
        )?;
        let ms = b.elapsed.as_secs_f64() * 1000.0;
        let avg = ms / (b.decoded_frames.max(1) as f64);
        println!(
            "bench: {}x{}@{}fps | speed={speed:.2}x cap={cap_fps} | mode={} array_size={}",
            b.width, b.height, b.fps, b.mode, b.array_size
        );
        println!(
            "decoded={} uploaded={} skipped={} elapsed_ms={ms:.2} avg_ms_per_decode={avg:.2} luma={:.1}",
            b.decoded_frames, b.uploaded_frames, b.skipped_frames, b.mean_luma
        );
        return Ok(());
    }
    let summary =
        platform::windows::d3d11_mf::probe_mf_headless(std::path::Path::new(path_str), 30)?;
    let ms = summary.elapsed.as_secs_f64() * 1000.0;
    let avg = ms / (summary.decoded_frames.max(1) as f64);
    println!("path: {}", summary.path);
    println!("mode: {}", summary.mode);
    println!(
        "size: {}x{} (coded {}x{}, array_size={})",
        summary.width,
        summary.height,
        summary.coded_width,
        summary.coded_height,
        summary.array_size
    );
    println!("fps: {}", summary.fps);
    println!(
        "yuv: matrix={} range={}",
        if summary.yuv.is_bt601 {
            "bt601"
        } else {
            "bt709"
        },
        if summary.yuv.full_range {
            "full"
        } else {
            "limited"
        }
    );
    println!(
        "decoded_frames: {} | elapsed_ms: {:.2} | avg_ms_per_frame: {:.2}",
        summary.decoded_frames, ms, avg
    );
    println!(
        "rendered_mean_rgb: ({:.1}, {:.1}, {:.1}) | mean_luma: {:.1}",
        summary.mean_rgb.0, summary.mean_rgb.1, summary.mean_rgb.2, summary.mean_luma
    );
    Ok(())
}

fn print_help() {
    println!("Vela Engine");
    println!("  --daemon               Run background wallpaper daemon with System Tray");
    println!("  --portable             Store config/data alongside executable");
    println!("  --probe [--wgpu]       List GPU adapters (DXGI default; --wgpu for all backends)");
    println!("  --probe-desktop        Inspect WorkerW topology and monitor layout");
    println!("  --probe-mf <video>     Headless MF+D3D11 zero-copy probe (30 frames)");
    println!("  --poc-shader           Run shader PoC (--seconds N, --reattach-after N)");
}

/// Runs `vela-engine` CLI or daemon mode. Returns the desired process exit code.
pub fn run_engine_entry(args: &[String], self_has_ui: bool, default_portable: bool) -> i32 {
    SELF_HOSTS_UI.store(self_has_ui, Ordering::Relaxed);
    let is_cli = args.iter().any(|arg| {
        matches!(
            arg.as_str(),
            "--probe" | "--probe-desktop" | "--probe-mf" | "--poc-shader" | "--help" | "-h"
        )
    });
    if is_cli {
        let _ = platform::windows::priority::attach_parent_console();
    }
    init_tracing();

    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        print_help();
        return 0;
    }
    if let Some(pos) = args.iter().position(|arg| arg == "--probe-mf") {
        let Some(video_path) = args.get(pos + 1) else {
            tracing::error!("--probe-mf requires a video path argument");
            return 2;
        };
        if let Err(err) = run_probe_mf(video_path, args) {
            tracing::error!(error = %err, "MF zero-copy probe failed");
            return 1;
        }
        return 0;
    }
    if args.iter().any(|arg| arg == "--probe") {
        let use_wgpu = args.iter().any(|arg| arg == "--wgpu");
        run_probe(use_wgpu);
        return 0;
    }
    if args.iter().any(|arg| arg == "--probe-desktop") {
        if let Err(err) = run_probe_desktop() {
            tracing::error!(error = %err, "desktop probe failed");
            return 1;
        }
        return 0;
    }
    if args.iter().any(|arg| arg == "--poc-shader") {
        let seconds = match poc_shader::parse_poc_seconds(args) {
            Ok(value) => value,
            Err(err) => {
                tracing::error!(error = %err, "invalid --poc-shader arguments");
                return 2;
            }
        };
        let reattach_after = match poc_shader::parse_reattach_after(args) {
            Ok(value) => value,
            Err(err) => {
                tracing::error!(error = %err, "invalid --reattach-after arguments");
                return 2;
            }
        };
        if let Err(err) = poc_shader::run_poc_shader(seconds, reattach_after) {
            tracing::error!(error = %err, "shader POC failed");
            return 1;
        }
        return 0;
    }

    let force_portable = default_portable || args.iter().any(|arg| arg == "--portable");
    if let Err(err) = daemon::run_daemon(force_portable) {
        tracing::error!(error = %err, "vela-engine daemon failed");
        return 1;
    }
    0
}
