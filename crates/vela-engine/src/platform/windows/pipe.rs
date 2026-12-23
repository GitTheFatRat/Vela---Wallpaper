//! Win32 Named Pipe wrapper for local `vela-engine` <-> `vela-ui` IPC.
//!
//! Uses RAII `CloseHandle` and length-prefixed JSON framing from `vela_core::ipc`.

use std::io;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum PipeError {
    #[error("Win32 pipe API '{api}' failed with error code {code} (0x{code:08X})")]
    Win32 { api: &'static str, code: u32 },

    #[error("pipe I/O error: {0}")]
    Io(#[from] io::Error),

    #[cfg(not(windows))]
    #[error("named pipes are only supported on Windows")]
    UnsupportedPlatform,
}

#[cfg(windows)]
mod imp {
    use std::io::{Read, Write};
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_PIPE_CONNECTED, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, ReadFile, WriteFile, FILE_ATTRIBUTE_NORMAL, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
    };
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PeekNamedPipe, PIPE_READMODE_BYTE,
        PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
    };
    use windows_sys::Win32::System::Threading::CreateMutexW;

    use super::*;

    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const PIPE_BUF_SIZE: u32 = 64 * 1024;
    // Allow headroom above `MAX_CONCURRENT_CLIENTS` (8) so the listener can still accept and
    // reply `server_busy` immediately instead of failing `CreateNamedPipeW` with ERROR_PIPE_BUSY.
    const PIPE_MAX_INSTANCES: u32 = 12;
    const DEFAULT_TIMEOUT_MS: u32 = 2_000;
    const ERROR_ALREADY_EXISTS: u32 = 183;

    /// RAII named mutex guard enforcing a single daemon instance per user session.
    pub struct SingleInstanceGuard {
        handle: usize,
    }

    impl SingleInstanceGuard {
        pub fn acquire(name: &str) -> Result<Option<Self>, PipeError> {
            let wide = utf16_null(name);
            // SAFETY: `wide` is null-terminated UTF-16; returned handle is owned and closed on Drop.
            #[allow(unsafe_code)]
            let handle = unsafe { CreateMutexW(null(), 0, wide.as_ptr()) };
            if handle.is_null() {
                // SAFETY: Reads error immediately after failed `CreateMutexW`.
                #[allow(unsafe_code)]
                let code = unsafe { GetLastError() };
                return Err(PipeError::Win32 {
                    api: "CreateMutexW",
                    code,
                });
            }
            // SAFETY: Checks `ERROR_ALREADY_EXISTS` immediately after `CreateMutexW`.
            #[allow(unsafe_code)]
            let code = unsafe { GetLastError() };
            if code == ERROR_ALREADY_EXISTS {
                // SAFETY: Closes duplicate handle we do not own as primary instance.
                #[allow(unsafe_code)]
                let _ = unsafe { CloseHandle(handle) };
                return Ok(None);
            }
            Ok(Some(Self {
                handle: handle as usize,
            }))
        }
    }

    impl Drop for SingleInstanceGuard {
        fn drop(&mut self) {
            if self.handle != 0 {
                // SAFETY: Releases mutex handle owned exclusively by `self`.
                #[allow(unsafe_code)]
                let _ = unsafe { CloseHandle(self.handle as HANDLE) };
                self.handle = 0;
            }
        }
    }

    fn utf16_null(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// RAII wrapper around a Win32 Named Pipe handle (stored as `usize` for `Send`).
    pub struct NamedPipeHandle {
        handle: usize,
        is_server: bool,
        connected: bool,
    }

    impl NamedPipeHandle {
        /// Creates a server-side duplex byte-mode Named Pipe instance.
        pub fn create_server(pipe_name: &str) -> Result<Self, PipeError> {
            let wide = utf16_null(pipe_name);
            // SAFETY: `wide` is null-terminated UTF-16; returned handle is owned by this struct.
            #[allow(unsafe_code)]
            let handle = unsafe {
                CreateNamedPipeW(
                    wide.as_ptr(),
                    PIPE_ACCESS_DUPLEX,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    PIPE_MAX_INSTANCES,
                    PIPE_BUF_SIZE,
                    PIPE_BUF_SIZE,
                    DEFAULT_TIMEOUT_MS,
                    null(),
                )
            };
            if handle == INVALID_HANDLE_VALUE || handle.is_null() {
                // SAFETY: Queries last Win32 error immediately after failed call.
                #[allow(unsafe_code)]
                let code = unsafe { GetLastError() };
                return Err(PipeError::Win32 {
                    api: "CreateNamedPipeW",
                    code,
                });
            }

            Ok(Self {
                handle: handle as usize,
                is_server: true,
                connected: false,
            })
        }

        /// Waits for a client connection on this server pipe instance.
        pub fn accept(&mut self) -> Result<(), PipeError> {
            // SAFETY: `self.handle` is a valid server pipe handle owned by `self`.
            #[allow(unsafe_code)]
            let ok = unsafe { ConnectNamedPipe(self.handle as HANDLE, null_mut()) };
            if ok != 0 {
                self.connected = true;
                return Ok(());
            }

            // SAFETY: Reads error code immediately after `ConnectNamedPipe`.
            #[allow(unsafe_code)]
            let code = unsafe { GetLastError() };
            if code == ERROR_PIPE_CONNECTED {
                self.connected = true;
                return Ok(());
            }
            Err(PipeError::Win32 {
                api: "ConnectNamedPipe",
                code,
            })
        }

        /// Waits up to `timeout` for at least 1 byte to arrive on the pipe (prevents slow/hung clients).
        pub fn wait_readable(&self, timeout: std::time::Duration) -> io::Result<()> {
            let deadline = std::time::Instant::now() + timeout;
            self.wait_readable_until(deadline)
        }

        fn wait_readable_until(&self, deadline: std::time::Instant) -> io::Result<()> {
            loop {
                let mut avail: u32 = 0;
                // SAFETY: `self.handle` is live; `avail` is valid stack storage.
                #[allow(unsafe_code)]
                let ok = unsafe {
                    PeekNamedPipe(
                        self.handle as HANDLE,
                        null_mut(),
                        0,
                        null_mut(),
                        &mut avail,
                        null_mut(),
                    )
                };
                if ok == 0 {
                    // SAFETY: Reads error immediately after failed `PeekNamedPipe`.
                    #[allow(unsafe_code)]
                    let code = unsafe { GetLastError() };
                    return Err(io::Error::from_raw_os_error(code as i32));
                }
                if avail > 0 {
                    return Ok(());
                }
                if std::time::Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "named pipe read timed out",
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        }

        /// Reads one IPC frame while enforcing `timeout` across both the 4-byte header and full body.
        pub fn read_frame_timeout<T: serde::de::DeserializeOwned>(
            &mut self,
            timeout: std::time::Duration,
        ) -> Result<T, vela_core::error::VelaError> {
            let deadline = std::time::Instant::now() + timeout;
            let mut reader = DeadlinePipeReader {
                pipe: self,
                deadline,
            };
            vela_core::ipc::read_frame(&mut reader)
        }

        /// Waits briefly for the peer to close after writing a reply so `DisconnectNamedPipe`
        /// does not discard unread data, without blocking forever on uncooperative clients.
        pub fn wait_peer_close(&self, timeout: std::time::Duration) {
            let deadline = std::time::Instant::now() + timeout;
            loop {
                let mut avail: u32 = 0;
                // SAFETY: `self.handle` is live; `avail` is valid stack storage.
                #[allow(unsafe_code)]
                let ok = unsafe {
                    PeekNamedPipe(
                        self.handle as HANDLE,
                        null_mut(),
                        0,
                        null_mut(),
                        &mut avail,
                        null_mut(),
                    )
                };
                if ok == 0 || std::time::Instant::now() >= deadline {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }

        /// Connects to an existing Named Pipe server as a client.
        pub fn connect_client(pipe_name: &str) -> Result<Self, PipeError> {
            let wide = utf16_null(pipe_name);
            // SAFETY: Opens existing pipe handle; owned and closed on `Drop`.
            #[allow(unsafe_code)]
            let handle = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    0,
                    null(),
                    OPEN_EXISTING,
                    FILE_ATTRIBUTE_NORMAL,
                    null_mut(),
                )
            };
            if handle == INVALID_HANDLE_VALUE || handle.is_null() {
                // SAFETY: Reads error code immediately after `CreateFileW`.
                #[allow(unsafe_code)]
                let code = unsafe { GetLastError() };
                return Err(PipeError::Win32 {
                    api: "CreateFileW(pipe)",
                    code,
                });
            }

            Ok(Self {
                handle: handle as usize,
                is_server: false,
                connected: true,
            })
        }
    }

    impl Read for NamedPipeHandle {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let len = buf.len().min(u32::MAX as usize) as u32;
            let mut read_bytes: u32 = 0;
            // SAFETY: `buf` is valid writable memory of `len` bytes and `self.handle` is live.
            #[allow(unsafe_code)]
            let ok = unsafe {
                ReadFile(
                    self.handle as HANDLE,
                    buf.as_mut_ptr(),
                    len,
                    &mut read_bytes,
                    null_mut(),
                )
            };
            if ok == 0 {
                // SAFETY: Queries last error immediately after failed `ReadFile`.
                #[allow(unsafe_code)]
                let code = unsafe { GetLastError() };
                return Err(io::Error::from_raw_os_error(code as i32));
            }
            Ok(read_bytes as usize)
        }
    }

    impl Write for NamedPipeHandle {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let len = buf.len().min(u32::MAX as usize) as u32;
            let mut written: u32 = 0;
            // SAFETY: `buf` is valid readable memory of `len` bytes and `self.handle` is live.
            #[allow(unsafe_code)]
            let ok = unsafe {
                WriteFile(
                    self.handle as HANDLE,
                    buf.as_ptr(),
                    len,
                    &mut written,
                    null_mut(),
                )
            };
            if ok == 0 {
                // SAFETY: Queries last error immediately after failed `WriteFile`.
                #[allow(unsafe_code)]
                let code = unsafe { GetLastError() };
                return Err(io::Error::from_raw_os_error(code as i32));
            }
            Ok(written as usize)
        }

        fn flush(&mut self) -> io::Result<()> {
            // Win32 `FlushFileBuffers` on a `PIPE_WAIT` named pipe blocks indefinitely until the
            // peer reads all buffered bytes; `WriteFile` already commits into the kernel pipe
            // buffer, and servers call `wait_peer_close` with a bounded timeout before Drop.
            Ok(())
        }
    }

    struct DeadlinePipeReader<'a> {
        pipe: &'a mut NamedPipeHandle,
        deadline: std::time::Instant,
    }

    impl Read for DeadlinePipeReader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.pipe.wait_readable_until(self.deadline)?;
            self.pipe.read(buf)
        }
    }

    impl Drop for NamedPipeHandle {
        fn drop(&mut self) {
            let raw = self.handle as HANDLE;
            if self.is_server && self.connected {
                // SAFETY: Disconnects connected client before closing server pipe handle.
                #[allow(unsafe_code)]
                let _ = unsafe { DisconnectNamedPipe(raw) };
            }
            if self.handle != 0 && raw != INVALID_HANDLE_VALUE {
                // SAFETY: Releases the OS pipe handle owned exclusively by this struct.
                #[allow(unsafe_code)]
                let _ = unsafe { CloseHandle(raw) };
                self.handle = 0;
            }
        }
    }
}

#[cfg(windows)]
#[allow(unused_imports)]
pub use imp::{NamedPipeHandle, SingleInstanceGuard};

#[cfg(all(test, windows))]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;

    use vela_core::ipc::{read_frame, write_frame, IpcRequest, IpcResponse};

    use super::*;

    static PIPE_SEQ: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn loopback_named_pipe_round_trip() {
        let seq = PIPE_SEQ.fetch_add(1, Ordering::Relaxed);
        let pipe_name = format!(r"\\.\pipe\vela-test-{}-{seq}", std::process::id());

        let mut server = NamedPipeHandle::create_server(&pipe_name).unwrap();
        let client_name = pipe_name.clone();
        let server_thread = thread::spawn(move || {
            server.accept().unwrap();
            let req: IpcRequest = read_frame(&mut server).unwrap();
            assert_eq!(req, IpcRequest::Ping);
            write_frame(&mut server, &IpcResponse::Pong).unwrap();
            server.wait_peer_close(std::time::Duration::from_millis(200));
        });

        let mut client = NamedPipeHandle::connect_client(&client_name).unwrap();
        write_frame(&mut client, &IpcRequest::Ping).unwrap();
        let resp: IpcResponse = read_frame(&mut client).unwrap();
        assert_eq!(resp, IpcResponse::Pong);

        server_thread.join().unwrap();
    }
}
