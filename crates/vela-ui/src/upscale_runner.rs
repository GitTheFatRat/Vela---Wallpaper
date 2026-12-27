use std::collections::VecDeque;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use vela_core::addons::validate_realesrgan_models_dir;
use vela_core::diagnostics::redact_personal_paths;
use vela_core::library::validate_media_file_header;
use vela_core::package::PackageKind;
use vela_core::upscale::{
    build_downscale_ffmpeg_args, build_unique_upscale_output_path, build_upscale_encode_args,
    build_upscale_extract_args, build_upscale_probe_args, build_upscale_realesrgan_args,
    count_png_files, effective_realesrgan_scale, finalize_upscale_part, parse_upscale_probe_json,
    plan_scale_dimensions, select_upscale_model, validate_upscale_probe, ScaleDirection,
    UpscaleDimensions, UpscaleModel, UpscaleProgress, UpscaleTarget, UpscaleTempGuard,
};

use crate::boost_runner::hidden_creation_flags;

const POLL_INTERVAL: Duration = Duration::from_millis(60);
const MONITOR_INTERVAL: Duration = Duration::from_millis(150);
const MAX_STDERR_LINES: usize = 20;
const MAX_STDOUT_BYTES: u64 = 1024 * 1024;

/// Holds the active child process so Cancel or shutdown can terminate it immediately.
#[derive(Clone, Default)]
pub struct ChildAbortHandle {
    inner: Arc<Mutex<Option<Child>>>,
}

impl ChildAbortHandle {
    pub fn abort(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            if let Some(ref mut child) = *guard {
                let _ = child.kill();
            }
        }
    }

    fn set(&self, child: Child) {
        if let Ok(mut guard) = self.inner.lock() {
            *guard = Some(child);
        }
    }

    fn clear_and_kill_if_needed(&self, kill: bool) {
        if let Ok(mut guard) = self.inner.lock() {
            if let Some(mut child) = guard.take() {
                if kill {
                    let _ = child.kill();
                }
                let _ = child.wait();
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct UpscaleTools {
    pub ffmpeg_exe: PathBuf,
    pub ffprobe_exe: PathBuf,
    pub realesrgan_exe: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct UpscaleRequest {
    pub base_dir: PathBuf,
    pub source_path: PathBuf,
    pub target: UpscaleTarget,
    pub style: UpscaleModel,
    pub tools: UpscaleTools,
    pub username_hint: Option<String>,
}

#[derive(Debug, Clone)]
pub enum UpscaleEvent {
    Progress(UpscaleProgress),
    Cancelled,
    Failed(String),
}

struct PartFileGuard {
    path: PathBuf,
    armed: bool,
}

impl PartFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PartFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

enum CmdResult {
    Finished(Vec<u8>),
    Cancelled,
    Failed(String),
}

fn configure_hidden_command(cmd: &mut Command, pipe_stdout: bool) {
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

fn spawn_stdout_drain(stdout: Option<std::process::ChildStdout>) -> JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut out = Vec::new();
        if let Some(stream) = stdout {
            let _ = stream.take(MAX_STDOUT_BYTES).read_to_end(&mut out);
        }
        out
    })
}

fn format_tail(lines: &[String], username_hint: Option<&str>) -> String {
    let joined = lines
        .iter()
        .rev()
        .take(5)
        .rev()
        .cloned()
        .collect::<Vec<_>>()
        .join(" | ");
    let clean = redact_personal_paths(&joined, username_hint);
    let len = clean.chars().count();
    if len > 320 {
        clean.chars().skip(len - 320).collect()
    } else {
        clean
    }
}

fn run_abortable_command(
    exe: &Path,
    args: &[String],
    cwd: Option<&Path>,
    pipe_stdout: bool,
    cancel: &AtomicBool,
    abort_handle: &ChildAbortHandle,
    username_hint: Option<&str>,
) -> CmdResult {
    if cancel.load(Ordering::Acquire) {
        return CmdResult::Cancelled;
    }
    let mut cmd = Command::new(exe);
    cmd.args(args);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    configure_hidden_command(&mut cmd, pipe_stdout);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => return CmdResult::Failed(format!("spawn {}: {err}", exe.display())),
    };
    let stderr_handle = spawn_stderr_drain(child.stderr.take());
    let stdout_handle = pipe_stdout.then(|| spawn_stdout_drain(child.stdout.take()));
    abort_handle.set(child);
    let status = wait_for_child_or_cancel(cancel, abort_handle);
    let stderr_lines = stderr_handle.join().unwrap_or_default();
    let stdout_bytes = stdout_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    match status {
        WaitOutcome::Cancelled => CmdResult::Cancelled,
        WaitOutcome::Exited(st) if st.success() => CmdResult::Finished(stdout_bytes),
        WaitOutcome::Exited(st) => {
            let tail = format_tail(&stderr_lines, username_hint);
            let reason = if tail.is_empty() {
                format!("exit {st}")
            } else {
                tail
            };
            CmdResult::Failed(reason)
        }
        WaitOutcome::Error(err) => CmdResult::Failed(err),
    }
}

enum WaitOutcome {
    Exited(std::process::ExitStatus),
    Cancelled,
    Error(String),
}

fn wait_for_child_or_cancel(cancel: &AtomicBool, abort_handle: &ChildAbortHandle) -> WaitOutcome {
    loop {
        if cancel.load(Ordering::Acquire) {
            abort_handle.clear_and_kill_if_needed(true);
            return WaitOutcome::Cancelled;
        }
        let poll = {
            let Ok(mut guard) = abort_handle.inner.lock() else {
                return WaitOutcome::Error("child handle mutex poisoned".to_string());
            };
            match guard.as_mut() {
                Some(child) => match child.try_wait() {
                    Ok(Some(status)) => {
                        let _ = guard.take();
                        Some(WaitOutcome::Exited(status))
                    }
                    Ok(None) => None,
                    Err(err) => {
                        let _ = guard.take();
                        Some(WaitOutcome::Error(format!("wait failed: {err}")))
                    }
                },
                None => Some(WaitOutcome::Cancelled),
            }
        };
        if let Some(outcome) = poll {
            return outcome;
        }
        thread::sleep(POLL_INTERVAL);
    }
}

type EventSink = Arc<Mutex<Box<dyn FnMut(UpscaleEvent) + Send>>>;

fn spawn_out_monitor(
    out_dir: PathBuf,
    total_frames: u64,
    stop: Arc<AtomicBool>,
    emit: EventSink,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut last_done = 0u64;
        while !stop.load(Ordering::Acquire) {
            let done = count_png_files(&out_dir).min(total_frames);
            if done != last_done {
                last_done = done;
                if let Ok(mut cb) = emit.lock() {
                    cb(UpscaleEvent::Progress(UpscaleProgress::Upscaling {
                        done_frames: done,
                        total_frames,
                    }));
                }
            }
            thread::sleep(MONITOR_INTERVAL);
        }
    })
}

struct RunCtx<'a> {
    req: &'a UpscaleRequest,
    cancel: &'a AtomicBool,
    abort_handle: &'a ChildAbortHandle,
    emit: &'a EventSink,
}

fn run_realesrgan_step(
    ctx: &RunCtx<'_>,
    temp: &UpscaleTempGuard,
    realesrgan_exe: &Path,
    realesrgan_parent: &Path,
    scale: u32,
    model_name: &str,
    total_frames: u64,
) -> CmdResult {
    emit_event(
        ctx.emit,
        UpscaleEvent::Progress(UpscaleProgress::Upscaling {
            done_frames: 0,
            total_frames,
        }),
    );
    let stop_monitor = Arc::new(AtomicBool::new(false));
    let monitor = spawn_out_monitor(
        temp.out_dir.clone(),
        total_frames,
        Arc::clone(&stop_monitor),
        Arc::clone(ctx.emit),
    );
    let esr_args = build_upscale_realesrgan_args(&temp.in_dir, &temp.out_dir, scale, model_name);
    let res = run_abortable_command(
        realesrgan_exe,
        &esr_args,
        Some(realesrgan_parent),
        false,
        ctx.cancel,
        ctx.abort_handle,
        ctx.req.username_hint.as_deref(),
    );
    stop_monitor.store(true, Ordering::Release);
    let _ = monitor.join();
    res
}

fn emit_event(emit: &EventSink, event: UpscaleEvent) {
    if let Ok(mut cb) = emit.lock() {
        cb(event);
    }
}

struct PlannedUpscale {
    realesrgan_exe: PathBuf,
    realesrgan_parent: PathBuf,
    fps: f64,
    dims: UpscaleDimensions,
    has_audio: bool,
    model_name: String,
}

fn probe_video_for_scale(
    ctx: &RunCtx<'_>,
) -> Result<(vela_core::upscale::UpscaleProbe, UpscaleDimensions), UpscaleEvent> {
    validate_media_file_header(&ctx.req.source_path, PackageKind::Video)
        .map_err(|err| UpscaleEvent::Failed(err.to_string()))?;
    let probe_args = build_upscale_probe_args(&ctx.req.source_path);
    let probe_stdout = match run_abortable_command(
        &ctx.req.tools.ffprobe_exe,
        &probe_args,
        None,
        true,
        ctx.cancel,
        ctx.abort_handle,
        ctx.req.username_hint.as_deref(),
    ) {
        CmdResult::Finished(bytes) => bytes,
        CmdResult::Cancelled => return Err(UpscaleEvent::Cancelled),
        CmdResult::Failed(reason) => return Err(UpscaleEvent::Failed(format!("probe: {reason}"))),
    };
    let probe = parse_upscale_probe_json(&String::from_utf8_lossy(&probe_stdout))
        .map_err(|err| UpscaleEvent::Failed(err.to_string()))?;
    let dims = plan_scale_dimensions(probe.width, probe.height, ctx.req.target)
        .map_err(|err| UpscaleEvent::Failed(err.to_string()))?
        .ok_or_else(|| UpscaleEvent::Failed("no target resolution selected".to_string()))?;
    Ok((probe, dims))
}

fn run_downscale_and_commit(
    ctx: &RunCtx<'_>,
    dims: UpscaleDimensions,
    has_audio: bool,
) -> Result<PathBuf, UpscaleEvent> {
    emit_event(
        ctx.emit,
        UpscaleEvent::Progress(UpscaleProgress::Downscaling),
    );
    let dest_path = build_unique_upscale_output_path(&ctx.req.source_path, ctx.req.target);
    let part_path = dest_path.with_extension("part.mp4");
    let mut part_guard = PartFileGuard::new(part_path.clone());
    let args = build_downscale_ffmpeg_args(&ctx.req.source_path, dims, has_audio, &part_path);
    match run_abortable_command(
        &ctx.req.tools.ffmpeg_exe,
        &args,
        None,
        false,
        ctx.cancel,
        ctx.abort_handle,
        ctx.req.username_hint.as_deref(),
    ) {
        CmdResult::Finished(_) => {}
        CmdResult::Cancelled => return Err(UpscaleEvent::Cancelled),
        CmdResult::Failed(reason) => {
            return Err(UpscaleEvent::Failed(format!("downscale: {reason}")))
        }
    }
    if ctx.cancel.load(Ordering::Acquire) {
        return Err(UpscaleEvent::Cancelled);
    }
    finalize_upscale_part(&part_path, &dest_path)
        .map_err(|err| UpscaleEvent::Failed(err.to_string()))?;
    part_guard.disarm();
    emit_event(
        ctx.emit,
        UpscaleEvent::Progress(UpscaleProgress::Completed(dest_path.clone())),
    );
    Ok(dest_path)
}

fn plan_upscale_tools(
    ctx: &RunCtx<'_>,
    probe: &vela_core::upscale::UpscaleProbe,
    mut dims: UpscaleDimensions,
) -> Result<PlannedUpscale, UpscaleEvent> {
    validate_upscale_probe(probe).map_err(|err| UpscaleEvent::Failed(err.to_string()))?;
    let realesrgan_exe =
        ctx.req.tools.realesrgan_exe.clone().ok_or_else(|| {
            UpscaleEvent::Failed("realesrgan-ncnn-vulkan is required".to_string())
        })?;
    let realesrgan_parent = realesrgan_exe
        .parent()
        .ok_or_else(|| UpscaleEvent::Failed("invalid realesrgan path".to_string()))?
        .to_path_buf();
    let models = validate_realesrgan_models_dir(&realesrgan_parent)
        .map_err(|err| UpscaleEvent::Failed(err.to_string()))?;
    let model_name = select_upscale_model(ctx.req.style, &models, dims.scale_factor)
        .map_err(|err| UpscaleEvent::Failed(err.to_string()))?;
    dims.scale_factor = effective_realesrgan_scale(&model_name, dims.scale_factor);
    Ok(PlannedUpscale {
        realesrgan_exe,
        realesrgan_parent,
        fps: probe.fps,
        dims,
        has_audio: probe.has_audio,
        model_name,
    })
}

fn run_encode_and_commit(
    ctx: &RunCtx<'_>,
    temp: &UpscaleTempGuard,
    plan: &PlannedUpscale,
) -> Result<PathBuf, UpscaleEvent> {
    emit_event(ctx.emit, UpscaleEvent::Progress(UpscaleProgress::Encoding));
    let dest_path = build_unique_upscale_output_path(&ctx.req.source_path, ctx.req.target);
    let part_path = dest_path.with_extension("part.mp4");
    let mut part_guard = PartFileGuard::new(part_path.clone());
    let encode_args = build_upscale_encode_args(
        &temp.out_dir,
        &ctx.req.source_path,
        plan.fps,
        plan.dims,
        plan.has_audio,
        &part_path,
    );
    match run_abortable_command(
        &ctx.req.tools.ffmpeg_exe,
        &encode_args,
        None,
        false,
        ctx.cancel,
        ctx.abort_handle,
        ctx.req.username_hint.as_deref(),
    ) {
        CmdResult::Finished(_) => {}
        CmdResult::Cancelled => return Err(UpscaleEvent::Cancelled),
        CmdResult::Failed(reason) => return Err(UpscaleEvent::Failed(format!("encode: {reason}"))),
    }
    if ctx.cancel.load(Ordering::Acquire) {
        return Err(UpscaleEvent::Cancelled);
    }
    finalize_upscale_part(&part_path, &dest_path)
        .map_err(|err| UpscaleEvent::Failed(err.to_string()))?;
    part_guard.disarm();
    emit_event(
        ctx.emit,
        UpscaleEvent::Progress(UpscaleProgress::Completed(dest_path.clone())),
    );
    Ok(dest_path)
}

/// Runs bidirectional scaling: direct FFmpeg Lanczos for `Downscale`, 3-step Real-ESRGAN for `Upscale`.
pub fn execute_upscale_pipeline(
    req: UpscaleRequest,
    cancel: Arc<AtomicBool>,
    abort_handle: ChildAbortHandle,
    on_event: impl FnMut(UpscaleEvent) + Send + 'static,
) -> Result<PathBuf, UpscaleEvent> {
    let emit: EventSink = Arc::new(Mutex::new(Box::new(on_event)));
    let ctx = RunCtx {
        req: &req,
        cancel: &cancel,
        abort_handle: &abort_handle,
        emit: &emit,
    };
    let (probe, dims) = probe_video_for_scale(&ctx)?;
    match dims.direction {
        ScaleDirection::Same => {
            return Err(UpscaleEvent::Failed(
                "output resolution matches source resolution".to_string(),
            ));
        }
        ScaleDirection::Downscale => {
            return run_downscale_and_commit(&ctx, dims, probe.has_audio);
        }
        ScaleDirection::Upscale => {}
    }
    let plan = plan_upscale_tools(&ctx, &probe, dims)?;
    let temp = UpscaleTempGuard::create(&req.base_dir)
        .map_err(|err| UpscaleEvent::Failed(err.to_string()))?;
    emit_event(
        ctx.emit,
        UpscaleEvent::Progress(UpscaleProgress::Extracting),
    );
    let extract_args = build_upscale_extract_args(&req.source_path, &temp.in_dir);
    match run_abortable_command(
        &req.tools.ffmpeg_exe,
        &extract_args,
        None,
        false,
        ctx.cancel,
        ctx.abort_handle,
        req.username_hint.as_deref(),
    ) {
        CmdResult::Finished(_) => {}
        CmdResult::Cancelled => return Err(UpscaleEvent::Cancelled),
        CmdResult::Failed(reason) => {
            return Err(UpscaleEvent::Failed(format!("extract: {reason}")))
        }
    }
    let extracted_frames = count_png_files(&temp.in_dir);
    if extracted_frames == 0 {
        return Err(UpscaleEvent::Failed(
            "extract produced zero PNG frames".to_string(),
        ));
    }
    match run_realesrgan_step(
        &ctx,
        &temp,
        &plan.realesrgan_exe,
        &plan.realesrgan_parent,
        plan.dims.scale_factor,
        &plan.model_name,
        extracted_frames,
    ) {
        CmdResult::Finished(_) => {}
        CmdResult::Cancelled => return Err(UpscaleEvent::Cancelled),
        CmdResult::Failed(reason) => {
            return Err(UpscaleEvent::Failed(format!("upscale: {reason}")))
        }
    }
    if count_png_files(&temp.out_dir) == 0 {
        return Err(UpscaleEvent::Failed(
            "realesrgan produced zero PNG frames".to_string(),
        ));
    }
    run_encode_and_commit(&ctx, &temp, &plan)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicU64;

    use super::*;

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "vela_upscale_runner_{label}_{}_{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_valid_mp4(path: &Path) {
        let mut mp4 = vec![0u8; 32];
        mp4[4..8].copy_from_slice(b"ftyp");
        fs::write(path, mp4).unwrap();
    }

    #[cfg(windows)]
    fn write_mock_tools(
        tools_dir: &Path,
        corrupt_encode: bool,
        slow_upscale: bool,
    ) -> UpscaleTools {
        let esr_dir = tools_dir.join("realesrgan");
        let models_dir = esr_dir.join("models");
        fs::create_dir_all(&models_dir).unwrap();
        fs::write(models_dir.join("realesr-animevideov3-x2.param"), b"p").unwrap();
        fs::write(models_dir.join("realesr-animevideov3-x2.bin"), b"b").unwrap();

        let ffprobe_exe = tools_dir.join("ffprobe.cmd");
        fs::write(
            &ffprobe_exe,
            concat!(
                "@echo off\r\n",
                "echo {\"streams\":[{\"codec_type\":\"video\",\"width\":1920,\"height\":1080,\"r_frame_rate\":\"60/1\",\"nb_frames\":\"2\",\"duration\":\"0.033\"},{\"codec_type\":\"audio\"}]}\r\n"
            ),
        )
        .unwrap();

        let encode_body = if corrupt_encode {
            "echo baddata> \"%LAST%\"\r\n"
        } else {
            "powershell -NoProfile -Command \"$b=New-Object byte[] 32; $b[4]=0x66; $b[5]=0x74; $b[6]=0x79; $b[7]=0x70; [IO.File]::WriteAllBytes($env:LAST,$b)\"\r\n"
        };
        let ffmpeg_exe = tools_dir.join("ffmpeg.cmd");
        fs::write(
            &ffmpeg_exe,
            format!(
                concat!(
                    "@echo off\r\n",
                    "set \"MODE=extract\"\r\n",
                    "set \"LAST=\"\r\n",
                    ":loop\r\n",
                    "if \"%~1\"==\"\" goto done\r\n",
                    "if \"%~1\"==\"-framerate\" set \"MODE=encode\"\r\n",
                    "set \"LAST=%~1\"\r\n",
                    "shift\r\n",
                    "goto loop\r\n",
                    ":done\r\n",
                    "if \"%MODE%\"==\"encode\" goto do_encode\r\n",
                    "for %%F in (\"%LAST%\") do set \"OUTD=%%~dpF\"\r\n",
                    "echo png1> \"%OUTD%frame_00000001.png\"\r\n",
                    "echo png2> \"%OUTD%frame_00000002.png\"\r\n",
                    "exit /b 0\r\n",
                    ":do_encode\r\n",
                    "{}\r\n",
                    "exit /b 0\r\n"
                ),
                encode_body.trim_end()
            ),
        )
        .unwrap();

        let upscale_body = if slow_upscale {
            "echo started> \"%OUTD%\\started.txt\"\r\nping -n 4 127.0.0.1 >nul\r\n"
        } else {
            "echo png1> \"%OUTD%\\frame_00000001.png\"\r\necho png2> \"%OUTD%\\frame_00000002.png\"\r\n"
        };
        let realesrgan_exe = esr_dir.join("realesrgan-ncnn-vulkan.cmd");
        fs::write(
            &realesrgan_exe,
            format!(
                concat!(
                    "@echo off\r\n",
                    "set \"OUTD=\"\r\n",
                    ":loop\r\n",
                    "if \"%~1\"==\"\" goto done\r\n",
                    "if \"%~1\"==\"-o\" set \"OUTD=%~2\"\r\n",
                    "shift\r\n",
                    "goto loop\r\n",
                    ":done\r\n",
                    "{}\r\n",
                    "exit /b 0\r\n"
                ),
                upscale_body.trim_end()
            ),
        )
        .unwrap();

        UpscaleTools {
            ffmpeg_exe,
            ffprobe_exe,
            realesrgan_exe: Some(realesrgan_exe),
        }
    }

    #[cfg(windows)]
    #[test]
    fn downscale_skips_realesrgan_and_same_resolution_skips() {
        let root = temp_dir("downscale");
        let base_dir = root.join("base");
        let tools_dir = root.join("tools");
        fs::create_dir_all(&tools_dir).unwrap();
        let ffprobe_exe = tools_dir.join("ffprobe.cmd");
        fs::write(
            &ffprobe_exe,
            concat!(
                "@echo off\r\n",
                "echo {\"streams\":[{\"codec_type\":\"video\",\"width\":3840,\"height\":2160,\"r_frame_rate\":\"60/1\",\"nb_frames\":\"2\",\"duration\":\"0.033\"},{\"codec_type\":\"audio\"}]}\r\n"
            ),
        )
        .unwrap();
        let ffmpeg_exe = tools_dir.join("ffmpeg.cmd");
        fs::write(
            &ffmpeg_exe,
            concat!(
                "@echo off\r\n",
                "set \"LAST=\"\r\n",
                ":loop\r\n",
                "if \"%~1\"==\"\" goto done\r\n",
                "set \"LAST=%~1\"\r\n",
                "shift\r\n",
                "goto loop\r\n",
                ":done\r\n",
                "powershell -NoProfile -Command \"$b=New-Object byte[] 32; $b[4]=0x66; $b[5]=0x74; $b[6]=0x79; $b[7]=0x70; [IO.File]::WriteAllBytes($env:LAST,$b)\"\r\n",
                "exit /b 0\r\n"
            ),
        )
        .unwrap();
        let src = root.join("demo.mp4");
        write_valid_mp4(&src);

        let events = Arc::new(Mutex::new(Vec::new()));
        let events_bg = Arc::clone(&events);
        let out = execute_upscale_pipeline(
            UpscaleRequest {
                base_dir: base_dir.clone(),
                source_path: src.clone(),
                target: UpscaleTarget::Fhd1080p,
                style: UpscaleModel::Anime2D,
                tools: UpscaleTools {
                    ffmpeg_exe: ffmpeg_exe.clone(),
                    ffprobe_exe: ffprobe_exe.clone(),
                    realesrgan_exe: None,
                },
                username_hint: None,
            },
            Arc::new(AtomicBool::new(false)),
            ChildAbortHandle::default(),
            move |ev| {
                if let Ok(mut list) = events_bg.lock() {
                    list.push(ev);
                }
            },
        )
        .unwrap();
        assert_eq!(out.file_name().unwrap(), "demo [1080p].mp4");
        assert!(events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, UpscaleEvent::Progress(UpscaleProgress::Downscaling))));

        // Same resolution (3840x2160 -> 4K) skips cleanly without running tools.
        let same_res = execute_upscale_pipeline(
            UpscaleRequest {
                base_dir,
                source_path: src,
                target: UpscaleTarget::Uhd4K,
                style: UpscaleModel::Anime2D,
                tools: UpscaleTools {
                    ffmpeg_exe,
                    ffprobe_exe,
                    realesrgan_exe: None,
                },
                username_hint: None,
            },
            Arc::new(AtomicBool::new(false)),
            ChildAbortHandle::default(),
            |_| {},
        );
        assert!(
            matches!(same_res, Err(UpscaleEvent::Failed(ref m)) if m.contains("matches source"))
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn upscale_mock_pipeline_three_steps_and_temp_cleanup() {
        let root = temp_dir("happy");
        let base_dir = root.join("base");
        let tools = write_mock_tools(&root.join("tools"), false, false);
        let src = root.join("demo.mp4");
        write_valid_mp4(&src);

        let events = Arc::new(Mutex::new(Vec::new()));
        let events_bg = Arc::clone(&events);
        let req = UpscaleRequest {
            base_dir: base_dir.clone(),
            source_path: src,
            target: UpscaleTarget::Qhd2K,
            style: UpscaleModel::Anime2D,
            tools,
            username_hint: None,
        };
        let out = execute_upscale_pipeline(
            req,
            Arc::new(AtomicBool::new(false)),
            ChildAbortHandle::default(),
            move |ev| {
                if let Ok(mut list) = events_bg.lock() {
                    list.push(ev);
                }
            },
        )
        .unwrap();

        assert_eq!(out.file_name().unwrap(), "demo [2K].mp4");
        assert!(out.is_file());
        let recorded = events.lock().unwrap();
        assert!(recorded
            .iter()
            .any(|e| matches!(e, UpscaleEvent::Progress(UpscaleProgress::Extracting))));
        assert!(recorded
            .iter()
            .any(|e| matches!(e, UpscaleEvent::Progress(UpscaleProgress::Upscaling { .. }))));
        assert!(recorded
            .iter()
            .any(|e| matches!(e, UpscaleEvent::Progress(UpscaleProgress::Encoding))));
        assert!(recorded
            .iter()
            .any(|e| matches!(e, UpscaleEvent::Progress(UpscaleProgress::Completed(_)))));

        // Temp directory must be fully removed by RAII guard.
        let temp_root = base_dir.join("temp");
        let leftover = fs::read_dir(&temp_root).map(|it| it.count()).unwrap_or(0);
        assert_eq!(leftover, 0);
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn upscale_corrupt_encode_part_rejected_and_temp_cleaned() {
        let root = temp_dir("corrupt");
        let base_dir = root.join("base");
        let tools = write_mock_tools(&root.join("tools"), true, false);
        let src = root.join("demo.mp4");
        write_valid_mp4(&src);

        let req = UpscaleRequest {
            base_dir: base_dir.clone(),
            source_path: src,
            target: UpscaleTarget::Qhd2K,
            style: UpscaleModel::Anime2D,
            tools,
            username_hint: None,
        };
        let res = execute_upscale_pipeline(
            req,
            Arc::new(AtomicBool::new(false)),
            ChildAbortHandle::default(),
            |_| {},
        );
        match res {
            Err(UpscaleEvent::Failed(reason)) => {
                assert!(
                    reason.contains("media")
                        || reason.contains("header")
                        || reason.contains("mp4")
                        || reason.contains("valid"),
                    "expected header validation error on corrupt encode output, got: {reason}"
                );
            }
            other => panic!("expected Failed on corrupt encode output, got {other:?}"),
        }
        assert!(!root.join("demo [2K].mp4").exists());
        assert!(!root.join("demo [2K].part.mp4").exists());
        let leftover = fs::read_dir(base_dir.join("temp"))
            .map(|it| it.count())
            .unwrap_or(0);
        assert_eq!(leftover, 0);
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn upscale_cancel_kills_child_and_cleans_temp_dir() {
        let root = temp_dir("cancel");
        let base_dir = root.join("base");
        let tools = write_mock_tools(&root.join("tools"), false, true);
        let src = root.join("demo.mp4");
        write_valid_mp4(&src);

        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = Arc::clone(&cancel);
        let abort = ChildAbortHandle::default();
        let abort_bg = abort.clone();
        let req = UpscaleRequest {
            base_dir: base_dir.clone(),
            source_path: src,
            target: UpscaleTarget::Uhd4K,
            style: UpscaleModel::Anime2D,
            tools,
            username_hint: None,
        };
        let handle =
            thread::spawn(move || execute_upscale_pipeline(req, cancel_bg, abort_bg, |_| {}));
        thread::sleep(Duration::from_millis(350));
        cancel.store(true, Ordering::Release);
        abort.abort();
        let res = handle.join().unwrap();
        assert!(matches!(res, Err(UpscaleEvent::Cancelled)));
        assert!(!root.join("demo [4K].mp4").exists());
        let leftover = fs::read_dir(base_dir.join("temp"))
            .map(|it| it.count())
            .unwrap_or(0);
        assert_eq!(leftover, 0);
        let _ = fs::remove_dir_all(&root);
    }
}
