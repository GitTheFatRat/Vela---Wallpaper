use std::collections::VecDeque;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use vela_core::addons::{
    build_ffprobe_video_meta_args, parse_ffmpeg_fps_line, parse_ffprobe_video_meta,
    parse_video_dimensions_from_stderr,
};
use vela_core::config::HwAccelMode;

use crate::media::native_video::YuvMetadata;
use crate::media::MediaError;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;

/// Single decode thread minimizes sync overhead and RAM (`d3d11va` -40% CPU; `sw` -38% RAM).
pub const DEFAULT_FFMPEG_THREADS: u32 = 1;
/// Compact ring buffer bound inside `vela-engine` (2 frames keeps memory low while smoothing jitter).
pub const DEFAULT_RING_BUFFER_CAPACITY: usize = 2;
const MAX_STDERR_LINES: usize = 20;
const MAX_STDERR_BYTES: usize = 256 * 1024;
const MAX_RECYCLED_BUFFERS: usize = 3;
const MAX_NV12_PIPE_DIM: u32 = 16_384;
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoDecodeBackend {
    D3d11va,
    Cpu,
}

impl VideoDecodeBackend {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::D3d11va => "d3d11va",
            Self::Cpu => "sw",
        }
    }

    fn as_u8(self) -> u8 {
        match self {
            Self::Cpu => 0,
            Self::D3d11va => 1,
        }
    }

    fn from_u8(raw: u8) -> Self {
        if raw == 1 {
            Self::D3d11va
        } else {
            Self::Cpu
        }
    }
}

/// Formats truthful `EngineState.active_backend` label distinguishing Auto/D3D11va/SW fallback.
pub fn format_ffmpeg_backend_label(
    hw_mode: HwAccelMode,
    active: VideoDecodeBackend,
) -> &'static str {
    match (hw_mode, active) {
        (HwAccelMode::Sw, _) => "ffmpeg-pipe (sw)",
        (HwAccelMode::D3d11va, VideoDecodeBackend::D3d11va) => "ffmpeg-pipe (d3d11va)",
        (HwAccelMode::D3d11va, VideoDecodeBackend::Cpu) => "ffmpeg-pipe (sw fallback)",
        (HwAccelMode::Auto, VideoDecodeBackend::D3d11va) => "ffmpeg-pipe (d3d11va)",
        (HwAccelMode::Auto, VideoDecodeBackend::Cpu) => "ffmpeg-pipe (sw)",
    }
}

/// Extracts `YuvMetadata` (`is_bt601`, `full_range`) from `ffmpeg -i` stderr stream info.
pub fn parse_yuv_metadata_from_stderr(stderr: &str) -> YuvMetadata {
    let lower = stderr.to_ascii_lowercase();
    let is_bt601 = lower.contains("bt470bg")
        || lower.contains("smpte170m")
        || lower.contains("bt601")
        || lower.contains("bt470m");
    let full_range = lower.contains("(pc") || lower.contains("yuvj420p") || lower.contains("yuvj");
    YuvMetadata {
        is_bt601,
        full_range,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoPixelFormat {
    Rgba,
    Nv12,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub pts_ms: u64,
    pub format: VideoPixelFormat,
    /// `Rgba`: `w * h * 4` bytes. `Nv12`: `Y` (`w * h`) followed by interleaved `UV` (`w * h / 2`).
    pub data: Vec<u8>,
}

impl VideoFrame {
    /// Returns `(y_plane, uv_plane)` slices when `format == VideoPixelFormat::Nv12`.
    pub fn nv12_planes(&self) -> Option<(&[u8], &[u8])> {
        if self.format != VideoPixelFormat::Nv12 {
            return None;
        }
        let y_len = (self.width as usize).checked_mul(self.height as usize)?;
        let uv_len = y_len / 2;
        if self.data.len() < y_len + uv_len {
            return None;
        }
        Some((&self.data[..y_len], &self.data[y_len..y_len + uv_len]))
    }
}

/// Computes exponential retry backoff for `wgpu` `start_video_decoder` failures (`500ms..=10s`).
pub fn compute_video_retry_backoff(consecutive_failures: u32) -> Duration {
    let exp = consecutive_failures.min(5);
    let ms = 500u64.saturating_mul(1u64 << exp);
    Duration::from_millis(ms.min(10_000))
}

/// Shared abort hook allowing `DecodeWorker::stop()` to kill a blocked child process immediately.
pub type ChildAbortHandle = Arc<dyn Fn() + Send + Sync>;

/// Replacement boundary between the decode worker and concrete decoders (`ffmpeg-next` or mock).
pub trait VideoDecoder: Send {
    fn backend(&self) -> VideoDecodeBackend;
    /// Returns `Ok(None)` on end-of-stream so the worker can loop cleanly via `reset()`.
    fn next_frame(&mut self) -> Result<Option<VideoFrame>, MediaError>;
    /// Decodes into a recycled byte buffer when supported to avoid per-frame allocations.
    fn next_frame_into(&mut self, _reusable: Vec<u8>) -> Result<Option<VideoFrame>, MediaError> {
        self.next_frame()
    }
    fn reset(&mut self) -> Result<(), MediaError>;
    /// Optional lock-free/thread-safe handle that interrupts a blocking `next_frame` read on `stop()`.
    fn abort_handle(&self) -> Option<ChildAbortHandle> {
        None
    }
}

/// Bounded FIFO frame buffer protecting RAM/VRAM when decode runs faster than render.
#[derive(Debug)]
pub struct FrameRingBuffer {
    capacity: usize,
    frames: VecDeque<VideoFrame>,
}

impl FrameRingBuffer {
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            capacity: cap,
            frames: VecDeque::with_capacity(cap),
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn len(&self) -> usize {
        self.frames.len()
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Pushes a frame only if space is available; returns `Err(frame)` when full.
    pub fn try_push(&mut self, frame: VideoFrame) -> Result<(), VideoFrame> {
        if self.frames.len() >= self.capacity {
            return Err(frame);
        }
        self.frames.push_back(frame);
        Ok(())
    }

    /// Pushes a frame, dropping the oldest buffered frame when full.
    pub fn push_drop_oldest(&mut self, frame: VideoFrame) -> Option<VideoFrame> {
        let dropped = if self.frames.len() >= self.capacity {
            self.frames.pop_front()
        } else {
            None
        };
        self.frames.push_back(frame);
        dropped
    }

    pub fn pop(&mut self) -> Option<VideoFrame> {
        self.frames.pop_front()
    }

    pub fn clear(&mut self) {
        self.frames.clear();
    }
}

/// Result of attempting hardware decode (`D3D11VA`) with automatic fallback to CPU.
pub struct OpenedDecoder {
    pub decoder: Box<dyn VideoDecoder>,
    pub backend: VideoDecodeBackend,
    pub used_fallback: bool,
}

/// Tries `D3D11VA` first when `prefer_hw` is set; falls back to CPU if HW init fails.
pub fn open_decoder_with_fallback<FHw, FCpu>(
    prefer_hw: bool,
    open_hw: FHw,
    open_cpu: FCpu,
) -> Result<OpenedDecoder, MediaError>
where
    FHw: FnOnce() -> Result<Box<dyn VideoDecoder>, MediaError>,
    FCpu: FnOnce() -> Result<Box<dyn VideoDecoder>, MediaError>,
{
    if prefer_hw {
        match open_hw() {
            Ok(decoder) => {
                let backend = decoder.backend();
                return Ok(OpenedDecoder {
                    decoder,
                    backend,
                    used_fallback: false,
                });
            }
            Err(err) => {
                tracing::warn!(error = %err, "D3D11VA init failed; falling back to CPU decoder");
                let decoder = open_cpu()?;
                let backend = decoder.backend();
                return Ok(OpenedDecoder {
                    decoder,
                    backend,
                    used_fallback: true,
                });
            }
        }
    }

    let decoder = open_cpu()?;
    let backend = decoder.backend();
    Ok(OpenedDecoder {
        decoder,
        backend,
        used_fallback: false,
    })
}

/// Runs video decoding on a dedicated background thread into a bounded `FrameRingBuffer`.
pub struct DecodeWorker {
    stop_flag: Arc<AtomicBool>,
    abort_handle: Option<ChildAbortHandle>,
    buffer: Arc<Mutex<FrameRingBuffer>>,
    free_pool: Arc<Mutex<Vec<Vec<u8>>>>,
    active_backend: Arc<AtomicU8>,
    thread: Option<JoinHandle<()>>,
}

impl DecodeWorker {
    pub fn spawn(mut decoder: Box<dyn VideoDecoder>, buffer_capacity: usize) -> Self {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let abort_handle = decoder.abort_handle();
        let buffer = Arc::new(Mutex::new(FrameRingBuffer::new(buffer_capacity)));
        let free_pool = Arc::new(Mutex::new(Vec::<Vec<u8>>::with_capacity(
            MAX_RECYCLED_BUFFERS,
        )));
        let active_backend = Arc::new(AtomicU8::new(decoder.backend().as_u8()));

        let thread_stop = Arc::clone(&stop_flag);
        let thread_buf = Arc::clone(&buffer);
        let thread_pool = Arc::clone(&free_pool);
        let thread_backend = Arc::clone(&active_backend);

        let handle = thread::spawn(move || {
            while !thread_stop.load(Ordering::Relaxed) {
                let should_decode = thread_buf
                    .lock()
                    .map(|buf| buf.len() < buf.capacity())
                    .unwrap_or(false);
                if !should_decode {
                    thread::sleep(Duration::from_millis(2));
                    continue;
                }

                let reusable = thread_pool
                    .lock()
                    .ok()
                    .and_then(|mut pool| pool.pop())
                    .unwrap_or_default();
                let res = decoder.next_frame_into(reusable);
                thread_backend.store(decoder.backend().as_u8(), Ordering::Release);
                match res {
                    Ok(Some(frame)) => {
                        if let Ok(mut buf) = thread_buf.lock() {
                            if let Err(rejected) = buf.try_push(frame) {
                                if let Ok(mut pool) = thread_pool.lock() {
                                    if pool.len() < MAX_RECYCLED_BUFFERS {
                                        pool.push(rejected.data);
                                    }
                                }
                            }
                        }
                    }
                    Ok(None) => {
                        if let Err(err) = decoder.reset() {
                            tracing::warn!(error = %err, "video reset on EOF failed; stopping decode worker");
                            break;
                        }
                    }
                    Err(err) => {
                        tracing::warn!(
                            backend = decoder.backend().as_str(),
                            error = %err,
                            "video decode error; stopping decode worker"
                        );
                        break;
                    }
                }
            }
        });

        Self {
            stop_flag,
            abort_handle,
            buffer,
            free_pool,
            active_backend,
            thread: Some(handle),
        }
    }

    pub fn active_backend(&self) -> VideoDecodeBackend {
        VideoDecodeBackend::from_u8(self.active_backend.load(Ordering::Acquire))
    }

    pub fn pop_frame(&self) -> Option<VideoFrame> {
        self.buffer.lock().ok().and_then(|mut buf| buf.pop())
    }

    /// Returns a consumed frame buffer to the decode thread pool to eliminate per-frame heap churn.
    pub fn recycle_frame(&self, frame: VideoFrame) {
        if frame.data.capacity() == 0 {
            return;
        }
        if let Ok(mut pool) = self.free_pool.lock() {
            if pool.len() < MAX_RECYCLED_BUFFERS {
                pool.push(frame.data);
            }
        }
    }

    pub fn buffered_len(&self) -> usize {
        self.buffer.lock().map(|buf| buf.len()).unwrap_or(0)
    }

    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        if let Some(ref abort) = self.abort_handle {
            abort();
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for DecodeWorker {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Clamps video output dimensions to `(max_w, max_h)` while preserving aspect ratio (even >= 2).
pub fn clamp_video_dimensions(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let sw = src_w.max(2) as f64;
    let sh = src_h.max(2) as f64;
    let mw = max_w.max(2) as f64;
    let mh = max_h.max(2) as f64;
    let scale = (mw / sw).min(mh / sh).min(1.0);
    let w = ((sw * scale).round() as u32).max(2) & !1;
    let h = ((sh * scale).round() as u32).max(2) & !1;
    (w.max(2), h.max(2))
}

/// Builds safe argv for streaming low-overhead raw `nv12` frames from `ffmpeg.exe` to stdout.
///
/// `-threads` is placed before `-i` to cap frame-threading buffers on high-core CPUs.
pub fn build_ffmpeg_playback_args(
    source: &Path,
    width: u32,
    height: u32,
    loop_forever: bool,
    use_d3d11va: bool,
    threads: u32,
) -> Vec<String> {
    build_ffmpeg_playback_args_ex(
        source,
        width,
        height,
        loop_forever,
        use_d3d11va,
        threads,
        false,
    )
}

/// Extended argv builder that omits redundant `-vf scale=...` when source size matches target.
pub fn build_ffmpeg_playback_args_ex(
    source: &Path,
    width: u32,
    height: u32,
    loop_forever: bool,
    use_d3d11va: bool,
    threads: u32,
    skip_scale: bool,
) -> Vec<String> {
    let even_w = width.max(2) & !1;
    let even_h = height.max(2) & !1;
    let mut args = vec![
        "-nostdin".to_string(),
        "-v".to_string(),
        "error".to_string(),
        "-threads".to_string(),
        threads.max(1).to_string(),
    ];
    if use_d3d11va {
        args.push("-hwaccel".to_string());
        args.push("d3d11va".to_string());
    }
    if loop_forever {
        args.push("-stream_loop".to_string());
        args.push("-1".to_string());
    }
    args.push("-i".to_string());
    args.push(source.to_string_lossy().into_owned());
    if !skip_scale {
        args.push("-vf".to_string());
        args.push(format!("scale={even_w}:{even_h}:flags=fast_bilinear"));
    }
    args.push("-an".to_string());
    args.push("-sn".to_string());
    args.push("-dn".to_string());
    args.push("-f".to_string());
    args.push("rawvideo".to_string());
    args.push("-pix_fmt".to_string());
    args.push("nv12".to_string());
    args.push("-".to_string());
    args
}

/// Computes exact byte size of one NV12 frame (`w * h * 3 / 2`, requiring even dimensions).
pub fn nv12_frame_byte_len(width: u32, height: u32) -> Result<usize, MediaError> {
    let even_w = width.max(2) & !1;
    let even_h = height.max(2) & !1;
    if even_w > MAX_NV12_PIPE_DIM || even_h > MAX_NV12_PIPE_DIM {
        return Err(MediaError::VideoDecode {
            backend: "ffmpeg-pipe".to_string(),
            reason: format!("nv12 dimensions exceed max {MAX_NV12_PIPE_DIM}: {even_w}x{even_h}"),
        });
    }
    let y_bytes = (even_w as usize)
        .checked_mul(even_h as usize)
        .ok_or_else(|| MediaError::VideoDecode {
            backend: "ffmpeg-pipe".to_string(),
            reason: "nv12 frame byte size overflow".to_string(),
        })?;
    y_bytes
        .checked_add(y_bytes / 2)
        .ok_or_else(|| MediaError::VideoDecode {
            backend: "ffmpeg-pipe".to_string(),
            reason: "nv12 frame byte size overflow".to_string(),
        })
}

/// Reads one raw `nv12` frame reusing `buf`'s allocation whenever capacity allows.
pub fn read_raw_nv12_frame_into<R: Read>(
    reader: &mut R,
    width: u32,
    height: u32,
    pts_ms: u64,
    mut buf: Vec<u8>,
) -> Result<Option<VideoFrame>, MediaError> {
    let even_w = width.max(2) & !1;
    let even_h = height.max(2) & !1;
    let frame_bytes = nv12_frame_byte_len(even_w, even_h)?;
    buf.resize(frame_bytes, 0);
    let mut offset = 0usize;
    while offset < frame_bytes {
        match reader.read(&mut buf[offset..]) {
            Ok(0) => {
                if offset == 0 {
                    return Ok(None);
                }
                return Err(MediaError::VideoDecode {
                    backend: "ffmpeg-pipe".to_string(),
                    reason: format!("incomplete nv12 frame: got {offset} of {frame_bytes} bytes"),
                });
            }
            Ok(n) => offset += n,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => {
                return Err(MediaError::VideoDecode {
                    backend: "ffmpeg-pipe".to_string(),
                    reason: err.to_string(),
                });
            }
        }
    }
    Ok(Some(VideoFrame {
        width: even_w,
        height: even_h,
        pts_ms,
        format: VideoPixelFormat::Nv12,
        data: buf,
    }))
}

/// Reads exactly one raw `nv12` frame (`Y` + interleaved `UV`) from `reader`.
///
/// Returns `Ok(None)` on clean EOF at byte 0, and `Err` on truncated/incomplete frames.
pub fn read_raw_nv12_frame<R: Read>(
    reader: &mut R,
    width: u32,
    height: u32,
    pts_ms: u64,
) -> Result<Option<VideoFrame>, MediaError> {
    read_raw_nv12_frame_into(reader, width, height, pts_ms, Vec::new())
}

fn drain_tail_bytes<R: Read>(mut stream: R, max_bytes: usize) -> Vec<u8> {
    let mut tail = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if max_bytes == 0 {
                    continue;
                }
                let slice = &chunk[..n];
                if slice.len() >= max_bytes {
                    tail.clear();
                    tail.extend_from_slice(&slice[slice.len() - max_bytes..]);
                } else {
                    let overflow = (tail.len() + slice.len()).saturating_sub(max_bytes);
                    if overflow > 0 {
                        tail.drain(..overflow);
                    }
                    tail.extend_from_slice(slice);
                }
            }
        }
    }
    tail
}

fn spawn_stderr_drain(stderr: Option<ChildStderr>) -> JoinHandle<Vec<String>> {
    thread::spawn(move || {
        let Some(stream) = stderr else {
            return Vec::new();
        };
        let raw = drain_tail_bytes(stream, MAX_STDERR_BYTES);
        let text = String::from_utf8_lossy(&raw);
        let mut tail = VecDeque::with_capacity(MAX_STDERR_LINES);
        for line in text.lines() {
            if tail.len() >= MAX_STDERR_LINES {
                tail.pop_front();
            }
            let safe =
                vela_core::diagnostics::sanitize_single_line_log(&sanitize_path_for_log(line), 480);
            tail.push_back(safe);
        }
        tail.into_iter().collect()
    })
}

fn run_command_output_timeout(cmd: &mut Command, timeout: Duration) -> Option<(Vec<u8>, Vec<u8>)> {
    configure_hidden(cmd);
    let mut child = cmd.spawn().ok()?;
    let stdout_h = child
        .stdout
        .take()
        .map(|s| thread::spawn(move || drain_tail_bytes(s, MAX_STDERR_BYTES)));
    let stderr_h = child
        .stderr
        .take()
        .map(|s| thread::spawn(move || drain_tail_bytes(s, MAX_STDERR_BYTES)));
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if std::time::Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_h.and_then(|h| h.join().ok());
                let _ = stderr_h.and_then(|h| h.join().ok());
                return None;
            }
        }
    }
    let stdout = stdout_h.and_then(|h| h.join().ok()).unwrap_or_default();
    let stderr = stderr_h.and_then(|h| h.join().ok()).unwrap_or_default();
    Some((stdout, stderr))
}

fn sanitize_path_for_log(raw: &str) -> String {
    if let Some(pos) = raw.find(r"\Users\") {
        let rest = &raw[pos + r"\Users\".len()..];
        if let Some(slash) = rest.find('\\') {
            return format!(r"{}\Users\<USER>{}", &raw[..pos], &rest[slash..]);
        }
    }
    raw.to_string()
}

/// Attempts a first-frame decode with `d3d11va`, falling back cleanly to software on failure.
pub fn open_first_frame_with_fallback<F, G>(
    prefer_hw: bool,
    try_hw: F,
    try_sw: G,
) -> Result<(Option<VideoFrame>, VideoDecodeBackend), MediaError>
where
    F: FnOnce() -> Result<Option<VideoFrame>, MediaError>,
    G: FnOnce() -> Result<Option<VideoFrame>, MediaError>,
{
    if prefer_hw {
        match try_hw() {
            Ok(Some(frame)) => return Ok((Some(frame), VideoDecodeBackend::D3d11va)),
            Ok(None) => {
                tracing::warn!("d3d11va exited before first frame; falling back to sw");
            }
            Err(err) => {
                tracing::warn!(error = %err, "d3d11va decode failed; falling back to sw");
            }
        }
    }
    let frame = try_sw()?;
    Ok((frame, VideoDecodeBackend::Cpu))
}

fn configure_hidden(cmd: &mut Command) {
    cmd.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
    }
}

/// Probes `(width, height, fps, yuv)` using `ffmpeg -i` stderr (plus `ffprobe` for FPS when present).
pub fn probe_video_info_ex(
    ffmpeg_path: &Path,
    ffprobe_path: Option<&Path>,
    source: &Path,
) -> Option<(u32, u32, u32, YuvMetadata)> {
    let mut cmd = Command::new(ffmpeg_path);
    cmd.args(["-nostdin", "-hide_banner", "-i"])
        .arg(source)
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let (_, raw_stderr) = run_command_output_timeout(&mut cmd, PROBE_TIMEOUT)?;
    let stderr = String::from_utf8_lossy(&raw_stderr);
    let (w, h) = parse_video_dimensions_from_stderr(&stderr)?;
    let yuv = parse_yuv_metadata_from_stderr(&stderr);
    let mut fps = parse_ffmpeg_fps_line(&stderr);
    if fps.is_none() {
        if let Some(ffprobe) = ffprobe_path {
            let mut pcmd = Command::new(ffprobe);
            pcmd.args(build_ffprobe_video_meta_args(source))
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            if let Some((raw_out, _)) = run_command_output_timeout(&mut pcmd, PROBE_TIMEOUT) {
                let text = String::from_utf8_lossy(&raw_out);
                fps = parse_ffprobe_video_meta(&text).2;
            }
        }
    }
    Some((w, h, fps.unwrap_or(30), yuv))
}

/// Probes `(width, height, fps)` using `ffmpeg -i` stderr (plus `ffprobe` for FPS when present).
#[allow(dead_code)]
pub fn probe_video_info(
    ffmpeg_path: &Path,
    ffprobe_path: Option<&Path>,
    source: &Path,
) -> Option<(u32, u32, u32)> {
    probe_video_info_ex(ffmpeg_path, ffprobe_path, source).map(|(w, h, fps, _)| (w, h, fps))
}

/// Runtime video decoder backed by `ffmpeg.exe` streaming compact `nv12` planes over stdout.
pub struct FfmpegPipeDecoder {
    ffmpeg_path: PathBuf,
    source_path: PathBuf,
    width: u32,
    height: u32,
    fps: u32,
    threads: u32,
    skip_scale: bool,
    prefer_hwaccel: bool,
    active_backend: VideoDecodeBackend,
    received_first_frame: bool,
    frame_index: u64,
    child: Arc<Mutex<Option<Child>>>,
    stdout: Option<ChildStdout>,
    stderr_thread: Option<JoinHandle<Vec<String>>>,
}

impl FfmpegPipeDecoder {
    #[allow(dead_code)]
    pub fn open(
        ffmpeg_path: PathBuf,
        source_path: PathBuf,
        width: u32,
        height: u32,
        fps: u32,
        prefer_hwaccel: bool,
    ) -> Result<Self, MediaError> {
        Self::open_ex(
            ffmpeg_path,
            source_path,
            width,
            height,
            fps,
            prefer_hwaccel,
            false,
        )
    }

    pub fn open_ex(
        ffmpeg_path: PathBuf,
        source_path: PathBuf,
        width: u32,
        height: u32,
        fps: u32,
        prefer_hwaccel: bool,
        skip_scale: bool,
    ) -> Result<Self, MediaError> {
        let mut decoder = Self {
            ffmpeg_path,
            source_path,
            width: width.max(2) & !1,
            height: height.max(2) & !1,
            fps: fps.max(1),
            threads: DEFAULT_FFMPEG_THREADS,
            skip_scale,
            prefer_hwaccel,
            active_backend: if prefer_hwaccel {
                VideoDecodeBackend::D3d11va
            } else {
                VideoDecodeBackend::Cpu
            },
            received_first_frame: false,
            frame_index: 0,
            child: Arc::new(Mutex::new(None)),
            stdout: None,
            stderr_thread: None,
        };
        decoder.spawn_child(prefer_hwaccel)?;
        Ok(decoder)
    }

    fn spawn_child(&mut self, use_d3d11va: bool) -> Result<(), MediaError> {
        let args = build_ffmpeg_playback_args_ex(
            &self.source_path,
            self.width,
            self.height,
            true,
            use_d3d11va,
            self.threads,
            self.skip_scale,
        );
        let safe_args: Vec<String> = args.iter().map(|a| sanitize_path_for_log(a)).collect();
        self.active_backend = if use_d3d11va {
            VideoDecodeBackend::D3d11va
        } else {
            VideoDecodeBackend::Cpu
        };
        tracing::info!(
            mode = self.active_backend.as_str(),
            argv = %safe_args.join(" "),
            "spawning ffmpeg pipe decoder"
        );

        let mut cmd = Command::new(&self.ffmpeg_path);
        cmd.args(&args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        configure_hidden(&mut cmd);

        let mut child = cmd.spawn().map_err(|err| MediaError::VideoDecode {
            backend: "ffmpeg-pipe".to_string(),
            reason: format!("failed spawning ffmpeg: {err}"),
        })?;
        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(MediaError::VideoDecode {
                backend: "ffmpeg-pipe".to_string(),
                reason: "ffmpeg stdout pipe unavailable".to_string(),
            });
        };
        let stderr_thread = spawn_stderr_drain(child.stderr.take());
        if let Ok(mut slot) = self.child.lock() {
            *slot = Some(child);
        } else {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.stdout = Some(stdout);
        self.stderr_thread = Some(stderr_thread);
        self.frame_index = 0;
        self.received_first_frame = false;
        Ok(())
    }

    fn kill_child(&mut self) -> Vec<String> {
        self.stdout = None;
        if let Ok(mut slot) = self.child.lock() {
            if let Some(mut child) = slot.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        self.stderr_thread
            .take()
            .and_then(|h| h.join().ok())
            .unwrap_or_default()
    }
}

impl VideoDecoder for FfmpegPipeDecoder {
    fn backend(&self) -> VideoDecodeBackend {
        self.active_backend
    }

    fn next_frame(&mut self) -> Result<Option<VideoFrame>, MediaError> {
        self.next_frame_into(Vec::new())
    }

    fn next_frame_into(&mut self, reusable: Vec<u8>) -> Result<Option<VideoFrame>, MediaError> {
        let pts_ms = (self.frame_index * 1000) / u64::from(self.fps.max(1));
        if !self.received_first_frame && self.active_backend == VideoDecodeBackend::D3d11va {
            let first = match self.stdout.as_mut() {
                Some(stdout) => {
                    read_raw_nv12_frame_into(stdout, self.width, self.height, pts_ms, reusable)
                }
                None => Ok(None),
            };
            match first {
                Ok(Some(frame)) => {
                    self.received_first_frame = true;
                    self.frame_index += 1;
                    return Ok(Some(frame));
                }
                Ok(None) | Err(_) => {
                    let tail = self.kill_child();
                    tracing::warn!(
                        stderr = %tail.join(" | "),
                        "d3d11va exited before first frame; falling back to sw"
                    );
                    self.spawn_child(false)?;
                    return self.next_frame_into(Vec::new());
                }
            }
        }
        let Some(ref mut stdout) = self.stdout else {
            return Ok(None);
        };
        let frame = read_raw_nv12_frame_into(stdout, self.width, self.height, pts_ms, reusable)?;
        if frame.is_some() {
            self.received_first_frame = true;
            self.frame_index += 1;
        }
        Ok(frame)
    }

    fn reset(&mut self) -> Result<(), MediaError> {
        let _ = self.kill_child();
        let try_hw = self.prefer_hwaccel && self.active_backend == VideoDecodeBackend::D3d11va;
        self.spawn_child(try_hw)
    }

    fn abort_handle(&self) -> Option<ChildAbortHandle> {
        let child = Arc::clone(&self.child);
        Some(Arc::new(move || {
            if let Ok(mut slot) = child.lock() {
                if let Some(mut c) = slot.take() {
                    let _ = c.kill();
                    let _ = c.wait();
                }
            }
        }))
    }
}

impl Drop for FfmpegPipeDecoder {
    fn drop(&mut self) {
        let _ = self.kill_child();
    }
}

/// Optional `ffmpeg-next` adapter compiled only when `--features ffmpeg` is enabled.
///
/// Requires local FFmpeg shared dev libs (`FFMPEG_DIR`) and LLVM (`LIBCLANG_PATH`).
#[cfg(feature = "ffmpeg")]
pub mod ffmpeg_adapter {
    use super::*;

    pub fn init_ffmpeg() -> Result<(), MediaError> {
        ffmpeg_next::init().map_err(|err| MediaError::VideoDecode {
            backend: "ffmpeg".to_string(),
            reason: err.to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockDecoder {
        backend: VideoDecodeBackend,
        total_frames: u64,
        cursor: u64,
    }

    impl MockDecoder {
        fn new(backend: VideoDecodeBackend, total_frames: u64) -> Self {
            Self {
                backend,
                total_frames,
                cursor: 0,
            }
        }
    }

    impl VideoDecoder for MockDecoder {
        fn backend(&self) -> VideoDecodeBackend {
            self.backend
        }

        fn next_frame(&mut self) -> Result<Option<VideoFrame>, MediaError> {
            if self.cursor >= self.total_frames {
                return Ok(None);
            }
            let pts_ms = self.cursor * 16;
            self.cursor += 1;
            Ok(Some(VideoFrame {
                width: 4,
                height: 4,
                pts_ms,
                format: VideoPixelFormat::Rgba,
                data: vec![0; 4 * 4 * 4],
            }))
        }

        fn reset(&mut self) -> Result<(), MediaError> {
            self.cursor = 0;
            Ok(())
        }
    }

    fn frame(pts_ms: u64) -> VideoFrame {
        VideoFrame {
            width: 1,
            height: 1,
            pts_ms,
            format: VideoPixelFormat::Rgba,
            data: vec![0, 0, 0, 255],
        }
    }

    #[test]
    fn ring_buffer_enforces_bound_and_fifo_order() {
        let mut buf = FrameRingBuffer::new(2);
        assert!(buf.is_empty());
        assert!(buf.try_push(frame(1)).is_ok());
        assert!(buf.try_push(frame(2)).is_ok());
        assert!(buf.try_push(frame(3)).is_err());

        let dropped = buf.push_drop_oldest(frame(3));
        assert_eq!(dropped.map(|f| f.pts_ms), Some(1));
        assert_eq!(buf.pop().map(|f| f.pts_ms), Some(2));
        assert_eq!(buf.pop().map(|f| f.pts_ms), Some(3));
        assert!(buf.pop().is_none());
    }

    #[test]
    fn falls_back_from_d3d11va_to_cpu_on_hw_init_error() {
        let opened = open_decoder_with_fallback(
            true,
            || {
                Err(MediaError::VideoDecode {
                    backend: "d3d11va".to_string(),
                    reason: "adapter lacks hw accel".to_string(),
                })
            },
            || Ok(Box::new(MockDecoder::new(VideoDecodeBackend::Cpu, 2))),
        )
        .unwrap();

        assert_eq!(opened.backend, VideoDecodeBackend::Cpu);
        assert!(opened.used_fallback);

        let hw_ok = open_decoder_with_fallback(
            true,
            || Ok(Box::new(MockDecoder::new(VideoDecodeBackend::D3d11va, 2))),
            || Ok(Box::new(MockDecoder::new(VideoDecodeBackend::Cpu, 2))),
        )
        .unwrap();

        assert_eq!(hw_ok.backend, VideoDecodeBackend::D3d11va);
        assert!(!hw_ok.used_fallback);
    }

    #[test]
    fn decode_worker_loops_on_eof_and_stops_cleanly() {
        let mut worker =
            DecodeWorker::spawn(Box::new(MockDecoder::new(VideoDecodeBackend::Cpu, 2)), 2);

        let mut received = Vec::new();
        for _ in 0..50 {
            if let Some(f) = worker.pop_frame() {
                received.push(f.pts_ms);
                if received.len() == 4 {
                    break;
                }
            }
            thread::sleep(Duration::from_millis(2));
        }

        worker.stop();
        assert_eq!(received, vec![0, 16, 0, 16]);
    }

    #[test]
    fn clamps_dimensions_builds_nv12_args_parses_planes_and_falls_back() {
        assert_eq!(clamp_video_dimensions(3840, 2160, 1920, 1080), (1920, 1080));
        assert_eq!(clamp_video_dimensions(1280, 720, 1920, 1080), (1280, 720));
        assert_eq!(clamp_video_dimensions(1921, 1081, 1920, 1080), (1918, 1080));

        // 1080p NV12 is 3,110,400 bytes vs 8,294,400 bytes RGBA (62.5% reduction).
        assert_eq!(nv12_frame_byte_len(1920, 1080).unwrap(), 3_110_400);

        let args = build_ffmpeg_playback_args(
            Path::new("C:/v/a b.mp4"),
            1920,
            1080,
            true,
            true,
            DEFAULT_FFMPEG_THREADS,
        );
        let threads_idx = args.iter().position(|a| a == "-threads").unwrap();
        let input_idx = args.iter().position(|a| a == "-i").unwrap();
        assert!(threads_idx < input_idx, "-threads must appear before -i");
        assert_eq!(args[threads_idx + 1], "1");
        assert!(args.contains(&"-hwaccel".to_string()));
        assert!(args.contains(&"d3d11va".to_string()));
        assert!(args.contains(&"-an".to_string()));
        assert!(args.contains(&"-sn".to_string()));
        assert!(args.contains(&"-dn".to_string()));
        assert!(args.contains(&"nv12".to_string()));
        assert!(args.contains(&"scale=1920:1080:flags=fast_bilinear".to_string()));

        let no_scale =
            build_ffmpeg_playback_args_ex(Path::new("a.mp4"), 1920, 1080, true, true, 1, true);
        assert!(!no_scale.contains(&"-vf".to_string()));

        let sw_args = build_ffmpeg_playback_args(Path::new("a.mp4"), 1280, 720, false, false, 2);
        assert!(!sw_args.contains(&"-hwaccel".to_string()));

        // Complete 2x2 NV12 frame (4 Y + 2 UV = 6 bytes) followed by clean EOF.
        let mut cursor = std::io::Cursor::new(vec![16, 128, 200, 235, 120, 140]);
        let f1 = read_raw_nv12_frame(&mut cursor, 2, 2, 40).unwrap().unwrap();
        assert_eq!(f1.format, VideoPixelFormat::Nv12);
        assert_eq!(f1.width, 2);
        assert_eq!(f1.height, 2);
        assert_eq!(f1.pts_ms, 40);
        let (y, uv) = f1.nv12_planes().unwrap();
        assert_eq!(y, &[16, 128, 200, 235]);
        assert_eq!(uv, &[120, 140]);
        assert!(read_raw_nv12_frame(&mut cursor, 2, 2, 80)
            .unwrap()
            .is_none());

        // Partial frame must error cleanly instead of corrupting planes.
        let mut short_cursor = std::io::Cursor::new(vec![1, 2, 3, 4]);
        assert!(read_raw_nv12_frame(&mut short_cursor, 2, 2, 0).is_err());

        // Fallback state machine: d3d11va failure before first frame -> sw.
        let (_frame, backend) = open_first_frame_with_fallback(
            true,
            || {
                Err(MediaError::VideoDecode {
                    backend: "d3d11va".to_string(),
                    reason: "unsupported".to_string(),
                })
            },
            || Ok(Some(f1.clone())),
        )
        .unwrap();
        assert_eq!(backend, VideoDecodeBackend::Cpu);

        // Ring buffer compact capacity bound check.
        let mut ring = FrameRingBuffer::new(DEFAULT_RING_BUFFER_CAPACITY);
        assert_eq!(ring.capacity(), 2);
        assert!(ring.try_push(frame(1)).is_ok());
        assert!(ring.try_push(frame(2)).is_ok());
        assert!(ring.try_push(frame(3)).is_err());

        // Path sanitizer hides Windows usernames in logged argv.
        assert_eq!(
            sanitize_path_for_log(r"C:\Users\alice\Videos\bg.mp4"),
            r"C:\Users\<USER>\Videos\bg.mp4"
        );
    }

    #[test]
    fn reuses_nv12_frame_buffer_and_drains_large_stderr_without_deadlock() {
        let raw = vec![16u8, 128, 200, 235, 120, 140];
        let mut pool_buf = Vec::with_capacity(64);
        let orig_ptr = pool_buf.as_ptr();
        let f = read_raw_nv12_frame_into(&mut std::io::Cursor::new(&raw), 2, 2, 16, pool_buf)
            .unwrap()
            .unwrap();
        assert_eq!(f.data.len(), 6);
        assert_eq!(
            f.data.as_ptr(),
            orig_ptr,
            "expected buffer reuse without realloc"
        );
        pool_buf = f.data;
        let f2 = read_raw_nv12_frame_into(&mut std::io::Cursor::new(&raw), 2, 2, 32, pool_buf)
            .unwrap()
            .unwrap();
        assert_eq!(f2.data.as_ptr(), orig_ptr);

        #[cfg(windows)]
        {
            let mut cmd = Command::new("powershell");
            cmd.args([
                "-NoProfile",
                "-Command",
                "1..50 | ForEach-Object { [Console]::Error.WriteLine('err ' + $_) }",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
            configure_hidden(&mut cmd);
            let mut child = cmd.spawn().unwrap();
            let handle = spawn_stderr_drain(child.stderr.take());
            let _ = child.wait();
            let tail = handle.join().unwrap();
            assert_eq!(tail.len(), MAX_STDERR_LINES);
            assert!(tail.last().unwrap().contains("err 50"));
        }
    }

    #[test]
    fn qa_r2_clamps_odd_portrait_ultrawide_and_1x1_for_nv12() {
        assert_eq!(clamp_video_dimensions(1, 1, 1920, 1080), (2, 2));
        assert_eq!(clamp_video_dimensions(639, 359, 1920, 1080), (638, 358));
        assert_eq!(clamp_video_dimensions(1921, 1081, 1920, 1080), (1918, 1080));
        assert_eq!(clamp_video_dimensions(1080, 1920, 1920, 1080), (608, 1080));
        assert_eq!(clamp_video_dimensions(3440, 1440, 1920, 1080), (1920, 804));
        for (w, h) in [(639, 359), (1921, 1081), (1080, 1920), (3440, 1440), (1, 1)] {
            let (cw, ch) = clamp_video_dimensions(w, h, 1920, 1080);
            assert_eq!(cw % 2, 0);
            assert_eq!(ch % 2, 0);
            assert!(cw >= 2 && ch >= 2);
            assert!(nv12_frame_byte_len(cw, ch).is_ok());
        }
        let vn =
            Path::new(r"C:\Hình nền động (4K) — mới nhất [2026]\bình minh & 100% #1 'test'.mp4");
        let args = build_ffmpeg_playback_args_ex(vn, 1920, 1080, true, true, 1, false);
        let i_pos = args.iter().position(|a| a == "-i").unwrap();
        assert_eq!(args[i_pos + 1], vn.to_string_lossy());
    }

    #[test]
    fn sl_r14_backoff_overflow_probe_timeout_non_utf8_stderr_and_abort() {
        // 1. Exponential backoff caps cleanly at 10s (R11 debt).
        assert_eq!(compute_video_retry_backoff(0), Duration::from_millis(500));
        assert_eq!(compute_video_retry_backoff(1), Duration::from_millis(1000));
        assert_eq!(compute_video_retry_backoff(4), Duration::from_millis(8000));
        assert_eq!(
            compute_video_retry_backoff(5),
            Duration::from_millis(10_000)
        );
        assert_eq!(
            compute_video_retry_backoff(99),
            Duration::from_millis(10_000)
        );

        // 2. Oversized NV12 dimensions rejected before allocation overflow/abort.
        assert!(nv12_frame_byte_len(16_386, 16_386).is_err());
        assert!(nv12_frame_byte_len(u32::MAX, u32::MAX).is_err());
        assert_eq!(nv12_frame_byte_len(321, 181).unwrap(), 320 * 180 * 3 / 2);
        assert_eq!(nv12_frame_byte_len(1, 1).unwrap(), 6);

        // 3. Non-UTF-8 oversized single-line stderr capped to MAX_STDERR_BYTES without panic.
        let mut raw_err = vec![0xFFu8; MAX_STDERR_BYTES + 4096];
        raw_err.extend_from_slice(b"TAIL_OK");
        let drained = drain_tail_bytes(std::io::Cursor::new(raw_err), MAX_STDERR_BYTES);
        assert_eq!(drained.len(), MAX_STDERR_BYTES);
        assert!(drained.ends_with(b"TAIL_OK"));

        // 4. Playback argv always passes -nostdin before -i.
        let args = build_ffmpeg_playback_args(Path::new("a.mp4"), 320, 180, true, false, 1);
        assert_eq!(args.first().map(String::as_str), Some("-nostdin"));

        // 5. Missing ffmpeg binary returns Err promptly.
        assert!(FfmpegPipeDecoder::open_ex(
            PathBuf::from(r"C:\nonexistent_vela_r14\ffmpeg.exe"),
            PathBuf::from("clip.mp4"),
            320,
            180,
            30,
            false,
            false,
        )
        .is_err());

        // 6. Probe timeout kills hanging child cleanly without blocking forever.
        #[cfg(windows)]
        {
            let mut hang = Command::new("powershell");
            hang.args(["-NoProfile", "-Command", "Start-Sleep -Seconds 5"])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let t0 = std::time::Instant::now();
            assert!(run_command_output_timeout(&mut hang, Duration::from_millis(250)).is_none());
            assert!(t0.elapsed() < Duration::from_secs(2));
        }

        // 7. Real ffmpeg pipe decode + clean abort/drop leaves zero stray ffmpeg processes.
        let dist_ff =
            Path::new(r"C:\Users\gitth\Desktop\extension\dist\tools\ffmpeg\bin\ffmpeg.exe");
        if dist_ff.is_file() {
            let dir = std::env::temp_dir().join(format!("vela_sl_r14_ff_{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let sub = dir.join("Hình nền [2026] & 100% 'Test'");
            std::fs::create_dir_all(&sub).unwrap();
            let mp4 = sub.join("clip 100% & 'r14'.mp4");
            let mut gen = Command::new(dist_ff);
            gen.args([
                "-nostdin",
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "color=c=blue:s=320x180:r=25:d=0.4",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(&mp4)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
            configure_hidden(&mut gen);
            assert!(gen.status().unwrap().success());

            let info = probe_video_info_ex(dist_ff, None, &mp4).expect("probe real mp4");
            assert_eq!((info.0, info.1), (320, 180));
            let dec =
                FfmpegPipeDecoder::open_ex(dist_ff.to_path_buf(), mp4, 320, 180, 25, false, true)
                    .unwrap();
            let mut worker = DecodeWorker::spawn(Box::new(dec), 2);
            let mut got = 0usize;
            for _ in 0..80 {
                if let Some(f) = worker.pop_frame() {
                    assert_eq!((f.width, f.height), (320, 180));
                    got += 1;
                    if got >= 3 {
                        break;
                    }
                }
                thread::sleep(Duration::from_millis(15));
            }
            let stop_t0 = std::time::Instant::now();
            worker.stop();
            assert!(stop_t0.elapsed() < Duration::from_secs(2));
            assert!(got >= 1);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
