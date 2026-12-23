//! Process priority and parent-console attachment helpers for Windows builds.
//!
//! Keeps `vela-engine.exe` yielding CPU to foreground games/apps and lets release
//! GUI-subsystem binaries print CLI output (`--probe`, `--help`) when invoked from a shell.

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, SetPriorityClass, BELOW_NORMAL_PRIORITY_CLASS,
    };

    /// Lowers the current process priority to `BELOW_NORMAL_PRIORITY_CLASS`.
    pub fn set_below_normal_priority() -> bool {
        // SAFETY: `GetCurrentProcess()` returns a pseudo-handle valid for the calling process.
        #[allow(unsafe_code)]
        let ok = unsafe { SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS) };
        ok != 0
    }

    /// Attaches stdout/stderr to the caller's terminal when launched with CLI flags.
    pub fn attach_parent_console() -> bool {
        // SAFETY: Standard Win32 call attaching to the launching console if one exists.
        #[allow(unsafe_code)]
        let ok = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
        ok != 0
    }
}

#[cfg(windows)]
pub use imp::{attach_parent_console, set_below_normal_priority};

#[cfg(not(windows))]
pub fn set_below_normal_priority() -> bool {
    false
}

#[cfg(not(windows))]
pub fn attach_parent_console() -> bool {
    false
}
