use std::sync::Arc;
use std::time::{Duration, Instant};

use winit::application::ApplicationHandler;
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{Window, WindowId};

use crate::platform::desktop::{
    plan_monitor_sync, replace_guards, should_reattach, AttachedWindowGuard, DesktopBackend,
    DesktopTarget, ReattachTrigger,
};
use crate::platform::windows::power::detect_is_laptop;
use crate::platform::windows::taskbar::TaskbarCreatedWatcher;
use crate::platform::windows::workerw::Win32DesktopBackend;
use crate::renderer::{init_gpu_context, GpuContext};

const LIVENESS_CHECK_INTERVAL: Duration = Duration::from_millis(500);
const REATTACH_RETRY_INTERVAL: Duration = Duration::from_millis(350);

/// Parses an optional `--seconds N` CLI argument (`N >= 1`).
#[cfg(test)]
pub fn parse_poc_seconds(args: &[String]) -> Result<Option<u64>, String> {
    parse_positive_u64_flag(args, "--seconds")
}

/// Parses an optional `--reattach-after N` CLI debug argument (`N >= 1`).
#[cfg(test)]
pub fn parse_reattach_after(args: &[String]) -> Result<Option<u64>, String> {
    parse_positive_u64_flag(args, "--reattach-after")
}

#[cfg(test)]
fn parse_positive_u64_flag(args: &[String], flag: &str) -> Result<Option<u64>, String> {
    let prefix = format!("{flag}=");
    let mut found: Option<String> = None;
    let mut i = 0usize;
    while i < args.len() {
        let arg = &args[i];
        let raw = if arg == flag {
            let next = args
                .get(i + 1)
                .ok_or_else(|| format!("missing value after {flag}"))?;
            i += 2;
            next.clone()
        } else if let Some(val) = arg.strip_prefix(&prefix) {
            if val.is_empty() {
                return Err(format!("missing value after {flag}"));
            }
            i += 1;
            val.to_string()
        } else {
            i += 1;
            continue;
        };
        if found.is_some() {
            return Err(format!("duplicate flag {flag}"));
        }
        found = Some(raw);
    }
    let Some(raw) = found else {
        return Ok(None);
    };
    let parsed: u64 = raw
        .parse()
        .map_err(|_| format!("invalid {flag} value '{raw}': expected positive integer"))?;
    if parsed == 0 {
        return Err(format!("{flag} must be >= 1"));
    }
    Ok(Some(parsed))
}

fn extract_hwnd(window: &Window) -> Result<usize, String> {
    let handle = window
        .window_handle()
        .map_err(|err| format!("failed to get window handle: {err}"))?;
    match handle.as_raw() {
        RawWindowHandle::Win32(win32) => Ok(win32.hwnd.get() as usize),
        _ => Err("expected Win32 window handle".to_string()),
    }
}

struct AttachedMonitorWindows {
    specs: Vec<(String, Arc<Window>, u32, u32)>,
    guards: Vec<AttachedWindowGuard>,
    windows: Vec<Arc<Window>>,
}

struct PocApp {
    duration: Option<Duration>,
    reattach_after: Option<Duration>,
    reattach_forced_once: bool,
    start_time: Option<Instant>,
    last_liveness_check: Instant,
    next_retry_at: Option<Instant>,
    pending_reattach_reason: Option<&'static str>,
    reattach_count: u32,
    backend: Win32DesktopBackend,
    taskbar_watcher: Option<TaskbarCreatedWatcher>,
    target: Option<DesktopTarget>,
    gpu: Option<GpuContext>,
    guards: Vec<AttachedWindowGuard>,
    windows: Vec<Arc<Window>>,
    init_error: Option<String>,
    shutting_down: bool,
}

impl PocApp {
    fn new(duration: Option<Duration>, reattach_after: Option<Duration>) -> Self {
        Self {
            duration,
            reattach_after,
            reattach_forced_once: false,
            start_time: None,
            last_liveness_check: Instant::now(),
            next_retry_at: None,
            pending_reattach_reason: None,
            reattach_count: 0,
            backend: Win32DesktopBackend::new(),
            taskbar_watcher: None,
            target: None,
            gpu: None,
            guards: Vec::new(),
            windows: Vec::new(),
            init_error: None,
            shutting_down: false,
        }
    }

    fn create_and_attach_windows(
        &self,
        event_loop: &ActiveEventLoop,
        target: &DesktopTarget,
    ) -> Result<AttachedMonitorWindows, String> {
        let monitors = self
            .backend
            .enumerate_monitors()
            .map_err(|err| err.to_string())?;
        let workerw_origin = self
            .backend
            .client_origin_screen(target.workerw)
            .map_err(|err| err.to_string())?;
        let plans = plan_monitor_sync(&monitors, workerw_origin, &[]);

        let mut window_specs = Vec::with_capacity(plans.len());
        let mut guards = Vec::with_capacity(plans.len());
        let mut windows = Vec::with_capacity(plans.len());

        for plan in plans {
            let rect = plan.client_rect;
            let width = rect.width.max(1) as u32;
            let height = rect.height.max(1) as u32;
            let attrs = Window::default_attributes()
                .with_title("Vela Wallpaper")
                .with_decorations(false)
                .with_resizable(false)
                .with_active(false)
                .with_visible(false)
                .with_position(PhysicalPosition::new(rect.x, rect.y))
                .with_inner_size(PhysicalSize::new(width, height));

            let window = Arc::new(
                event_loop
                    .create_window(attrs)
                    .map_err(|err| format!("failed to create window: {err}"))?,
            );
            let hwnd = extract_hwnd(&window)?;
            self.backend
                .prepare_child_window(hwnd)
                .map_err(|err| err.to_string())?;
            let guard = self
                .backend
                .attach_window(hwnd, target)
                .map_err(|err| err.to_string())?;
            self.backend
                .position_child_window(hwnd, rect)
                .map_err(|err| err.to_string())?;

            guards.push(guard);
            windows.push(Arc::clone(&window));
            window_specs.push((plan.monitor_name, window, width, height));
        }

        Ok(AttachedMonitorWindows {
            specs: window_specs,
            guards,
            windows,
        })
    }

    fn setup(&mut self, event_loop: &ActiveEventLoop) -> Result<(), String> {
        let _ = self
            .backend
            .enable_dpi_awareness()
            .map_err(|err| err.to_string())?;

        match TaskbarCreatedWatcher::new() {
            Ok(watcher) => {
                tracing::info!(
                    msg_id = watcher.message_id(),
                    "registered TaskbarCreated watcher"
                );
                self.taskbar_watcher = Some(watcher);
            }
            Err(err) => {
                tracing::warn!(error = %err, "TaskbarCreated watcher unavailable; relying on IsWindow polling");
            }
        }

        let target = self
            .backend
            .resolve_target()
            .map_err(|err| err.to_string())?;
        let attached = self.create_and_attach_windows(event_loop, &target)?;

        let is_laptop = detect_is_laptop().unwrap_or(false);
        let default_graphics = vela_core::config::GraphicsConfig::default();
        let gpu = init_gpu_context(
            event_loop.owned_display_handle(),
            &attached.specs,
            &default_graphics,
            is_laptop,
        )
        .map_err(|err| err.to_string())?;

        self.guards = attached.guards;
        self.windows = attached.windows;
        self.target = Some(target);
        self.gpu = Some(gpu);
        self.start_time = Some(Instant::now());
        Ok(())
    }

    fn rebuild_all_for_target(&mut self, event_loop: &ActiveEventLoop, target: DesktopTarget) {
        if let Some(gpu) = self.gpu.take() {
            drop(gpu);
        }
        replace_guards(&mut self.guards, Vec::new());
        self.windows.clear();

        match self.create_and_attach_windows(event_loop, &target) {
            Ok(attached) => {
                let is_laptop = detect_is_laptop().unwrap_or(false);
                let default_graphics = vela_core::config::GraphicsConfig::default();
                match init_gpu_context(
                    event_loop.owned_display_handle(),
                    &attached.specs,
                    &default_graphics,
                    is_laptop,
                ) {
                    Ok(gpu) => {
                        replace_guards(&mut self.guards, attached.guards);
                        self.windows = attached.windows;
                        self.target = Some(target);
                        self.gpu = Some(gpu);
                        self.pending_reattach_reason = None;
                        self.next_retry_at = None;
                        self.reattach_count += 1;
                        tracing::info!(
                            reattach_count = self.reattach_count,
                            monitors = attached.specs.len(),
                            workerw = format_args!("0x{:X}", target.workerw),
                            "reattached desktop windows and rebuilt swapchains"
                        );
                    }
                    Err(err) => {
                        replace_guards(&mut Vec::new(), attached.guards);
                        tracing::warn!(error = %err, "gpu reinit failed during reattach; will retry");
                        self.next_retry_at = Some(Instant::now() + REATTACH_RETRY_INTERVAL);
                    }
                }
            }
            Err(err) => {
                tracing::warn!(error = %err, "window recreate failed during reattach; will retry");
                self.next_retry_at = Some(Instant::now() + REATTACH_RETRY_INTERVAL);
            }
        }
    }

    fn attempt_reattach(&mut self, event_loop: &ActiveEventLoop, reason: &'static str) {
        tracing::info!(reason, "reattach step 1/3: detaching old guards");
        let old_count = self.guards.len();
        replace_guards(&mut self.guards, Vec::new());
        tracing::info!(detached = old_count, "reattach step 2/3: resolving target");

        let target = match self.backend.resolve_target() {
            Ok(t) => t,
            Err(err) => {
                tracing::warn!(error = %err, "resolve_target failed during Explorer restart; retrying later");
                self.pending_reattach_reason = Some(reason);
                self.next_retry_at = Some(Instant::now() + REATTACH_RETRY_INTERVAL);
                return;
            }
        };
        tracing::info!(
            topology = ?target.topology,
            workerw = format_args!("0x{:X}", target.workerw),
            "reattach step 3/3: reattaching and syncing monitors"
        );

        let all_windows_alive = !self.windows.is_empty()
            && self
                .windows
                .iter()
                .all(|w| extract_hwnd(w).is_ok_and(|hwnd| self.backend.is_window_valid(hwnd)));
        let monitors = match self.backend.enumerate_monitors() {
            Ok(m) => m,
            Err(err) => {
                tracing::warn!(error = %err, "enumerate_monitors failed; retrying later");
                self.pending_reattach_reason = Some(reason);
                self.next_retry_at = Some(Instant::now() + REATTACH_RETRY_INTERVAL);
                return;
            }
        };
        let workerw_origin = self
            .backend
            .client_origin_screen(target.workerw)
            .unwrap_or((0, 0));
        let existing_sizes = self
            .gpu
            .as_ref()
            .map(GpuContext::surface_sizes)
            .unwrap_or_default();
        let plans = plan_monitor_sync(&monitors, workerw_origin, &existing_sizes);

        if !all_windows_alive || plans.len() != self.windows.len() {
            self.rebuild_all_for_target(event_loop, target);
            return;
        }

        let mut next_guards = Vec::with_capacity(self.windows.len());
        for (idx, (window, plan)) in self.windows.iter().zip(plans.iter()).enumerate() {
            let Ok(hwnd) = extract_hwnd(window) else {
                self.rebuild_all_for_target(event_loop, target);
                return;
            };
            if self.backend.prepare_child_window(hwnd).is_err() {
                self.rebuild_all_for_target(event_loop, target);
                return;
            }
            let Ok(guard) = self.backend.attach_window(hwnd, &target) else {
                self.rebuild_all_for_target(event_loop, target);
                return;
            };
            if self
                .backend
                .position_child_window(hwnd, plan.client_rect)
                .is_err()
            {
                let _ = guard.detach();
                self.rebuild_all_for_target(event_loop, target);
                return;
            }
            if plan.needs_reconfigure {
                if let Some(gpu) = self.gpu.as_mut() {
                    gpu.reconfigure_surface(
                        idx,
                        plan.client_rect.width.max(1) as u32,
                        plan.client_rect.height.max(1) as u32,
                    );
                }
            }
            next_guards.push(guard);
        }

        replace_guards(&mut self.guards, next_guards);
        self.target = Some(target);
        self.pending_reattach_reason = None;
        self.next_retry_at = None;
        self.reattach_count += 1;
        tracing::info!(
            reattach_count = self.reattach_count,
            monitors = plans.len(),
            "reattach complete"
        );
    }

    fn shutdown(&mut self, event_loop: &ActiveEventLoop) {
        if self.shutting_down {
            return;
        }
        self.shutting_down = true;

        let elapsed = self
            .start_time
            .map(|t| t.elapsed().as_secs_f32())
            .unwrap_or(0.0);

        if let Some(gpu) = self.gpu.take() {
            let total_frames: u64 = gpu.surfaces.iter().map(|s| s.frames_rendered).sum();
            println!(
                "adapter: {} | backend={} | used_fallback={} | reattaches={}",
                gpu.adapter_name, gpu.resolved_backend, gpu.used_fallback, self.reattach_count
            );
            println!("surfaces: {}", gpu.surfaces.len());
            for surface in &gpu.surfaces {
                println!(
                    "  {} | {}x{} | frames={}",
                    surface.monitor_name,
                    surface.config.width,
                    surface.config.height,
                    surface.frames_rendered
                );
            }
            println!("total_frames: {total_frames} | elapsed={elapsed:.2}s");
            drop(gpu);
        }

        replace_guards(&mut self.guards, Vec::new());
        self.windows.clear();
        self.taskbar_watcher = None;
        event_loop.exit();
    }
}

impl ApplicationHandler for PocApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.gpu.is_some() || self.shutting_down {
            return;
        }
        if let Err(err) = self.setup(event_loop) {
            self.init_error = Some(err);
            self.shutdown(event_loop);
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        if matches!(event, WindowEvent::CloseRequested) {
            self.shutdown(event_loop);
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.shutting_down {
            return;
        }
        event_loop.set_control_flow(ControlFlow::Poll);

        if let (Some(limit), Some(started)) = (self.duration, self.start_time) {
            if started.elapsed() >= limit {
                self.shutdown(event_loop);
                return;
            }
        }

        if !self.reattach_forced_once {
            if let (Some(delay), Some(started)) = (self.reattach_after, self.start_time) {
                if started.elapsed() >= delay {
                    self.reattach_forced_once = true;
                    self.attempt_reattach(event_loop, "debug --reattach-after");
                }
            }
        }

        let taskbar_created = self
            .taskbar_watcher
            .as_ref()
            .is_some_and(TaskbarCreatedWatcher::take_taskbar_created);
        if taskbar_created {
            self.attempt_reattach(event_loop, "TaskbarCreated");
        } else if let Some(reason) = self.pending_reattach_reason {
            let ready = self.next_retry_at.is_none_or(|t| Instant::now() >= t);
            if ready {
                self.attempt_reattach(event_loop, reason);
            }
        } else if self.last_liveness_check.elapsed() >= LIVENESS_CHECK_INTERVAL {
            self.last_liveness_check = Instant::now();
            let workerw_valid = self
                .target
                .is_some_and(|t| self.backend.is_window_valid(t.workerw));
            if should_reattach(ReattachTrigger {
                taskbar_created_event: false,
                workerw_valid,
            }) {
                self.attempt_reattach(event_loop, "WorkerW invalid");
            }
        }

        if let (Some(gpu), Some(started)) = (self.gpu.as_mut(), self.start_time) {
            gpu.render_all(started.elapsed().as_secs_f32());
        }
    }
}

pub fn run_poc_shader(
    duration_secs: Option<u64>,
    reattach_after: Option<u64>,
) -> Result<(), String> {
    let event_loop =
        EventLoop::new().map_err(|err| format!("failed to create event loop: {err}"))?;
    let mut app = PocApp::new(
        duration_secs.map(Duration::from_secs),
        reattach_after.map(Duration::from_secs),
    );
    event_loop
        .run_app(&mut app)
        .map_err(|err| format!("event loop error: {err}"))?;
    if let Some(err) = app.init_error {
        return Err(err);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn parses_poc_seconds_flag() {
        assert_eq!(parse_poc_seconds(&args(&["--poc-shader"])), Ok(None));
        assert_eq!(
            parse_poc_seconds(&args(&["--poc-shader", "--seconds", "5"])),
            Ok(Some(5))
        );
        assert!(parse_poc_seconds(&args(&["--poc-shader", "--seconds"])).is_err());
        assert!(parse_poc_seconds(&args(&["--poc-shader", "--seconds", "0"])).is_err());
        assert!(parse_poc_seconds(&args(&["--poc-shader", "--seconds", "abc"])).is_err());
    }

    #[test]
    fn parses_reattach_after_flag() {
        assert_eq!(parse_reattach_after(&args(&["--poc-shader"])), Ok(None));
        assert_eq!(
            parse_reattach_after(&args(&["--poc-shader", "--reattach-after", "2"])),
            Ok(Some(2))
        );
        assert!(parse_reattach_after(&args(&["--poc-shader", "--reattach-after"])).is_err());
        assert!(parse_reattach_after(&args(&["--poc-shader", "--reattach-after", "0"])).is_err());
        assert!(parse_reattach_after(&args(&["--poc-shader", "--reattach-after", "x"])).is_err());
    }
}
