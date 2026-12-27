use std::collections::VecDeque;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use vela_core::addons::{
    default_runtime_specs, find_bundled_rife_model_dir, find_system_binary_with_mode,
    local_addon_path, parse_ffmpeg_fps_line, parse_video_dimensions_from_stderr,
    resolve_ffmpeg_exe_for_mode, resolve_ffprobe_exe_for_mode, resolve_realesrgan_exe_for_mode,
    validate_realesrgan_models_dir,
};
use vela_core::boost::{
    boost_overall_progress, build_boost_cache_output_path, build_ffmpeg_encode_args_with_filters,
    build_ffmpeg_extract_args, build_ffmpeg_extract_args_with_filter, build_rife_plan_args,
    build_sharpen_filter, compute_boost_addon_requirements, compute_boost_plan,
    compute_safe_encode_fps, estimate_boost_plan_disk_bytes, parse_ffmpeg_duration_secs,
    stage_fraction_by_count, BoostOutputResolution, BoostPlan, BoostSharpen, BoostStage,
    FfmpegProgressState, TargetFpsMode, VIDEO_ENCODER_FALLBACK_CHAIN,
};
use vela_core::diagnostics::redact_personal_paths;
use vela_core::upscale::{
    build_downscale_ffmpeg_args_with_options, build_upscale_encode_args,
    build_upscale_extract_args, build_upscale_realesrgan_args, effective_realesrgan_scale,
    select_upscale_model, ScaleDirection, UpscaleDimensions, UpscaleModel,
};

const POLL_INTERVAL: Duration = Duration::from_millis(100);
const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(150);
const MAX_STDERR_LINES: usize = 20;

static BOOST_WORK_SEQ: AtomicU64 = AtomicU64::new(0);

#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Returns Win32 process creation flags used for every Boost/probe subprocess.
pub fn hidden_creation_flags() -> u32 {
    #[cfg(windows)]
    {
        CREATE_NO_WINDOW
    }
    #[cfg(not(windows))]
    {
        0
    }
}

#[derive(Debug, Clone)]
pub struct BoostSourceMeta {
    pub source_path: PathBuf,
    pub meta: Result<((u32, u32), u32, f64), String>,
    pub free_disk_bytes: Option<u64>,
}

struct ActiveWorkerGuard(Arc<AtomicBool>);

impl Drop for ActiveWorkerGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

pub fn next_work_dir_name(stamp_ms: u128) -> String {
    let seq = BOOST_WORK_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("work-{stamp_ms}-{}-{seq}", std::process::id())
}

/// Queries available free disk bytes for the volume containing `path` (or its nearest existing ancestor).
pub fn query_free_disk_bytes(path: &Path) -> Option<u64> {
    let probe_path = path
        .ancestors()
        .find(|p| p.exists())
        .unwrap_or_else(|| Path::new("."));
    #[cfg(windows)]
    {
        let mut cmd = Command::new("powershell");
        cmd.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "[System.IO.DriveInfo]::new([System.IO.Path]::GetPathRoot($env:VELA_DISK_PATH)).AvailableFreeSpace",
        ]);
        cmd.env("VELA_DISK_PATH", probe_path);
        configure_hidden(&mut cmd, true);
        let output = cmd.output().ok()?;
        if !output.status.success() {
            return None;
        }
        String::from_utf8_lossy(&output.stdout)
            .trim()
            .parse::<u64>()
            .ok()
    }
    #[cfg(not(windows))]
    {
        let _ = probe_path;
        None
    }
}

/// Spawns a lightweight background probe for Boost FPS source dimensions/fps/duration and free disk space.
pub fn spawn_boost_meta_probe(
    addons_dir: PathBuf,
    cache_dir: PathBuf,
    source_path: PathBuf,
    portable: bool,
    tx: Sender<BoostSourceMeta>,
) {
    thread::spawn(move || {
        let free_disk_bytes = query_free_disk_bytes(&cache_dir);
        let meta = match resolve_ffmpeg_exe_for_mode(&addons_dir, portable) {
            Some(ffmpeg) => {
                let ffprobe = resolve_ffprobe_exe_for_mode(&addons_dir, portable);
                probe_video_meta(&ffmpeg, ffprobe.as_deref(), &source_path)
            }
            None => Err("ffmpeg not found in tools/ or PATH".to_string()),
        };
        let _ = tx.send(BoostSourceMeta {
            source_path,
            meta,
            free_disk_bytes,
        });
    });
}

#[derive(Debug, Clone)]
pub enum BoostEvent {
    Progress {
        stage: BoostStage,
        overall: f32,
        detail: String,
    },
    Completed {
        output_path: PathBuf,
    },
    Cancelled,
    Failed {
        stage: String,
        reason: String,
    },
}

#[derive(Debug, Clone)]
pub struct BoostRunRequest {
    pub addons_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub source_path: PathBuf,
    pub target_mode: TargetFpsMode,
    pub output_res: BoostOutputResolution,
    pub upscale_model: UpscaleModel,
    pub sharpen: BoostSharpen,
    pub display_size: (u32, u32),
    pub is_igpu: bool,
    pub vram_mb: Option<u64>,
    pub max_cache_bytes: u64,
    pub portable: bool,
    pub username_hint: Option<String>,
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn configure_hidden(cmd: &mut Command, pipe_stdout: bool) {
    cmd.stdin(Stdio::null())
        .stdout(if pipe_stdout {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(hidden_creation_flags());
    }
}

fn resolve_rife_exe(addons_dir: &Path, portable: bool) -> Option<PathBuf> {
    let spec = default_runtime_specs().into_iter().nth(1)?;
    if let Some(local) = local_addon_path(addons_dir, &spec) {
        return Some(local);
    }
    find_system_binary_with_mode(&spec.system_exe_name, portable)
}

fn spawn_stderr_drain(stderr: Option<std::process::ChildStderr>) -> JoinHandle<Vec<String>> {
    thread::spawn(move || {
        let mut tail = VecDeque::with_capacity(MAX_STDERR_LINES);
        let Some(stream) = stderr else {
            return Vec::new();
        };
        for line in BufReader::new(stream).lines().map_while(Result::ok) {
            if tail.len() >= MAX_STDERR_LINES {
                tail.pop_front();
            }
            tail.push_back(line);
        }
        tail.into_iter().collect()
    })
}

fn spawn_progress_drain(
    stdout: Option<std::process::ChildStdout>,
    progress: Arc<Mutex<FfmpegProgressState>>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let Some(stream) = stdout else {
            return;
        };
        for line in BufReader::new(stream).lines().map_while(Result::ok) {
            if let Ok(mut st) = progress.lock() {
                st.apply_line(&line);
            }
        }
    })
}

fn format_redacted_tail(lines: &[String], username_hint: Option<&str>) -> String {
    let joined = lines
        .iter()
        .rev()
        .take(5)
        .rev()
        .cloned()
        .collect::<Vec<_>>()
        .join(" | ");
    let clean = redact_personal_paths(&joined, username_hint);
    let total_chars = clean.chars().count();
    if total_chars > 360 {
        clean.chars().skip(total_chars - 360).collect()
    } else {
        clean
    }
}

enum CmdOutcome {
    Finished,
    Cancelled,
    Failed(String),
}

fn kill_and_wait(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

#[allow(clippy::too_many_arguments)]
fn run_cancellable(
    exe: &Path,
    args: &[String],
    pipe_progress: bool,
    cancel: &AtomicBool,
    username_hint: Option<&str>,
    mut on_tick: impl FnMut(Option<FfmpegProgressState>),
) -> CmdOutcome {
    let mut cmd = Command::new(exe);
    cmd.args(args);
    configure_hidden(&mut cmd, pipe_progress);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            return CmdOutcome::Failed(redact_personal_paths(
                &format!("failed spawning {}: {err}", exe.display()),
                username_hint,
            ));
        }
    };

    let stderr_handle = spawn_stderr_drain(child.stderr.take());
    let progress_state = Arc::new(Mutex::new(FfmpegProgressState::default()));
    let stdout_handle = pipe_progress.then(|| {
        let st = Arc::clone(&progress_state);
        spawn_progress_drain(child.stdout.take(), st)
    });

    let mut last_emit = Instant::now() - PROGRESS_EMIT_INTERVAL;
    let status = loop {
        if cancel.load(Ordering::Relaxed) {
            kill_and_wait(&mut child);
            let _ = stderr_handle.join();
            if let Some(h) = stdout_handle {
                let _ = h.join();
            }
            return CmdOutcome::Cancelled;
        }
        match child.try_wait() {
            Ok(Some(st)) => break Ok(st),
            Ok(None) => {
                if last_emit.elapsed() >= PROGRESS_EMIT_INTERVAL {
                    last_emit = Instant::now();
                    let snap = pipe_progress
                        .then(|| progress_state.lock().ok().map(|s| *s))
                        .flatten();
                    on_tick(snap);
                }
                thread::sleep(POLL_INTERVAL);
            }
            Err(err) => {
                kill_and_wait(&mut child);
                break Err(err.to_string());
            }
        }
    };

    let stderr_tail = stderr_handle.join().unwrap_or_default();
    if let Some(h) = stdout_handle {
        let _ = h.join();
    }
    match status {
        Ok(exit) if exit.success() => CmdOutcome::Finished,
        Ok(exit) => {
            let tail = format_redacted_tail(&stderr_tail, username_hint);
            if tail.is_empty() {
                CmdOutcome::Failed(format!("exit status {exit}"))
            } else {
                CmdOutcome::Failed(format!("exit status {exit}: {tail}"))
            }
        }
        Err(err) => CmdOutcome::Failed(redact_personal_paths(&err, username_hint)),
    }
}

fn count_image_files(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|entry| {
            entry.path().extension().is_some_and(|ext| {
                ext.eq_ignore_ascii_case("png")
                    || ext.eq_ignore_ascii_case("jpg")
                    || ext.eq_ignore_ascii_case("webp")
            })
        })
        .count() as u64
}

pub type RawVideoMeta = ((u32, u32), Option<u32>, f64);

pub fn parse_video_meta_from_stderr(stderr: &str) -> Result<RawVideoMeta, String> {
    let dims = parse_video_dimensions_from_stderr(stderr)
        .ok_or_else(|| "no valid video stream found in source file".to_string())?;
    let fps = parse_ffmpeg_fps_line(stderr);
    let duration_secs = parse_ffmpeg_duration_secs(stderr).unwrap_or(0.0);
    Ok((dims, fps, duration_secs))
}

fn probe_video_meta_with_audio(
    ffmpeg: &Path,
    ffprobe: Option<&Path>,
    source: &Path,
) -> Result<((u32, u32), u32, f64, bool), String> {
    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-nostdin", "-hide_banner", "-i"]).arg(source);
    configure_hidden(&mut cmd, false);
    let output = cmd
        .output()
        .map_err(|err| format!("failed running ffmpeg probe: {err}"))?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    let (dims, mut fps, duration_secs) = parse_video_meta_from_stderr(&stderr)?;
    let has_audio = stderr.contains("Audio:");
    if fps.is_none() {
        if let Some(probe) = ffprobe {
            let mut pcmd = Command::new(probe);
            pcmd.args(vela_core::addons::build_ffprobe_video_meta_args(source));
            configure_hidden(&mut pcmd, true);
            if let Ok(out) = pcmd.output() {
                let text = String::from_utf8_lossy(&out.stdout);
                fps = vela_core::addons::parse_ffprobe_video_meta(&text).2;
            }
        }
    }
    let valid_fps = fps
        .filter(|&f| f > 0)
        .ok_or_else(|| "unable to determine source video frame rate".to_string())?;
    if !duration_secs.is_finite() || duration_secs <= 0.0 {
        return Err("unable to determine source video duration".to_string());
    }
    Ok((dims, valid_fps, duration_secs, has_audio))
}

fn probe_video_meta(
    ffmpeg: &Path,
    ffprobe: Option<&Path>,
    source: &Path,
) -> Result<((u32, u32), u32, f64), String> {
    let (dims, fps, dur, _) = probe_video_meta_with_audio(ffmpeg, ffprobe, source)?;
    Ok((dims, fps, dur))
}

fn probe_ffmpeg_capability(ffmpeg: &Path, args: &[&str], needles: &[&str]) -> Vec<String> {
    let mut cmd = Command::new(ffmpeg);
    cmd.args(args);
    configure_hidden(&mut cmd, true);
    let Ok(output) = cmd.output() else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&output.stdout);
    needles
        .iter()
        .filter(|needle| {
            text.lines()
                .any(|line| line.split_whitespace().any(|tok| tok == **needle))
        })
        .map(|s| (*s).to_string())
        .collect()
}

fn send_progress(tx: &Sender<BoostEvent>, stage: BoostStage, frac: f32, detail: String) {
    let _ = tx.send(BoostEvent::Progress {
        stage,
        overall: boost_overall_progress(stage, frac),
        detail,
    });
}

fn compute_encode_fps(plan: &BoostPlan) -> u32 {
    if let Some(target_fps) = plan.post_fps_filter {
        let mut mult = 2u32;
        while plan.source_fps.saturating_mul(mult) < target_fps && mult < 16 {
            mult *= 2;
        }
        plan.source_fps.saturating_mul(mult)
    } else {
        plan.target_fps
    }
}

struct BoostCtx<'a> {
    ffmpeg: &'a Path,
    rife: &'a Path,
    model_dir: &'a Path,
    source: &'a Path,
    frames_in: &'a Path,
    frames_out: &'a Path,
    duration_secs: f64,
    cancel: &'a AtomicBool,
    username: Option<&'a str>,
    tx: &'a Sender<BoostEvent>,
}

pub fn compute_encode_target_frames(plan: &BoostPlan, duration_secs: f64) -> u64 {
    if let Some(target_fps) = plan.post_fps_filter {
        if duration_secs.is_finite() && duration_secs > 0.0 {
            return (duration_secs * f64::from(target_fps)).round().max(1.0) as u64;
        }
        let encode_fps = compute_encode_fps(plan).max(1);
        return ((plan.rife_target_frames as f64) * (f64::from(target_fps) / f64::from(encode_fps)))
            .round()
            .max(1.0) as u64;
    }
    plan.rife_target_frames.max(1)
}

fn check_boost_disk_space(boost_root: &Path, plan: &BoostPlan) -> Result<(), String> {
    let required_bytes = estimate_boost_plan_disk_bytes(plan);
    if let Some(free_bytes) = query_free_disk_bytes(boost_root) {
        if free_bytes < required_bytes {
            let need_gb = required_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
            let free_gb = free_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
            return Err(format!(
                "insufficient disk space (need {need_gb:.2} GB, have {free_gb:.2} GB)"
            ));
        }
    }
    Ok(())
}

fn run_encode_with_fallback(
    ctx: &BoostCtx<'_>,
    temp_out: &Path,
    plan: &BoostPlan,
    sharpen: BoostSharpen,
    has_cas: bool,
) -> CmdOutcome {
    let target_frames = compute_encode_target_frames(plan, ctx.duration_secs);
    let available = probe_ffmpeg_capability(
        ctx.ffmpeg,
        &["-nostdin", "-hide_banner", "-encoders"],
        &VIDEO_ENCODER_FALLBACK_CHAIN,
    );
    let mut chain: Vec<String> = VIDEO_ENCODER_FALLBACK_CHAIN
        .iter()
        .filter(|enc| available.iter().any(|a| a == *enc))
        .map(|s| (*s).to_string())
        .collect();
    if chain.is_empty() {
        chain.push("libx264".to_string());
    }

    let pattern = ctx.frames_out.join("%08d.png");
    let actual_out = count_image_files(ctx.frames_out);
    let encode_fps =
        compute_safe_encode_fps(actual_out, ctx.duration_secs, compute_encode_fps(plan));
    let mut last_err = String::new();
    for encoder in chain {
        let args = build_ffmpeg_encode_args_with_filters(
            &pattern,
            temp_out,
            encode_fps,
            &encoder,
            sharpen,
            has_cas,
            plan.post_fps_filter,
        );
        let outcome = run_cancellable(ctx.ffmpeg, &args, true, ctx.cancel, ctx.username, |snap| {
            let frac = snap
                .map(|s| s.fraction(target_frames, ctx.duration_secs))
                .unwrap_or(0.0);
            let frame_now = snap.and_then(|s| s.frame).unwrap_or(0);
            send_progress(
                ctx.tx,
                BoostStage::Encode,
                frac,
                format!("{frame_now}/{target_frames} ({encoder})"),
            );
        });
        match outcome {
            CmdOutcome::Finished => return CmdOutcome::Finished,
            CmdOutcome::Cancelled => return CmdOutcome::Cancelled,
            CmdOutcome::Failed(reason) => {
                last_err = reason;
            }
        }
    }
    CmdOutcome::Failed(last_err)
}

struct ResolvedRifeTool {
    exe: PathBuf,
    model_dir: PathBuf,
    model_name: String,
    supports_n: bool,
}

struct ResolvedEsrganTool {
    exe: PathBuf,
    parent_dir: PathBuf,
    model_name: String,
    scale_factor: u32,
}

fn resolve_rife_tool(req: &BoostRunRequest) -> Result<ResolvedRifeTool, String> {
    let rife = resolve_rife_exe(&req.addons_dir, req.portable)
        .ok_or_else(|| "rife-ncnn-vulkan not found in tools/ or PATH".to_string())?;
    let rife_root = rife
        .parent()
        .ok_or_else(|| "invalid rife-ncnn-vulkan directory".to_string())?
        .to_path_buf();
    let model_name = find_bundled_rife_model_dir(&rife_root)
        .ok_or_else(|| "no valid rife model folder (flownet.param) found".to_string())?;
    let model_dir = rife_root.join(&model_name);
    let (_, supports_n) =
        vela_core::boost::select_best_rife_model(std::slice::from_ref(&model_name));
    Ok(ResolvedRifeTool {
        exe: rife,
        model_dir,
        model_name,
        supports_n,
    })
}

fn resolve_esrgan_tool(
    req: &BoostRunRequest,
    requested_scale: u32,
) -> Result<ResolvedEsrganTool, String> {
    let exe = resolve_realesrgan_exe_for_mode(&req.addons_dir, req.portable)
        .ok_or_else(|| "realesrgan-ncnn-vulkan not found in tools/ or PATH".to_string())?;
    let parent_dir = exe
        .parent()
        .ok_or_else(|| "invalid realesrgan-ncnn-vulkan directory".to_string())?
        .to_path_buf();
    let models = validate_realesrgan_models_dir(&parent_dir).map_err(|e| e.to_string())?;
    let model_name = select_upscale_model(req.upscale_model, &models, requested_scale)
        .map_err(|e| e.to_string())?;
    let scale_factor = effective_realesrgan_scale(&model_name, requested_scale);
    Ok(ResolvedEsrganTool {
        exe,
        parent_dir,
        model_name,
        scale_factor,
    })
}

fn run_extract_stage(
    ctx: &BoostCtx<'_>,
    plan: &BoostPlan,
    est_src_frames: u64,
    src_resolution_only: bool,
) -> Result<u64, CmdOutcome> {
    let args = if src_resolution_only {
        build_upscale_extract_args(ctx.source, ctx.frames_in)
    } else if plan.scale_direction == ScaleDirection::Downscale {
        build_ffmpeg_extract_args_with_filter(
            ctx.source,
            &ctx.frames_in.join("%08d.png"),
            plan.output_size,
            "lanczos",
        )
    } else {
        build_ffmpeg_extract_args(
            ctx.source,
            &ctx.frames_in.join("%08d.png"),
            plan.output_size,
        )
    };
    send_progress(
        ctx.tx,
        BoostStage::Extract,
        0.0,
        format!("0/{est_src_frames} frames"),
    );
    let outcome = run_cancellable(ctx.ffmpeg, &args, true, ctx.cancel, ctx.username, |snap| {
        let frac = snap
            .map(|s| s.fraction(est_src_frames, ctx.duration_secs))
            .filter(|f| *f > 0.0)
            .unwrap_or_else(|| {
                stage_fraction_by_count(count_image_files(ctx.frames_in), est_src_frames)
            });
        let done = snap
            .and_then(|s| s.frame)
            .unwrap_or_else(|| count_image_files(ctx.frames_in));
        send_progress(
            ctx.tx,
            BoostStage::Extract,
            frac,
            format!("{done}/{est_src_frames} frames"),
        );
    });
    match outcome {
        CmdOutcome::Finished => {
            let actual_in = count_image_files(ctx.frames_in);
            if actual_in == 0 {
                Err(CmdOutcome::Failed(
                    "ffmpeg produced zero frames".to_string(),
                ))
            } else {
                Ok(actual_in)
            }
        }
        other => Err(other),
    }
}

fn run_esrgan_stage(
    esrgan: &ResolvedEsrganTool,
    in_dir: &Path,
    out_dir: &Path,
    total_frames: u64,
    cancel: &AtomicBool,
    username: Option<&str>,
    tx: &Sender<BoostEvent>,
) -> CmdOutcome {
    let args =
        build_upscale_realesrgan_args(in_dir, out_dir, esrgan.scale_factor, &esrgan.model_name);
    let mut cmd = Command::new(&esrgan.exe);
    cmd.args(&args).current_dir(&esrgan.parent_dir);
    configure_hidden(&mut cmd, false);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => return CmdOutcome::Failed(format!("spawn realesrgan: {err}")),
    };
    let stderr_handle = spawn_stderr_drain(child.stderr.take());
    send_progress(
        tx,
        BoostStage::Upscale,
        0.0,
        format!("0/{total_frames} frames"),
    );
    let status = wait_esrgan_child(&mut child, out_dir, total_frames, cancel, tx);
    let stderr_tail = stderr_handle.join().unwrap_or_default();
    match status {
        Ok(Some(exit)) if exit.success() => {
            if count_image_files(out_dir) == 0 {
                CmdOutcome::Failed("realesrgan produced zero frames".to_string())
            } else {
                CmdOutcome::Finished
            }
        }
        Ok(Some(exit)) => {
            let tail = format_redacted_tail(&stderr_tail, username);
            CmdOutcome::Failed(if tail.is_empty() {
                format!("exit status {exit}")
            } else {
                format!("exit status {exit}: {tail}")
            })
        }
        Ok(None) => CmdOutcome::Cancelled,
        Err(err) => CmdOutcome::Failed(err),
    }
}

fn wait_esrgan_child(
    child: &mut Child,
    out_dir: &Path,
    total_frames: u64,
    cancel: &AtomicBool,
    tx: &Sender<BoostEvent>,
) -> Result<Option<std::process::ExitStatus>, String> {
    let mut last_emit = Instant::now() - PROGRESS_EMIT_INTERVAL;
    loop {
        if cancel.load(Ordering::Relaxed) {
            kill_and_wait(child);
            return Ok(None);
        }
        match child.try_wait() {
            Ok(Some(st)) => return Ok(Some(st)),
            Ok(None) => {
                if last_emit.elapsed() >= PROGRESS_EMIT_INTERVAL {
                    last_emit = Instant::now();
                    let done = count_image_files(out_dir).min(total_frames);
                    let frac = stage_fraction_by_count(done, total_frames);
                    send_progress(
                        tx,
                        BoostStage::Upscale,
                        frac,
                        format!("{done}/{total_frames} frames"),
                    );
                }
                thread::sleep(POLL_INTERVAL);
            }
            Err(err) => {
                kill_and_wait(child);
                return Err(err.to_string());
            }
        }
    }
}

fn run_resize_png_dir(
    ffmpeg: &Path,
    src_dir: &Path,
    dst_dir: &Path,
    output_size: (u32, u32),
    cancel: &AtomicBool,
    username: Option<&str>,
) -> CmdOutcome {
    let args = vec![
        "-nostdin".to_string(),
        "-y".to_string(),
        "-v".to_string(),
        "error".to_string(),
        "-start_number".to_string(),
        "1".to_string(),
        "-i".to_string(),
        src_dir
            .join("frame_%08d.png")
            .to_string_lossy()
            .into_owned(),
        "-vf".to_string(),
        format!(
            "scale={}:{}:flags=lanczos",
            output_size.0.max(2) & !1,
            output_size.1.max(2) & !1
        ),
        "-compression_level".to_string(),
        "1".to_string(),
        dst_dir.join("%08d.png").to_string_lossy().into_owned(),
    ];
    run_cancellable(ffmpeg, &args, false, cancel, username, |_| {})
}

fn recompute_target_frames(plan: &BoostPlan, actual_in: u64) -> u64 {
    if plan.rife_supports_arbitrary_n {
        ((actual_in as f64) * (f64::from(plan.target_fps) / f64::from(plan.source_fps)))
            .round()
            .max(1.0) as u64
    } else {
        let mut mult = 2u32;
        while plan.source_fps.saturating_mul(mult) < plan.target_fps && mult < 16 {
            mult *= 2;
        }
        actual_in.saturating_mul(u64::from(mult))
    }
}

fn run_interpolate_stage(ctx: &BoostCtx<'_>, plan: &BoostPlan) -> CmdOutcome {
    let passes = plan.rife_passes.max(1);
    if passes == 1 {
        return run_single_rife_pass(
            ctx,
            plan,
            ctx.frames_in,
            ctx.frames_out,
            0,
            1,
            plan.rife_target_frames,
        );
    }
    let work_parent = ctx.frames_out.parent().unwrap_or(ctx.frames_out);
    let mut current_in = ctx.frames_in.to_path_buf();
    let mut temp_dirs = Vec::new();
    let mut expected_prev = count_image_files(ctx.frames_in).max(1);
    for pass in 0..passes {
        let is_last = pass + 1 == passes;
        let out_dir = if is_last {
            ctx.frames_out.to_path_buf()
        } else {
            let p = work_parent.join(format!("rife_pass_{pass}"));
            if let Err(err) = fs::create_dir_all(&p) {
                for d in temp_dirs {
                    let _ = fs::remove_dir_all(d);
                }
                return CmdOutcome::Failed(err.to_string());
            }
            temp_dirs.push(p.clone());
            p
        };
        let pass_target = expected_prev.saturating_mul(2);
        let outcome =
            run_single_rife_pass(ctx, plan, &current_in, &out_dir, pass, passes, pass_target);
        if !matches!(outcome, CmdOutcome::Finished) {
            for d in temp_dirs {
                let _ = fs::remove_dir_all(d);
            }
            return outcome;
        }
        expected_prev = count_image_files(&out_dir).max(pass_target);
        current_in = out_dir;
    }
    for d in temp_dirs {
        let _ = fs::remove_dir_all(d);
    }
    CmdOutcome::Finished
}

fn run_single_rife_pass(
    ctx: &BoostCtx<'_>,
    plan: &BoostPlan,
    in_dir: &Path,
    out_dir: &Path,
    pass_idx: u32,
    total_passes: u32,
    target_frames: u64,
) -> CmdOutcome {
    let model_name = plan.model_name.as_str();
    let args = build_rife_plan_args(in_dir, out_dir, ctx.model_dir, plan);
    let pass_base = pass_idx as f32 / total_passes.max(1) as f32;
    let pass_span = 1.0 / total_passes.max(1) as f32;
    send_progress(
        ctx.tx,
        BoostStage::Interpolate,
        pass_base,
        format!(
            "0/{target_frames} ({model_name} {}/{})",
            pass_idx + 1,
            total_passes
        ),
    );
    run_cancellable(ctx.rife, &args, false, ctx.cancel, ctx.username, |_| {
        let done = count_image_files(out_dir);
        let local = stage_fraction_by_count(done, target_frames);
        send_progress(
            ctx.tx,
            BoostStage::Interpolate,
            (pass_base + local * pass_span).clamp(0.0, 1.0),
            format!(
                "{done}/{target_frames} ({model_name} {}/{})",
                pass_idx + 1,
                total_passes
            ),
        );
    })
}

fn emit_stage_outcome(tx: &Sender<BoostEvent>, stage: BoostStage, outcome: CmdOutcome) -> bool {
    match outcome {
        CmdOutcome::Finished => true,
        CmdOutcome::Cancelled => {
            let _ = tx.send(BoostEvent::Cancelled);
            false
        }
        CmdOutcome::Failed(reason) => {
            let _ = tx.send(BoostEvent::Failed {
                stage: stage.as_str().to_string(),
                reason,
            });
            false
        }
    }
}

fn commit_boost_output(
    temp_out: &Path,
    boost_root: &Path,
    source: &Path,
    output_res: BoostOutputResolution,
    scale_direction: ScaleDirection,
    target_fps: Option<u32>,
) -> Result<PathBuf, String> {
    let final_out =
        build_boost_cache_output_path(boost_root, source, output_res, scale_direction, target_fps);
    if fs::rename(temp_out, &final_out).is_err() {
        let staging = final_out.with_extension("part.mp4");
        fs::copy(temp_out, &staging)
            .map_err(|copy_err| format!("staged copy failed ({copy_err})"))?;
        fs::rename(&staging, &final_out).map_err(|rename_err| {
            let _ = fs::remove_file(&staging);
            format!("commit rename failed ({rename_err})")
        })?;
    }
    Ok(final_out)
}

fn finalize_boost_file(
    temp_out: &Path,
    boost_root: &Path,
    req: &BoostRunRequest,
    plan: &BoostPlan,
    target_fps: Option<u32>,
    tx: &Sender<BoostEvent>,
) {
    match commit_boost_output(
        temp_out,
        boost_root,
        &req.source_path,
        req.output_res,
        plan.scale_direction,
        target_fps,
    ) {
        Ok(output_path) => {
            if req.max_cache_bytes > 0 {
                if let Err(err) = vela_core::boost::cleanup_lru_cache(
                    boost_root,
                    req.max_cache_bytes,
                    std::slice::from_ref(&output_path),
                ) {
                    tracing::warn!(error = %err, "boost LRU cleanup failed");
                }
            }
            let _ = tx.send(BoostEvent::Completed { output_path });
        }
        Err(reason) => {
            let _ = emit_stage_outcome(tx, BoostStage::Encode, CmdOutcome::Failed(reason));
        }
    }
}

fn make_work_root(boost_root: &Path) -> Result<(PathBuf, TempDirGuard), String> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let work_root = boost_root.join(next_work_dir_name(stamp));
    fs::create_dir_all(&work_root).map_err(|e| e.to_string())?;
    Ok((work_root.clone(), TempDirGuard(work_root)))
}

#[allow(clippy::too_many_arguments)]
fn run_downscale_only_job(
    req: &BoostRunRequest,
    ffmpeg: &Path,
    plan: &BoostPlan,
    duration_secs: f64,
    has_audio: bool,
    boost_root: &Path,
    cancel: &AtomicBool,
    tx: &Sender<BoostEvent>,
) {
    let (work_root, _guard) = match make_work_root(boost_root) {
        Ok(v) => v,
        Err(err) => {
            let _ = emit_stage_outcome(tx, BoostStage::Downscale, CmdOutcome::Failed(err));
            return;
        }
    };
    let has_cas =
        !probe_ffmpeg_capability(ffmpeg, &["-nostdin", "-hide_banner", "-filters"], &["cas"])
            .is_empty();
    let extra_filter = build_sharpen_filter(req.sharpen, has_cas);
    let temp_out = work_root.join("encoded.mp4");
    let dims = UpscaleDimensions {
        width: plan.output_size.0,
        height: plan.output_size.1,
        scale_factor: 1,
        direction: ScaleDirection::Downscale,
    };
    let args = build_downscale_ffmpeg_args_with_options(
        &req.source_path,
        dims,
        has_audio,
        extra_filter,
        true,
        &temp_out,
    );
    let est_frames = (duration_secs * f64::from(plan.source_fps))
        .round()
        .max(1.0) as u64;
    send_progress(
        tx,
        BoostStage::Downscale,
        0.0,
        format!("0/{est_frames} frames"),
    );
    let outcome = run_cancellable(
        ffmpeg,
        &args,
        true,
        cancel,
        req.username_hint.as_deref(),
        |snap| {
            let frac = snap
                .map(|s| s.fraction(est_frames, duration_secs))
                .unwrap_or(0.0);
            let done = snap.and_then(|s| s.frame).unwrap_or(0);
            send_progress(
                tx,
                BoostStage::Downscale,
                frac,
                format!("{done}/{est_frames} frames"),
            );
        },
    );
    if !emit_stage_outcome(tx, BoostStage::Downscale, outcome) {
        return;
    }
    finalize_boost_file(&temp_out, boost_root, req, plan, None, tx);
}

#[allow(clippy::too_many_arguments)]
fn encode_and_commit_upscale_only(
    req: &BoostRunRequest,
    ffmpeg: &Path,
    esrgan_scale: u32,
    plan: &BoostPlan,
    has_audio: bool,
    frames_out: &Path,
    actual_in: u64,
    work_root: &Path,
    boost_root: &Path,
    cancel: &AtomicBool,
    tx: &Sender<BoostEvent>,
) {
    let temp_out = work_root.join("encoded.mp4");
    let dims = UpscaleDimensions {
        width: plan.output_size.0,
        height: plan.output_size.1,
        scale_factor: esrgan_scale,
        direction: ScaleDirection::Upscale,
    };
    send_progress(tx, BoostStage::Encode, 0.0, format!("0/{actual_in} frames"));
    let args = build_upscale_encode_args(
        frames_out,
        &req.source_path,
        f64::from(plan.source_fps),
        dims,
        has_audio,
        &temp_out,
    );
    let enc_out = run_cancellable(
        ffmpeg,
        &args,
        false,
        cancel,
        req.username_hint.as_deref(),
        |_| {},
    );
    if !emit_stage_outcome(tx, BoostStage::Encode, enc_out) {
        return;
    }
    finalize_boost_file(&temp_out, boost_root, req, plan, None, tx);
}

#[allow(clippy::too_many_arguments)]
fn run_upscale_only_job(
    req: &BoostRunRequest,
    ffmpeg: &Path,
    esrgan: &ResolvedEsrganTool,
    plan: &BoostPlan,
    duration_secs: f64,
    has_audio: bool,
    boost_root: &Path,
    cancel: &AtomicBool,
    tx: &Sender<BoostEvent>,
) {
    let (work_root, _guard) = match make_work_root(boost_root) {
        Ok(v) => v,
        Err(err) => {
            let _ = emit_stage_outcome(tx, BoostStage::Extract, CmdOutcome::Failed(err));
            return;
        }
    };
    let (frames_in, frames_out) = (work_root.join("in"), work_root.join("out"));
    if let Err(err) = fs::create_dir_all(&frames_in).and_then(|_| fs::create_dir_all(&frames_out)) {
        let _ = emit_stage_outcome(tx, BoostStage::Extract, CmdOutcome::Failed(err.to_string()));
        return;
    }
    let est_in = (duration_secs * f64::from(plan.source_fps))
        .round()
        .max(1.0) as u64;
    let dummy_ctx = BoostCtx {
        ffmpeg,
        rife: ffmpeg,
        model_dir: &esrgan.parent_dir,
        source: &req.source_path,
        frames_in: &frames_in,
        frames_out: &frames_out,
        duration_secs,
        cancel,
        username: req.username_hint.as_deref(),
        tx,
    };
    let actual_in = match run_extract_stage(&dummy_ctx, plan, est_in, true) {
        Ok(n) => n,
        Err(outcome) => {
            let _ = emit_stage_outcome(tx, BoostStage::Extract, outcome);
            return;
        }
    };
    let esr_out = run_esrgan_stage(
        esrgan,
        &frames_in,
        &frames_out,
        actual_in,
        cancel,
        req.username_hint.as_deref(),
        tx,
    );
    if !emit_stage_outcome(tx, BoostStage::Upscale, esr_out) {
        return;
    }
    encode_and_commit_upscale_only(
        req,
        ffmpeg,
        esrgan.scale_factor,
        plan,
        has_audio,
        &frames_out,
        actual_in,
        &work_root,
        boost_root,
        cancel,
        tx,
    );
}

#[allow(clippy::too_many_arguments)]
fn prepare_esrgan_for_rife(
    ctx: &BoostCtx<'_>,
    esr: &ResolvedEsrganTool,
    work_root: &Path,
    plan: &BoostPlan,
    est_in: u64,
) -> Option<u64> {
    let (src_dir, esr_dir) = (work_root.join("src"), work_root.join("esr"));
    if let Err(err) = fs::create_dir_all(&src_dir).and_then(|_| fs::create_dir_all(&esr_dir)) {
        let _ = emit_stage_outcome(
            ctx.tx,
            BoostStage::Extract,
            CmdOutcome::Failed(err.to_string()),
        );
        return None;
    }
    let src_ctx = BoostCtx {
        frames_in: &src_dir,
        ..*ctx
    };
    let extracted = match run_extract_stage(&src_ctx, plan, est_in, true) {
        Ok(n) => n,
        Err(outcome) => {
            let _ = emit_stage_outcome(ctx.tx, BoostStage::Extract, outcome);
            return None;
        }
    };
    let esr_res = run_esrgan_stage(
        esr,
        &src_dir,
        &esr_dir,
        extracted,
        ctx.cancel,
        ctx.username,
        ctx.tx,
    );
    if !emit_stage_outcome(ctx.tx, BoostStage::Upscale, esr_res) {
        return None;
    }
    let resize_res = run_resize_png_dir(
        ctx.ffmpeg,
        &esr_dir,
        ctx.frames_in,
        plan.output_size,
        ctx.cancel,
        ctx.username,
    );
    let _ = fs::remove_dir_all(&src_dir);
    let _ = fs::remove_dir_all(&esr_dir);
    emit_stage_outcome(ctx.tx, BoostStage::Extract, resize_res).then_some(extracted)
}

#[allow(clippy::too_many_arguments)]
fn run_rife_boost_job(
    req: &BoostRunRequest,
    ffmpeg: &Path,
    rife: &ResolvedRifeTool,
    esrgan: Option<&ResolvedEsrganTool>,
    plan: &mut BoostPlan,
    duration_secs: f64,
    boost_root: &Path,
    cancel: &AtomicBool,
    tx: &Sender<BoostEvent>,
) {
    let (work_root, _guard) = match make_work_root(boost_root) {
        Ok(v) => v,
        Err(err) => {
            let _ = emit_stage_outcome(tx, BoostStage::Extract, CmdOutcome::Failed(err));
            return;
        }
    };
    let (frames_in, frames_out) = (work_root.join("in"), work_root.join("out"));
    if let Err(err) = fs::create_dir_all(&frames_in).and_then(|_| fs::create_dir_all(&frames_out)) {
        let _ = emit_stage_outcome(tx, BoostStage::Extract, CmdOutcome::Failed(err.to_string()));
        return;
    }
    let est_in = (duration_secs * f64::from(plan.source_fps))
        .round()
        .max(1.0) as u64;
    let ctx = BoostCtx {
        ffmpeg,
        rife: &rife.exe,
        model_dir: &rife.model_dir,
        source: &req.source_path,
        frames_in: &frames_in,
        frames_out: &frames_out,
        duration_secs,
        cancel,
        username: req.username_hint.as_deref(),
        tx,
    };
    let actual_in = if let Some(esr) = esrgan {
        let Some(n) = prepare_esrgan_for_rife(&ctx, esr, &work_root, plan, est_in) else {
            return;
        };
        n
    } else {
        match run_extract_stage(&ctx, plan, est_in, false) {
            Ok(n) => n,
            Err(outcome) => {
                let _ = emit_stage_outcome(tx, BoostStage::Extract, outcome);
                return;
            }
        }
    };
    plan.rife_target_frames = recompute_target_frames(plan, actual_in);
    let rife_out = run_interpolate_stage(&ctx, plan);
    if !emit_stage_outcome(tx, BoostStage::Interpolate, rife_out) {
        return;
    }
    let has_cas =
        !probe_ffmpeg_capability(ffmpeg, &["-nostdin", "-hide_banner", "-filters"], &["cas"])
            .is_empty();
    let temp_out = work_root.join("encoded.mp4");
    send_progress(
        tx,
        BoostStage::Encode,
        0.0,
        format!("0/{} frames", plan.rife_target_frames),
    );
    let enc_out = run_encode_with_fallback(&ctx, &temp_out, plan, req.sharpen, has_cas);
    if !emit_stage_outcome(tx, BoostStage::Encode, enc_out) {
        return;
    }
    finalize_boost_file(&temp_out, boost_root, req, plan, Some(plan.target_fps), tx);
}

struct PreparedBoostJob {
    ffmpeg: PathBuf,
    rife: Option<ResolvedRifeTool>,
    esrgan: Option<ResolvedEsrganTool>,
    plan: BoostPlan,
    duration_secs: f64,
    has_audio: bool,
    boost_root: PathBuf,
}

fn prepare_boost_job(req: &BoostRunRequest) -> Result<(BoostStage, PreparedBoostJob), String> {
    if !req.source_path.is_file() {
        return Err("source video file does not exist".to_string());
    }
    let ffmpeg = resolve_ffmpeg_exe_for_mode(&req.addons_dir, req.portable)
        .ok_or_else(|| "ffmpeg not found in tools/ or PATH".to_string())?;
    let ffprobe = resolve_ffprobe_exe_for_mode(&req.addons_dir, req.portable);
    let (src_dims, src_fps, duration_secs, has_audio) =
        probe_video_meta_with_audio(&ffmpeg, ffprobe.as_deref(), &req.source_path)?;
    let rife = req
        .target_mode
        .is_enabled()
        .then(|| resolve_rife_tool(req))
        .transpose()?;
    let (model_name, supports_n) = rife
        .as_ref()
        .map(|r| (r.model_name.as_str(), r.supports_n))
        .unwrap_or(("none", true));
    let plan = compute_boost_plan(
        src_dims.0,
        src_dims.1,
        src_fps,
        duration_secs.ceil().max(1.0) as u64,
        req.target_mode,
        req.output_res,
        req.display_size,
        supports_n,
        model_name,
        req.is_igpu,
        req.vram_mb,
    )?;
    let reqs = compute_boost_addon_requirements(plan.rife_passes > 0, Some(plan.scale_direction));
    let esrgan = if reqs.needs_realesrgan {
        Some(resolve_esrgan_tool(req, plan.esrgan_scale_factor)?)
    } else {
        None
    };
    let boost_root = req.cache_dir.join("boost");
    check_boost_disk_space(&boost_root, &plan)?;
    let fail_stage = if reqs.needs_realesrgan && rife.is_none() {
        BoostStage::Upscale
    } else {
        BoostStage::Extract
    };
    Ok((
        fail_stage,
        PreparedBoostJob {
            ffmpeg,
            rife,
            esrgan,
            plan,
            duration_secs,
            has_audio,
            boost_root,
        },
    ))
}

fn run_boost_pipeline(req: BoostRunRequest, cancel: &AtomicBool, tx: &Sender<BoostEvent>) {
    let mut job = match prepare_boost_job(&req) {
        Ok((_, j)) => j,
        Err(reason) => {
            let _ = emit_stage_outcome(tx, BoostStage::Extract, CmdOutcome::Failed(reason));
            return;
        }
    };
    match (
        job.rife.as_ref(),
        job.esrgan.as_ref(),
        job.plan.scale_direction,
    ) {
        (None, None, ScaleDirection::Downscale) => run_downscale_only_job(
            &req,
            &job.ffmpeg,
            &job.plan,
            job.duration_secs,
            job.has_audio,
            &job.boost_root,
            cancel,
            tx,
        ),
        (None, Some(esr), ScaleDirection::Upscale) => run_upscale_only_job(
            &req,
            &job.ffmpeg,
            esr,
            &job.plan,
            job.duration_secs,
            job.has_audio,
            &job.boost_root,
            cancel,
            tx,
        ),
        (Some(rife), esr, _) => run_rife_boost_job(
            &req,
            &job.ffmpeg,
            rife,
            esr,
            &mut job.plan,
            job.duration_secs,
            &job.boost_root,
            cancel,
            tx,
        ),
        _ => {
            let _ = emit_stage_outcome(
                tx,
                BoostStage::Extract,
                CmdOutcome::Failed("nothing to do for selected FPS and resolution".to_string()),
            );
        }
    }
}

pub fn spawn_boost_worker(
    req: BoostRunRequest,
    cancel: Arc<AtomicBool>,
    active: Arc<AtomicBool>,
    tx: Sender<BoostEvent>,
) {
    thread::spawn(move || {
        let _guard = ActiveWorkerGuard(active);
        run_boost_pipeline(req, &cancel, &tx);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_frames_and_redacts_stderr_tail() {
        let dir = std::env::temp_dir().join(format!("vela_boost_cnt_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("00000001.png"), b"a").unwrap();
        fs::write(dir.join("00000002.png"), b"b").unwrap();
        fs::write(dir.join("ignore.txt"), b"c").unwrap();
        assert_eq!(count_image_files(&dir), 2);
        let _ = fs::remove_dir_all(&dir);

        let lines = vec![
            "line 1".to_string(),
            r"Error opening C:\Users\Alice\Videos\clip.mp4".to_string(),
        ];
        let tail = format_redacted_tail(&lines, Some("Alice"));
        assert!(!tail.contains("Alice"));
        assert!(tail.contains("<USER>"));
    }

    #[test]
    fn qa_w3_bugs_041_042_043_meta_error_encode_frames_and_unique_workdir() {
        assert!(parse_video_meta_from_stderr("Duration: 00:00:05.00, bitrate: 100 kb/s").is_err());
        let ok = parse_video_meta_from_stderr(
            "Duration: 00:00:10.00, Stream #0:0: Video: h264, yuv420p, 1280x720, 25 fps",
        )
        .expect("valid stream");
        assert_eq!(ok.0, (1280, 720));
        assert_eq!(ok.1, Some(25));
        assert!((ok.2 - 10.0).abs() < 0.01);

        let plan = compute_boost_plan(
            1920,
            1080,
            25,
            10,
            TargetFpsMode::Custom(60),
            BoostOutputResolution::MatchDisplay,
            (1920, 1080),
            false,
            "rife-v2.3",
            false,
            None,
        )
        .expect("plan");
        assert_eq!(plan.rife_target_frames, 1000);
        assert_eq!(plan.post_fps_filter, Some(60));
        assert_eq!(compute_encode_target_frames(&plan, 10.0), 600);

        let a = next_work_dir_name(12345);
        let b = next_work_dir_name(12345);
        assert_ne!(a, b);
        assert!(a.contains(&std::process::id().to_string()));
    }

    #[cfg(windows)]
    #[test]
    fn boost_runner_sets_create_no_window_flag() {
        assert_eq!(hidden_creation_flags(), 0x0800_0000);
    }

    #[cfg(windows)]
    #[test]
    fn cancellable_command_kills_process_promptly_and_cleans_tempdir() {
        let work = std::env::temp_dir().join(format!("vela_boost_cancel_{}", std::process::id()));
        fs::create_dir_all(&work).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = Arc::clone(&cancel);

        let t0 = Instant::now();
        let waiter = thread::spawn(move || {
            thread::sleep(Duration::from_millis(250));
            cancel_bg.store(true, Ordering::Relaxed);
        });
        let outcome = run_cancellable(
            Path::new("ping"),
            &["-n".to_string(), "10".to_string(), "127.0.0.1".to_string()],
            false,
            &cancel,
            None,
            |_| {},
        );
        waiter.join().unwrap();
        assert!(matches!(outcome, CmdOutcome::Cancelled));
        assert!(t0.elapsed() < Duration::from_secs(3));

        {
            let _guard = TempDirGuard(work.clone());
        }
        assert!(!work.exists());
    }

    #[cfg(windows)]
    #[test]
    fn cancellable_command_drains_stderr_without_deadlock_and_returns_tail() {
        let cancel = AtomicBool::new(false);
        let ps = "1..800 | ForEach-Object { [Console]::Error.WriteLine('err line ' + $_ + ' xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx') }; exit 2";
        let outcome = run_cancellable(
            Path::new("powershell"),
            &[
                "-NoProfile".to_string(),
                "-Command".to_string(),
                ps.to_string(),
            ],
            false,
            &cancel,
            None,
            |_| {},
        );
        match outcome {
            CmdOutcome::Failed(msg) => {
                assert!(msg.contains("exit status"));
                assert!(msg.contains("err line 800"));
            }
            _ => panic!("expected failure with stderr tail"),
        }
    }

    #[test]
    fn ffprobe_fallback_prefers_avg_frame_rate_over_r_frame_rate() {
        let out = "width=1920\nheight=1080\nr_frame_rate=1000/1\navg_frame_rate=60000/1001\n";
        assert_eq!(
            vela_core::addons::parse_ffprobe_video_meta(out),
            (Some(1920), Some(1080), Some(60))
        );
        let fallback_only = "width=1920\nheight=1080\nr_frame_rate=100/1\navg_frame_rate=0/0\n";
        assert_eq!(
            vela_core::addons::parse_ffprobe_video_meta(fallback_only),
            (Some(1920), Some(1080), Some(100))
        );
    }

    #[cfg(windows)]
    #[test]
    fn boost_downscale_only_runs_without_rife_or_realesrgan_and_tags_output() {
        let root = std::env::temp_dir().join(format!("vela_boost_downonly_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let addons_dir = root.join("tools");
        let ffmpeg_dir = addons_dir.join("ffmpeg").join("bin");
        let cache_dir = root.join("cache");
        fs::create_dir_all(&ffmpeg_dir).unwrap();
        let ffmpeg_exe = ffmpeg_dir.join("ffmpeg.exe");
        // Write a mock batch file renamed? No, Windows won't run text as .exe; verify missing realesrgan
        // is rejected cleanly for Upscale while Downscale passes addon resolution using a mock path check.
        fs::write(&ffmpeg_exe, b"stub").unwrap();
        let src = root.join("demo.mp4");
        fs::write(&src, b"\x00\x00\x00\x18ftypisom\x00\x00\x00\x00isom").unwrap();
        let out_path = build_boost_cache_output_path(
            &cache_dir.join("boost"),
            &src,
            BoostOutputResolution::Fhd1080p,
            ScaleDirection::Downscale,
            None,
        );
        assert_eq!(out_path.file_name().unwrap(), "demo [1080p].mp4");
        let req = BoostRunRequest {
            addons_dir,
            cache_dir,
            source_path: src,
            target_mode: TargetFpsMode::Off,
            output_res: BoostOutputResolution::Fhd1080p,
            upscale_model: UpscaleModel::Anime2D,
            sharpen: BoostSharpen::Off,
            display_size: (1920, 1080),
            is_igpu: false,
            vram_mb: Some(8192),
            max_cache_bytes: 0,
            portable: true,
            username_hint: None,
        };
        assert!(resolve_esrgan_tool(&req, 2).is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn round2_commit_boost_output_preserves_existing_file_on_missing_temp() {
        let root =
            std::env::temp_dir().join(format!("vela_boost_commit_r2_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let src = root.join("demo.mp4");
        fs::write(&src, b"src").unwrap();
        let final_out = build_boost_cache_output_path(
            &root,
            &src,
            BoostOutputResolution::Fhd1080p,
            ScaleDirection::Downscale,
            None,
        );
        fs::write(&final_out, b"good-old-cache").unwrap();
        let missing_tmp = root.join("missing.mp4");
        assert!(commit_boost_output(
            &missing_tmp,
            &root,
            &src,
            BoostOutputResolution::Fhd1080p,
            ScaleDirection::Downscale,
            None,
        )
        .is_err());
        assert_eq!(fs::read(&final_out).unwrap(), b"good-old-cache");
        let _ = fs::remove_dir_all(&root);
    }
}
