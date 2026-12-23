use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use vela_core::ipc::{read_frame, write_frame, IpcRequest, IpcResponse, DEFAULT_PIPE_NAME};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub const ENGINE_EXE_MISSING_SENTINEL: &str = "ENGINE_EXE_MISSING";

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

/// Locates `vela-engine.exe` next to the current UI executable (or itself in single-file builds).
pub fn resolve_engine_exe_path() -> Option<PathBuf> {
    let current = std::env::current_exe().ok()?;
    if cfg!(feature = "single-file-portable") {
        return Some(current);
    }
    let dir = current.parent()?;
    resolve_engine_exe_in_dir(dir)
}

/// Launches `vela-engine --daemon` in the background with no console window.
pub fn spawn_engine_daemon(exe_path: &Path) -> Result<(), String> {
    let mut cmd = Command::new(exe_path);
    cmd.arg("--daemon");
    if cfg!(feature = "single-file-portable") {
        cmd.arg("--portable");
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
        .map(|_| ())
        .map_err(|err| format!("{} ({err})", exe_path.display()))
}

/// Lazy Named Pipe client that never panics if `vela-engine` is offline.
#[derive(Debug, Clone)]
pub struct IpcClient {
    pipe_name: String,
}

impl Default for IpcClient {
    fn default() -> Self {
        Self {
            pipe_name: DEFAULT_PIPE_NAME.to_string(),
        }
    }
}

impl IpcClient {
    #[cfg(test)]
    pub fn with_pipe_name(pipe_name: String) -> Self {
        Self { pipe_name }
    }

    pub fn send(&self, request: &IpcRequest) -> Result<IpcResponse, String> {
        let mut last_err = None;
        let mut opened = None;
        for attempt in 0..4 {
            match OpenOptions::new()
                .read(true)
                .write(true)
                .open(&self.pipe_name)
            {
                Ok(pipe) => {
                    opened = Some(pipe);
                    break;
                }
                Err(err) => {
                    let retryable = err.raw_os_error() == Some(231); // ERROR_PIPE_BUSY
                    last_err = Some(err);
                    if !retryable && attempt > 0 {
                        break;
                    }
                    thread::sleep(Duration::from_millis(10));
                }
            }
        }
        let mut pipe = opened.ok_or_else(|| {
            let detail = last_err
                .map(|e| e.to_string())
                .unwrap_or_else(|| "unknown error".to_string());
            format!("engine unavailable ({detail})")
        })?;

        write_frame(&mut pipe, request).map_err(|err| err.to_string())?;
        read_frame(&mut pipe).map_err(|err| err.to_string())
    }

    pub fn ping(&self) -> bool {
        matches!(self.send(&IpcRequest::Ping), Ok(IpcResponse::Pong))
    }

    /// Ensures `vela-engine` is running, launching it hidden and polling `Ping` up to `max_wait`.
    pub fn ensure_engine_running(&self, max_wait: Duration) -> Result<(), String> {
        if self.ping() {
            return Ok(());
        }
        let Some(exe) = resolve_engine_exe_path() else {
            return Err(ENGINE_EXE_MISSING_SENTINEL.to_string());
        };
        spawn_engine_daemon(&exe)?;

        let deadline = Instant::now() + max_wait;
        while Instant::now() < deadline {
            thread::sleep(Duration::from_millis(100));
            if self.ping() {
                return Ok(());
            }
        }
        Err("vela-engine started but did not respond to Ping within timeout".to_string())
    }
}
