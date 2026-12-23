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

const MAX_STARTUP_LOG_BYTES: usize = 4096;

#[derive(Debug, Clone, PartialEq)]
pub enum EngineCliCommand {
    Help,
    Daemon {
        portable: bool,
    },
    Probe {
        use_wgpu: bool,
    },
    ProbeDesktop,
    ProbeMf {
        video_path: String,
        bench_secs: Option<u64>,
        speed: f32,
        cap_fps: u32,
        pause_secs: u64,
    },
    PocShader {
        seconds: Option<u64>,
        reattach_after: Option<u64>,
    },
}

fn take_flag_value(
    args: &[String],
    idx: &mut usize,
    flag: &str,
    slot: &mut Option<String>,
) -> Result<(), String> {
    if slot.is_some() {
        return Err(format!("duplicate flag {flag}"));
    }
    let val = if let Some(eq) = args[*idx].strip_prefix(&format!("{flag}=")) {
        if eq.is_empty() {
            return Err(format!("missing value after {flag}"));
        }
        *idx += 1;
        eq.to_string()
    } else {
        let next = args
            .get(*idx + 1)
            .ok_or_else(|| format!("missing value after {flag}"))?;
        if next.is_empty() {
            return Err(format!("missing value after {flag}"));
        }
        *idx += 2;
        next.clone()
    };
    *slot = Some(val);
    Ok(())
}

fn set_mode(mode: &mut Option<&'static str>, next: &'static str) -> Result<(), String> {
    if let Some(prev) = *mode {
        if prev != next {
            return Err(format!("conflicting mode flags: {prev} and {next}"));
        }
    }
    *mode = Some(next);
    Ok(())
}

#[derive(Default)]
struct ParsedFlags {
    mode: Option<&'static str>,
    portable: bool,
    use_wgpu: bool,
    mf_path: Option<String>,
    bench_secs: Option<String>,
    speed: Option<String>,
    cap_fps: Option<String>,
    pause_secs: Option<String>,
    seconds: Option<String>,
    reattach_after: Option<String>,
}

fn scan_cli_flags(args: &[String]) -> Result<Option<ParsedFlags>, String> {
    let mut f = ParsedFlags::default();
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--help" | "-h" => return Ok(None),
            "--daemon" => {
                set_mode(&mut f.mode, "--daemon")?;
                i += 1;
            }
            "--portable" => {
                f.portable = true;
                i += 1;
            }
            "--probe" => {
                set_mode(&mut f.mode, "--probe")?;
                i += 1;
            }
            "--wgpu" => {
                f.use_wgpu = true;
                i += 1;
            }
            "--probe-desktop" => {
                set_mode(&mut f.mode, "--probe-desktop")?;
                i += 1;
            }
            "--poc-shader" => {
                set_mode(&mut f.mode, "--poc-shader")?;
                i += 1;
            }
            "--probe-mf" => {
                set_mode(&mut f.mode, "--probe-mf")?;
                let path = args
                    .get(i + 1)
                    .ok_or_else(|| "--probe-mf requires a video path argument".to_string())?;
                if path.is_empty() || path.starts_with("--") {
                    return Err("--probe-mf requires a video path argument".to_string());
                }
                if f.mf_path.is_some() {
                    return Err("duplicate flag --probe-mf".to_string());
                }
                f.mf_path = Some(path.clone());
                i += 2;
            }
            s if s == "--bench-secs" || s.starts_with("--bench-secs=") => {
                take_flag_value(args, &mut i, "--bench-secs", &mut f.bench_secs)?;
            }
            s if s == "--speed" || s.starts_with("--speed=") => {
                take_flag_value(args, &mut i, "--speed", &mut f.speed)?;
            }
            s if s == "--cap-fps" || s.starts_with("--cap-fps=") => {
                take_flag_value(args, &mut i, "--cap-fps", &mut f.cap_fps)?;
            }
            s if s == "--pause-secs" || s.starts_with("--pause-secs=") => {
                take_flag_value(args, &mut i, "--pause-secs", &mut f.pause_secs)?;
            }
            s if s == "--seconds" || s.starts_with("--seconds=") => {
                take_flag_value(args, &mut i, "--seconds", &mut f.seconds)?;
            }
            s if s == "--reattach-after" || s.starts_with("--reattach-after=") => {
                take_flag_value(args, &mut i, "--reattach-after", &mut f.reattach_after)?;
            }
            other => return Err(format!("unknown or unexpected argument '{other}'")),
        }
    }
    Ok(Some(f))
}

fn parse_ranged_u64(raw: &str, flag: &str, min: u64, max: u64) -> Result<u64, String> {
    let val = raw
        .parse::<u64>()
        .map_err(|_| format!("invalid {flag} value '{raw}': expected integer {min}..={max}"))?;
    if val < min || val > max {
        return Err(format!("{flag} must be within {min}..={max}, got {val}"));
    }
    Ok(val)
}

fn parse_speed_arg(raw: &str) -> Result<f32, String> {
    let val = raw
        .parse::<f32>()
        .map_err(|_| format!("invalid --speed value '{raw}': expected number 0.1..=10.0"))?;
    if !val.is_finite() || !(0.1..=10.0).contains(&val) {
        return Err(format!(
            "--speed must be finite within 0.1..=10.0, got {raw}"
        ));
    }
    Ok(val)
}

/// Strictly parses `vela-engine` CLI flags, rejecting unknown, conflicting, or invalid arguments.
pub fn parse_engine_cli(args: &[String]) -> Result<EngineCliCommand, String> {
    let Some(f) = scan_cli_flags(args)? else {
        return Ok(EngineCliCommand::Help);
    };
    let mode = f.mode.unwrap_or("--daemon");
    if f.use_wgpu && mode != "--probe" {
        return Err("--wgpu can only be used with --probe".to_string());
    }
    if (f.bench_secs.is_some()
        || f.speed.is_some()
        || f.cap_fps.is_some()
        || f.pause_secs.is_some())
        && mode != "--probe-mf"
    {
        return Err("--bench-secs/--speed/--cap-fps/--pause-secs require --probe-mf".to_string());
    }
    if (f.seconds.is_some() || f.reattach_after.is_some()) && mode != "--poc-shader" {
        return Err("--seconds/--reattach-after require --poc-shader".to_string());
    }
    match mode {
        "--probe" => Ok(EngineCliCommand::Probe {
            use_wgpu: f.use_wgpu,
        }),
        "--probe-desktop" => Ok(EngineCliCommand::ProbeDesktop),
        "--probe-mf" => Ok(EngineCliCommand::ProbeMf {
            video_path: f.mf_path.unwrap_or_default(),
            bench_secs: f
                .bench_secs
                .as_deref()
                .map(|v| parse_ranged_u64(v, "--bench-secs", 1, 86_400))
                .transpose()?,
            speed: f
                .speed
                .as_deref()
                .map(parse_speed_arg)
                .transpose()?
                .unwrap_or(1.0),
            cap_fps: f
                .cap_fps
                .as_deref()
                .map(|v| parse_ranged_u64(v, "--cap-fps", 1, 1000))
                .transpose()?
                .unwrap_or(60) as u32,
            pause_secs: f
                .pause_secs
                .as_deref()
                .map(|v| parse_ranged_u64(v, "--pause-secs", 0, 86_400))
                .transpose()?
                .unwrap_or(0),
        }),
        "--poc-shader" => Ok(EngineCliCommand::PocShader {
            seconds: f
                .seconds
                .as_deref()
                .map(|v| parse_ranged_u64(v, "--seconds", 1, u64::MAX))
                .transpose()?,
            reattach_after: f
                .reattach_after
                .as_deref()
                .map(|v| parse_ranged_u64(v, "--reattach-after", 1, u64::MAX))
                .transpose()?,
        }),
        _ => Ok(EngineCliCommand::Daemon {
            portable: f.portable,
        }),
    }
}

fn run_probe_mf(
    path_str: &str,
    bench_secs: Option<u64>,
    speed: f32,
    cap_fps: u32,
    pause_secs: u64,
) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(secs) = bench_secs {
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
    let parsed = parse_engine_cli(args);
    let is_cli = !matches!(parsed, Ok(EngineCliCommand::Daemon { .. }));
    if is_cli {
        let _ = platform::windows::priority::attach_parent_console();
    }
    init_tracing();

    let cmd = match parsed {
        Ok(cmd) => cmd,
        Err(err) => {
            eprintln!("vela-engine: {err}");
            tracing::error!(error = %err, "invalid CLI arguments");
            return 2;
        }
    };
    match cmd {
        EngineCliCommand::Help => {
            print_help();
            0
        }
        EngineCliCommand::ProbeMf {
            video_path,
            bench_secs,
            speed,
            cap_fps,
            pause_secs,
        } => match run_probe_mf(&video_path, bench_secs, speed, cap_fps, pause_secs) {
            Ok(()) => 0,
            Err(err) => {
                tracing::error!(error = %err, "MF zero-copy probe failed");
                1
            }
        },
        EngineCliCommand::Probe { use_wgpu } => {
            run_probe(use_wgpu);
            0
        }
        EngineCliCommand::ProbeDesktop => match run_probe_desktop() {
            Ok(()) => 0,
            Err(err) => {
                tracing::error!(error = %err, "desktop probe failed");
                1
            }
        },
        EngineCliCommand::PocShader {
            seconds,
            reattach_after,
        } => match poc_shader::run_poc_shader(seconds, reattach_after) {
            Ok(()) => 0,
            Err(err) => {
                tracing::error!(error = %err, "shader POC failed");
                1
            }
        },
        EngineCliCommand::Daemon { portable } => {
            let force_portable = default_portable || portable;
            if let Err(err) = daemon::run_daemon(force_portable) {
                tracing::error!(error = %err, "vela-engine daemon failed");
                write_startup_error_log(force_portable, &err);
                return 1;
            }
            0
        }
    }
}

fn write_startup_error_log(force_portable: bool, err: &str) {
    let exe_dir = std::env::current_exe()
        .ok()
        .map(|p| vela_core::paths::exe_parent_dir(&p))
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    let app_data_dir = std::env::var_os("LOCALAPPDATA")
        .map(|d| std::path::PathBuf::from(d).join("Vela"))
        .unwrap_or_else(|| exe_dir.clone());
    let paths =
        vela_core::paths::resolve_app_paths_with_config(&exe_dir, &app_data_dir, force_portable);
    let logs_dir = paths.base_dir.join("logs");
    if std::fs::create_dir_all(&logs_dir).is_err() {
        return;
    }
    let user_env = std::env::var("USERNAME").ok();
    let redacted = vela_core::diagnostics::redact_personal_paths(err, user_env.as_deref());
    let safe_line =
        vela_core::diagnostics::sanitize_single_line_log(&redacted, MAX_STARTUP_LOG_BYTES);
    let _ = vela_core::config::atomic_write_bytes(
        &logs_dir.join("engine_startup_error.log"),
        safe_line.as_bytes(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn sl_r04_cli_parser_accepts_valid_and_rejects_bad_conflicting_duplicate_flags() {
        assert_eq!(
            parse_engine_cli(&args(&[])),
            Ok(EngineCliCommand::Daemon { portable: false })
        );
        assert_eq!(
            parse_engine_cli(&args(&["--daemon", "--portable"])),
            Ok(EngineCliCommand::Daemon { portable: true })
        );
        assert_eq!(
            parse_engine_cli(&args(&["--probe", "--wgpu"])),
            Ok(EngineCliCommand::Probe { use_wgpu: true })
        );
        assert_eq!(
            parse_engine_cli(&args(&["--help"])),
            Ok(EngineCliCommand::Help)
        );
        assert_eq!(
            parse_engine_cli(&args(&["--daemon", "-h"])),
            Ok(EngineCliCommand::Help)
        );
        assert_eq!(
            parse_engine_cli(&args(&[
                "--probe-mf",
                r"C:\Hình nền [2026]\clip & 100% '1'.mp4",
                "--bench-secs=3",
                "--speed=1.5",
                "--cap-fps=60",
                "--pause-secs=1",
            ])),
            Ok(EngineCliCommand::ProbeMf {
                video_path: r"C:\Hình nền [2026]\clip & 100% '1'.mp4".to_string(),
                bench_secs: Some(3),
                speed: 1.5,
                cap_fps: 60,
                pause_secs: 1,
            })
        );
        assert_eq!(
            parse_engine_cli(&args(&[
                "--poc-shader",
                "--seconds=5",
                "--reattach-after=2"
            ])),
            Ok(EngineCliCommand::PocShader {
                seconds: Some(5),
                reattach_after: Some(2),
            })
        );

        let rejected = [
            &["--bogus"][..],
            &["--version"][..],
            &["stray.mp4"][..],
            &["--wgpu"][..],
            &["--bench-secs", "2"][..],
            &["--seconds", "5"][..],
            &["--daemon", "--probe"][..],
            &["--probe", "--probe-desktop"][..],
            &["--probe-mf", "a.mp4", "--poc-shader"][..],
            &["--probe-mf"][..],
            &["--probe-mf", "--bench-secs"][..],
            &["--probe-mf", "a.mp4", "--bench-secs"][..],
            &["--probe-mf", "a.mp4", "--bench-secs=0"][..],
            &["--probe-mf", "a.mp4", "--bench-secs", "-5"][..],
            &["--probe-mf", "a.mp4", "--bench-secs", "abc"][..],
            &[
                "--probe-mf",
                "a.mp4",
                "--bench-secs",
                "18446744073709551615",
            ][..],
            &["--probe-mf", "a.mp4", "--bench-secs="][..],
            &[
                "--probe-mf",
                "a.mp4",
                "--bench-secs",
                "2",
                "--bench-secs",
                "3",
            ][..],
            &["--probe-mf", "a.mp4", "--cap-fps", "0"][..],
            &["--probe-mf", "a.mp4", "--speed", "NaN"][..],
            &["--probe-mf", "a.mp4", "--speed", "-1.0"][..],
            &["--probe-mf", "a.mp4", "--speed", "inf"][..],
            &["--poc-shader", "--seconds", "5", "--seconds", "0"][..],
            &["--poc-shader", "--seconds="][..],
            &["--poc-shader", "--reattach-after", "0"][..],
        ];
        for bad in rejected {
            assert!(
                parse_engine_cli(&args(bad)).is_err(),
                "expected CLI args {bad:?} rejected"
            );
        }
    }

    #[test]
    fn sl_r04_write_startup_error_log_redacts_and_caps_payload() {
        let dir = std::env::temp_dir().join(format!("vela_sl_r04_log_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let logs = dir.join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let noisy = format!(
            "err C:\\Users\\SecretName\\a.mp4 https://user:pw@host.test/p?token=secret123\r\nFAKE\0{}",
            "é".repeat(40_000)
        );
        let redacted = vela_core::diagnostics::redact_personal_paths(&noisy, Some("SecretName"));
        let safe =
            vela_core::diagnostics::sanitize_single_line_log(&redacted, MAX_STARTUP_LOG_BYTES);
        assert!(!safe.contains("SecretName"));
        assert!(!safe.contains("user:pw"));
        assert!(!safe.contains("secret123"));
        assert!(!safe.contains('\r') && !safe.contains('\n') && !safe.contains('\0'));
        assert!(safe.len() <= MAX_STARTUP_LOG_BYTES);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
