//! Hidden top-level Win32 listener for `TaskbarCreated` broadcasts from `explorer.exe`.
//!
//! `HWND_MESSAGE` and `WS_CHILD` windows do not receive `HWND_BROADCAST` messages on Windows,
//! so a hidden unowned `WS_POPUP` window is created on the event-loop thread.

use crate::platform::desktop::DesktopError;

#[cfg(windows)]
mod imp {
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    use windows_sys::Win32::Foundation::{GetLastError, HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, RegisterWindowMessageW,
        UnregisterClassW, WNDCLASSW, WS_POPUP,
    };

    use super::*;

    const WATCHER_CLASS_NAME: &str = "VelaTaskbarWatcher";

    static TASKBAR_CREATED_MSG: AtomicU32 = AtomicU32::new(0);
    static TASKBAR_CREATED_PENDING: AtomicBool = AtomicBool::new(false);

    fn utf16_null(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    #[allow(unsafe_code)]
    unsafe extern "system" fn watcher_wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let target_msg = TASKBAR_CREATED_MSG.load(Ordering::Relaxed);
        if target_msg != 0 && msg == target_msg {
            TASKBAR_CREATED_PENDING.store(true, Ordering::Release);
            return 0;
        }
        // SAFETY: Forwards all other messages to the default Win32 window procedure.
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    pub struct TaskbarCreatedWatcher {
        hwnd: usize,
        class_name: Vec<u16>,
        hinstance: usize,
        msg_id: u32,
    }

    impl TaskbarCreatedWatcher {
        pub fn new() -> Result<Self, DesktopError> {
            let msg_name = utf16_null("TaskbarCreated");
            // SAFETY: `msg_name` is null-terminated UTF-16.
            #[allow(unsafe_code)]
            let msg_id = unsafe { RegisterWindowMessageW(msg_name.as_ptr()) };
            if msg_id == 0 {
                // SAFETY: Reads last error immediately after failed Win32 call.
                #[allow(unsafe_code)]
                let code = unsafe { GetLastError() };
                return Err(DesktopError::Win32 {
                    api: "RegisterWindowMessageW",
                    code,
                });
            }

            TASKBAR_CREATED_MSG.store(msg_id, Ordering::Relaxed);
            TASKBAR_CREATED_PENDING.store(false, Ordering::Release);

            // SAFETY: Passing null returns the current module handle.
            #[allow(unsafe_code)]
            let hinstance = unsafe { GetModuleHandleW(null()) };
            let class_name = utf16_null(WATCHER_CLASS_NAME);
            let wc = WNDCLASSW {
                style: 0,
                lpfnWndProc: Some(watcher_wndproc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinstance,
                hIcon: null_mut(),
                hCursor: null_mut(),
                hbrBackground: null_mut(),
                lpszMenuName: null(),
                lpszClassName: class_name.as_ptr(),
            };

            // SAFETY: `wc` and `class_name` remain valid during `RegisterClassW`.
            #[allow(unsafe_code)]
            let atom = unsafe { RegisterClassW(&wc) };
            if atom == 0 {
                // ERROR_CLASS_ALREADY_EXISTS (1410) is benign if re-created in the same process.
                // SAFETY: Reads last error immediately after `RegisterClassW`.
                #[allow(unsafe_code)]
                let code = unsafe { GetLastError() };
                if code != 1410 {
                    return Err(DesktopError::Win32 {
                        api: "RegisterClassW",
                        code,
                    });
                }
            }

            let title = utf16_null("VelaTaskbarWatcher");
            // SAFETY: Creates an app-owned hidden unowned top-level `WS_POPUP` window.
            #[allow(unsafe_code)]
            let hwnd = unsafe {
                CreateWindowExW(
                    0,
                    class_name.as_ptr(),
                    title.as_ptr(),
                    WS_POPUP,
                    0,
                    0,
                    0,
                    0,
                    null_mut(),
                    null_mut(),
                    hinstance,
                    null(),
                )
            };
            if hwnd.is_null() {
                // SAFETY: Reads last error immediately after failed `CreateWindowExW`.
                #[allow(unsafe_code)]
                let code = unsafe { GetLastError() };
                return Err(DesktopError::Win32 {
                    api: "CreateWindowExW(TaskbarWatcher)",
                    code,
                });
            }

            Ok(Self {
                hwnd: hwnd as usize,
                class_name,
                hinstance: hinstance as usize,
                msg_id,
            })
        }

        pub fn message_id(&self) -> u32 {
            self.msg_id
        }

        pub fn take_taskbar_created(&self) -> bool {
            TASKBAR_CREATED_PENDING.swap(false, Ordering::AcqRel)
        }
    }

    impl Drop for TaskbarCreatedWatcher {
        fn drop(&mut self) {
            if self.hwnd != 0 {
                // SAFETY: Destroys only the hidden watcher window owned by this struct.
                #[allow(unsafe_code)]
                let _ = unsafe { DestroyWindow(self.hwnd as HWND) };
                self.hwnd = 0;
            }
            // SAFETY: Unregisters the watcher class owned by this module if unused.
            #[allow(unsafe_code)]
            let _ = unsafe {
                UnregisterClassW(
                    self.class_name.as_ptr(),
                    self.hinstance as *mut core::ffi::c_void,
                )
            };
        }
    }
}

#[cfg(windows)]
pub use imp::TaskbarCreatedWatcher;

#[cfg(not(windows))]
pub struct TaskbarCreatedWatcher;

#[cfg(not(windows))]
impl TaskbarCreatedWatcher {
    pub fn new() -> Result<Self, DesktopError> {
        Err(DesktopError::UnsupportedPlatform)
    }

    pub fn message_id(&self) -> u32 {
        0
    }

    pub fn take_taskbar_created(&self) -> bool {
        false
    }
}
