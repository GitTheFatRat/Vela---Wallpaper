use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

use vela_core::ipc::{read_frame, write_frame, IpcRequest, IpcResponse, DEFAULT_PIPE_NAME};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub const ENGINE_EXE_MISSING_SENTINEL: &str = "ENGINE_EXE_MISSING";
pub const ENGINE_START_TIMEOUT: Duration = Duration::from_secs(8);
pub const IPC_IO_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_PENDING_IPC_CALLS: usize = 4;

/// Locates `vela-engine.exe` next to `ui_dir` without falling back to arbitrary `PATH` entries.
pub fn resolve_engine_exe_in_dir(ui_dir: &Path) -> Option<PathBuf> {
    let exe_name = if cfg!(windows) {
        "vela-engine.exe"
    } else {
        "vela-engine"
    };
    let sibling = ui_dir.join(exe_name);
    sibling.is_file().then_some(sibling)
}

/// Selects daemon binary for either single-file builds (self) or multi-binary builds (sibling).
fn resolve_engine_exe_for_build(current_exe: &Path, single_file: bool) -> Option<PathBuf> {
    if single_file {
        return Some(current_exe.to_path_buf());
    }
    let dir = current_exe.parent()?;
    resolve_engine_exe_in_dir(dir)
}

/// Locates `vela-engine.exe` next to the current UI executable (or itself in single-file builds).
pub fn resolve_engine_exe_path() -> Option<PathBuf> {
    let current = std::env::current_exe().ok()?;
    resolve_engine_exe_for_build(&current, cfg!(feature = "single-file-portable"))
}

/// Launches `vela-engine --daemon` in the background with no console window and returns its handle.
pub fn spawn_engine_daemon(exe_path: &Path) -> Result<Child, String> {
    let mut cmd = Command::new(exe_path);
    cmd.arg("--daemon");
    if cfg!(feature = "single-file-portable") {
        cmd.arg("--portable");
    }
    if let Some(parent) = exe_path.parent() {
        if !parent.as_os_str().is_empty() {
            cmd.current_dir(parent);
        }
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.spawn()
        .map_err(|err| format!("{} ({err})", exe_path.display()))
}

/// Reads the last non-empty line from `<base_dir>/logs/engine_startup_error.log` (bounded to 8 KiB).
pub fn read_startup_error_tail(base_dir: &Path) -> Option<String> {
    use std::io::Read;
    const MAX_READ_BYTES: u64 = 8192;
    let path = base_dir.join("logs").join("engine_startup_error.log");
    let file = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(MAX_READ_BYTES).read_to_end(&mut buf).ok()?;
    let raw = String::from_utf8_lossy(&buf);
    raw.lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .map(|s| {
            let safe = vela_core::diagnostics::sanitize_single_line_log(s, 480);
            let mut out: String = safe.chars().take(240).collect();
            if safe.chars().count() > 240 {
                out.push_str("...");
            }
            out
        })
}

/// Formats an honest startup error when the daemon child exits before answering IPC `Ping`.
pub fn format_early_exit_error(exit_code: Option<i32>, log_tail: Option<&str>) -> String {
    let code_label = match exit_code {
        Some(c) => format!("exit code {c}"),
        None => "terminated by signal".to_string(),
    };
    match log_tail {
        Some(detail) if !detail.is_empty() => {
            format!("daemon exited early ({code_label}): {detail}")
        }
        _ => format!("daemon exited early ({code_label})"),
    }
}

/// Polls `ping_fn` and `child.try_wait()` until engine responds, exits early, or times out.
pub fn wait_for_child_ready(
    child: &mut Child,
    max_wait: Duration,
    base_dir: Option<&Path>,
    mut ping_fn: impl FnMut() -> bool,
) -> Result<(), String> {
    let deadline = Instant::now() + max_wait;
    while Instant::now() < deadline {
        if ping_fn() {
            return Ok(());
        }
        if let Ok(Some(status)) = child.try_wait() {
            if ping_fn() {
                return Ok(());
            }
            let tail = base_dir.and_then(read_startup_error_tail);
            return Err(format_early_exit_error(status.code(), tail.as_deref()));
        }
        thread::sleep(Duration::from_millis(100));
    }
    let tail = base_dir.and_then(read_startup_error_tail);
    match tail {
        Some(detail) => Err(format!(
            "timed out waiting for Ping after {}s ({detail})",
            max_wait.as_secs()
        )),
        None => Err(format!(
            "vela-engine started but did not respond to Ping within {}s",
            max_wait.as_secs()
        )),
    }
}

/// Lazy Named Pipe client with bounded I/O timeouts that never panics if `vela-engine` is offline.
#[derive(Debug, Clone)]
pub struct IpcClient {
    pipe_name: String,
    io_timeout: Duration,
    pending_calls: Arc<AtomicUsize>,
}

impl Default for IpcClient {
    fn default() -> Self {
        Self {
            pipe_name: DEFAULT_PIPE_NAME.to_string(),
            io_timeout: IPC_IO_TIMEOUT,
            pending_calls: Arc::new(AtomicUsize::new(0)),
        }
    }
}

struct PendingCallGuard(Arc<AtomicUsize>);

impl Drop for PendingCallGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn open_pipe_with_retry(pipe_name: &str, deadline: Instant) -> Result<std::fs::File, String> {
    let mut last_err = None;
    for attempt in 0..16 {
        match OpenOptions::new().read(true).write(true).open(pipe_name) {
            Ok(pipe) => return Ok(pipe),
            Err(err) => {
                let retryable = err.raw_os_error() == Some(231); // ERROR_PIPE_BUSY
                last_err = Some(err);
                if (!retryable && attempt > 1) || Instant::now() >= deadline {
                    break;
                }
                thread::sleep(Duration::from_millis(if retryable { 15 } else { 10 }));
            }
        }
    }
    let detail = last_err
        .map(|e| e.to_string())
        .unwrap_or_else(|| "unknown error".to_string());
    Err(format!("engine unavailable ({detail})"))
}

impl IpcClient {
    #[cfg(test)]
    pub fn with_pipe_name(pipe_name: String) -> Self {
        Self {
            pipe_name,
            io_timeout: IPC_IO_TIMEOUT,
            pending_calls: Arc::new(AtomicUsize::new(0)),
        }
    }

    #[cfg(test)]
    pub fn with_pipe_name_and_timeout(pipe_name: String, io_timeout: Duration) -> Self {
        Self {
            pipe_name,
            io_timeout,
            pending_calls: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn send(&self, request: &IpcRequest) -> Result<IpcResponse, String> {
        let prev = self.pending_calls.fetch_add(1, Ordering::AcqRel);
        if prev >= MAX_PENDING_IPC_CALLS {
            self.pending_calls.fetch_sub(1, Ordering::AcqRel);
            return Err("engine timed out (too many pending IPC calls)".to_string());
        }
        let guard = PendingCallGuard(Arc::clone(&self.pending_calls));
        let pipe_name = self.pipe_name.clone();
        let req = request.clone();
        let timeout = self.io_timeout;
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let guard = guard;
            let deadline = Instant::now() + timeout;
            let result = open_pipe_with_retry(&pipe_name, deadline).and_then(|mut pipe| {
                write_frame(&mut pipe, &req).map_err(|err| err.to_string())?;
                read_frame(&mut pipe).map_err(|err| err.to_string())
            });
            drop(guard);
            let _ = tx.send(result);
        });
        match rx.recv_timeout(timeout) {
            Ok(res) => res,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(format!(
                "engine IPC timed out after {}ms",
                timeout.as_millis()
            )),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err("engine IPC worker exited unexpectedly".to_string())
            }
        }
    }

    pub fn ping(&self) -> bool {
        matches!(self.send(&IpcRequest::Ping), Ok(IpcResponse::Pong))
    }

    /// Ensures `vela-engine` is running, launching it hidden and detecting early exit cleanly.
    pub fn ensure_engine_running_with_logs(
        &self,
        max_wait: Duration,
        base_dir: Option<&Path>,
    ) -> Result<(), String> {
        if self.ping() {
            return Ok(());
        }
        let Some(exe) = resolve_engine_exe_path() else {
            return Err(ENGINE_EXE_MISSING_SENTINEL.to_string());
        };
        if let Some(dir) = base_dir {
            let _ = std::fs::remove_file(dir.join("logs").join("engine_startup_error.log"));
        }
        let mut child = spawn_engine_daemon(&exe)?;
        wait_for_child_ready(&mut child, max_wait, base_dir, || self.ping())
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub fn ensure_engine_running(&self, max_wait: Duration) -> Result<(), String> {
        self.ensure_engine_running_with_logs(max_wait, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_and_detects_early_daemon_exit_with_startup_log() {
        let dir = std::env::temp_dir().join(format!("vela_ipc_early_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let logs = dir.join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(
            logs.join("engine_startup_error.log"),
            "first line\nsingle-instance mutex held",
        )
        .unwrap();

        let tail = read_startup_error_tail(&dir);
        assert_eq!(tail.as_deref(), Some("single-instance mutex held"));
        let msg = format_early_exit_error(Some(1), tail.as_deref());
        assert!(msg.contains("exit code 1") && msg.contains("single-instance mutex held"));

        // Spawn a harmless short-lived process that exits immediately with code 7.
        #[cfg(windows)]
        let mut child = Command::new("cmd.exe")
            .args(["/C", "exit", "7"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        #[cfg(windows)]
        {
            let err =
                wait_for_child_ready(&mut child, Duration::from_secs(3), Some(&dir), || false)
                    .unwrap_err();
            assert!(
                err.contains("exit code 7") && err.contains("single-instance mutex held"),
                "unexpected error: {err}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sl_r03_client_pending_cap_and_offline_retry() {
        let pipe = format!(r"\\.\pipe\vela-sl-r03-ui-missing-{}", std::process::id());
        let client = IpcClient::with_pipe_name_and_timeout(pipe, Duration::from_millis(150));
        let err = client.send(&IpcRequest::Ping).unwrap_err();
        assert!(err.contains("engine unavailable"), "unexpected: {err}");
        assert_eq!(client.pending_calls.load(Ordering::Acquire), 0);

        client
            .pending_calls
            .store(MAX_PENDING_IPC_CALLS, Ordering::Release);
        let busy = client.send(&IpcRequest::Ping).unwrap_err();
        assert!(busy.contains("too many pending"), "unexpected: {busy}");
        assert_eq!(
            client.pending_calls.load(Ordering::Acquire),
            MAX_PENDING_IPC_CALLS
        );
        client.pending_calls.store(0, Ordering::Release);
    }

    #[test]
    fn sl_r04_single_file_renamed_coexistence_and_bounded_error_log_tail() {
        let dir = std::env::temp_dir().join(format!(
            "vela_sl_r04_ui_{}_[2026] & Thử'",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let logs = dir.join("logs");
        std::fs::create_dir_all(&logs).unwrap();

        let renamed = dir.join("Vela [2026] & Thử'.exe");
        let sibling = dir.join("vela-engine.exe");
        std::fs::write(&renamed, b"stub").unwrap();
        std::fs::write(&sibling, b"stale").unwrap();

        assert_eq!(
            resolve_engine_exe_for_build(&renamed, true),
            Some(renamed.clone())
        );
        assert_eq!(
            resolve_engine_exe_for_build(&renamed, false),
            Some(sibling.clone())
        );

        let huge = format!("line1\r\nFAKE_INJECT\0{}", "x".repeat(80_000));
        std::fs::write(logs.join("engine_startup_error.log"), huge).unwrap();
        let tail = read_startup_error_tail(&dir).unwrap();
        assert!(!tail.contains('\r') && !tail.contains('\n') && !tail.contains('\0'));
        assert!(
            tail.len() <= 244,
            "tail len={} unexpectedly large",
            tail.len()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn sl_r05_wait_for_child_ready_surfaces_cli_exit_code_2() {
        let mut child = Command::new("cmd.exe")
            .args(["/C", "exit", "2"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let err =
            wait_for_child_ready(&mut child, Duration::from_secs(3), None, || false).unwrap_err();
        assert_eq!(err, "daemon exited early (exit code 2)");
    }
}
