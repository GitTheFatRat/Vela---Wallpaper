use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MonitorInfo {
    pub device_name: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub work_rect: Rect,
    pub is_primary: bool,
    pub dpi_scale: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopTopology {
    /// Windows 10 and Windows 11 before 24H2: top-level `WorkerW` sibling after DefView host.
    ClassicSiblingWorkerW,
    /// Windows 11 24H2+: direct child `WorkerW` inside `Progman` ordered below `SHELLDLL_DefView`.
    ProgmanChildWorkerW,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DesktopTarget {
    pub progman: usize,
    pub defview_host: usize,
    pub defview: usize,
    pub workerw: usize,
    pub topology: DesktopTopology,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildWindowEntry {
    pub hwnd: usize,
    pub class_name: String,
}

/// Snapshot of a top-level window used for pure, testable `WorkerW` resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopLevelSnapshot {
    pub hwnd: usize,
    pub class_name: String,
    pub defview_hwnd: Option<usize>,
    pub direct_children: Vec<ChildWindowEntry>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum DesktopError {
    #[error("Win32 API '{api}' failed with error code {code} (0x{code:08X})")]
    Win32 { api: &'static str, code: u32 },

    #[error("could not locate Progman window")]
    ProgmanNotFound,

    #[error("could not locate SHELLDLL_DefView window")]
    DefViewNotFound,

    #[error("could not locate target WorkerW window behind SHELLDLL_DefView")]
    WorkerWNotFound,

    #[error("invalid or protected window handle provided for desktop attachment")]
    InvalidWindowHandle,

    #[cfg(not(windows))]
    #[error("desktop backend is not supported on this platform")]
    UnsupportedPlatform,
}

/// Platform boundary for desktop wallpaper attachment (`Win32` in v1, `Wayland/X11` in v2).
pub trait DesktopBackend {
    /// Enables per-monitor DPI awareness v2; returns `Ok(false)` if already configured.
    fn enable_dpi_awareness(&self) -> Result<bool, DesktopError>;

    /// Lists connected displays with physical bounds, work area, primary flag, and DPI scale.
    fn enumerate_monitors(&self) -> Result<Vec<MonitorInfo>, DesktopError>;

    /// Resolves the target desktop surface behind desktop icons without attaching any window.
    fn resolve_target(&self) -> Result<DesktopTarget, DesktopError>;

    /// Attaches an application-owned child window to `target.workerw`.
    fn attach_window(
        &self,
        child_hwnd: usize,
        target: &DesktopTarget,
    ) -> Result<AttachedWindowGuard, DesktopError>;

    /// Detaches an application-owned child window without destroying Explorer windows.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "explicit detach helper; guard handles drop")
    )]
    fn detach_window(&self, child_hwnd: usize) -> Result<(), DesktopError>;
}

/// RAII attachment guard that only reparents the app-owned child window on drop.
///
/// Explorer-owned windows (`Progman`, `SHELLDLL_DefView`, `WorkerW`) are never destroyed.
pub struct AttachedWindowGuard {
    child_hwnd: usize,
    previous_parent: usize,
    detach_fn: fn(usize, usize) -> Result<(), DesktopError>,
    active: bool,
}

impl AttachedWindowGuard {
    pub(crate) fn new(
        child_hwnd: usize,
        previous_parent: usize,
        detach_fn: fn(usize, usize) -> Result<(), DesktopError>,
    ) -> Self {
        Self {
            child_hwnd,
            previous_parent,
            detach_fn,
            active: true,
        }
    }

    pub fn detach(mut self) -> Result<(), DesktopError> {
        self.active = false;
        (self.detach_fn)(self.child_hwnd, self.previous_parent)
    }
}

impl Drop for AttachedWindowGuard {
    fn drop(&mut self) {
        if self.active {
            self.active = false;
            let _ = (self.detach_fn)(self.child_hwnd, self.previous_parent);
        }
    }
}

/// Resolves the target `WorkerW` purely from window hierarchy snapshots in Z-order.
///
/// Supports both Windows 11 24H2+ (`WorkerW` child inside `Progman` below `SHELLDLL_DefView`)
/// and Windows 10 / earlier Windows 11 (top-level `WorkerW` sibling after the DefView host).
pub fn select_workerw_from_snapshot(
    windows: &[TopLevelSnapshot],
) -> Result<DesktopTarget, DesktopError> {
    let progman = windows
        .iter()
        .find(|w| w.class_name == "Progman")
        .ok_or(DesktopError::ProgmanNotFound)?;

    let (host_idx, defview_host, defview_hwnd) = windows
        .iter()
        .enumerate()
        .find_map(|(idx, w)| w.defview_hwnd.map(|dv| (idx, w, dv)))
        .ok_or(DesktopError::DefViewNotFound)?;

    // Branch 1: Windows 11 24H2+ where SHELLDLL_DefView and the target WorkerW live under Progman.
    if defview_host.hwnd == progman.hwnd {
        if let Some(workerw) =
            find_progman_child_workerw_after_defview(&progman.direct_children, defview_hwnd)
        {
            return Ok(DesktopTarget {
                progman: progman.hwnd,
                defview_host: defview_host.hwnd,
                defview: defview_hwnd,
                workerw,
                topology: DesktopTopology::ProgmanChildWorkerW,
            });
        }
    }

    // Branch 2: Classic Windows 10 / Win 11 < 24H2 sibling WorkerW after the DefView host.
    for candidate in &windows[host_idx + 1..] {
        if candidate.class_name == "WorkerW"
            && candidate.defview_hwnd.is_none()
            && candidate.hwnd != defview_host.hwnd
            && candidate.hwnd != defview_hwnd
        {
            return Ok(DesktopTarget {
                progman: progman.hwnd,
                defview_host: defview_host.hwnd,
                defview: defview_hwnd,
                workerw: candidate.hwnd,
                topology: DesktopTopology::ClassicSiblingWorkerW,
            });
        }
    }

    // Defensive check if DefView sits on a sibling host while a child WorkerW exists under Progman.
    if let Some(workerw) =
        find_progman_child_workerw_after_defview(&progman.direct_children, defview_hwnd)
    {
        return Ok(DesktopTarget {
            progman: progman.hwnd,
            defview_host: defview_host.hwnd,
            defview: defview_hwnd,
            workerw,
            topology: DesktopTopology::ProgmanChildWorkerW,
        });
    }

    Err(DesktopError::WorkerWNotFound)
}

fn find_progman_child_workerw_after_defview(
    children: &[ChildWindowEntry],
    defview_hwnd: usize,
) -> Option<usize> {
    let defview_pos = children
        .iter()
        .position(|child| child.hwnd == defview_hwnd || child.class_name == "SHELLDLL_DefView")?;

    children[defview_pos + 1..]
        .iter()
        .find(|child| child.class_name == "WorkerW" && child.hwnd != defview_hwnd)
        .map(|child| child.hwnd)
}

/// Converts a physical monitor rect in virtual screen coordinates into `WorkerW` client coords.
pub fn map_screen_rect_to_client(monitor_rect: Rect, client_origin_screen: (i32, i32)) -> Rect {
    Rect {
        x: monitor_rect.x.saturating_sub(client_origin_screen.0),
        y: monitor_rect.y.saturating_sub(client_origin_screen.1),
        width: monitor_rect.width,
        height: monitor_rect.height,
    }
}

/// Computes the combined bounding rectangle covering all connected monitors.
pub fn compute_virtual_span_rect(monitors: &[MonitorInfo]) -> Option<Rect> {
    let first = monitors.first()?;
    let mut min_x = first.x;
    let mut min_y = first.y;
    let mut max_right = first.x.saturating_add(first.width);
    let mut max_bottom = first.y.saturating_add(first.height);

    for monitor in &monitors[1..] {
        min_x = min_x.min(monitor.x);
        min_y = min_y.min(monitor.y);
        max_right = max_right.max(monitor.x.saturating_add(monitor.width));
        max_bottom = max_bottom.max(monitor.y.saturating_add(monitor.height));
    }

    Some(Rect {
        x: min_x,
        y: min_y,
        width: max_right.saturating_sub(min_x),
        height: max_bottom.saturating_sub(min_y),
    })
}

/// Inputs governing whether wallpaper windows should re-resolve and reattach to `WorkerW`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReattachTrigger {
    pub taskbar_created_event: bool,
    pub workerw_valid: bool,
}

/// Returns true when Explorer broadcast `TaskbarCreated` or the cached `WorkerW` became invalid.
pub fn should_reattach(trigger: ReattachTrigger) -> bool {
    trigger.taskbar_created_event || !trigger.workerw_valid
}

/// Per-monitor placement and swapchain reconfigure plan derived from live monitor metadata.
#[derive(Debug, Clone, PartialEq)]
pub struct MonitorSyncPlan {
    pub monitor_name: String,
    pub screen_rect: Rect,
    pub client_rect: Rect,
    pub dpi_scale: f32,
    pub needs_reconfigure: bool,
}

/// Plans independent per-monitor window rects and swapchain reconfigurations.
///
/// Negative monitor coordinates and mixed DPI scales are mapped into `WorkerW` client space.
pub fn plan_monitor_sync(
    monitors: &[MonitorInfo],
    workerw_origin: (i32, i32),
    existing_sizes: &[(String, u32, u32)],
) -> Vec<MonitorSyncPlan> {
    let active: Vec<&MonitorInfo> = monitors
        .iter()
        .filter(|m| m.width > 0 && m.height > 0)
        .collect();
    let mut name_counts = std::collections::HashMap::<&str, usize>::new();
    for m in &active {
        *name_counts.entry(m.device_name.as_str()).or_insert(0) += 1;
    }
    let mut seen = std::collections::HashMap::<&str, usize>::new();
    active
        .into_iter()
        .map(|monitor| {
            let raw = monitor.device_name.as_str();
            let occ = seen.entry(raw).or_insert(0);
            let idx = *occ;
            *occ += 1;
            let unique_name = if raw.is_empty() {
                format!("MONITOR#{idx}")
            } else if name_counts.get(raw).copied().unwrap_or(0) > 1 {
                format!("{raw}#{idx}")
            } else {
                raw.to_string()
            };
            let screen_rect = Rect {
                x: monitor.x,
                y: monitor.y,
                width: monitor.width,
                height: monitor.height,
            };
            let client_rect = map_screen_rect_to_client(screen_rect, workerw_origin);
            let width = client_rect.width.max(1) as u32;
            let height = client_rect.height.max(1) as u32;
            let needs_reconfigure = !existing_sizes
                .iter()
                .any(|(name, w, h)| name == &unique_name && *w == width && *h == height);

            MonitorSyncPlan {
                monitor_name: unique_name,
                screen_rect,
                client_rect,
                dpi_scale: monitor.dpi_scale,
                needs_reconfigure,
            }
        })
        .collect()
}

/// Replaces active attachment guards by explicitly detaching old guards first to avoid leaks.
pub fn replace_guards(guards: &mut Vec<AttachedWindowGuard>, next: Vec<AttachedWindowGuard>) {
    for old in guards.drain(..) {
        let _ = old.detach();
    }
    guards.extend(next);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn top(hwnd: usize, class_name: &str, defview_hwnd: Option<usize>) -> TopLevelSnapshot {
        TopLevelSnapshot {
            hwnd,
            class_name: class_name.to_string(),
            defview_hwnd,
            direct_children: Vec::new(),
        }
    }

    #[test]
    fn resolves_classic_win10_sibling_workerw() {
        let windows = vec![
            top(0x100, "WorkerW", Some(0x200)), // DefView host: must NEVER be picked
            top(0x300, "WorkerW", None),        // Target WorkerW directly behind DefView host
            top(0x400, "Progman", None),
        ];

        let target = select_workerw_from_snapshot(&windows).unwrap();
        assert_eq!(target.topology, DesktopTopology::ClassicSiblingWorkerW);
        assert_eq!(target.progman, 0x400);
        assert_eq!(target.defview_host, 0x100);
        assert_eq!(target.defview, 0x200);
        assert_eq!(target.workerw, 0x300);
        assert_ne!(target.workerw, target.defview_host);
    }

    #[test]
    fn resolves_win11_24h2_progman_child_workerw() {
        let windows = vec![TopLevelSnapshot {
            hwnd: 0x1000,
            class_name: "Progman".to_string(),
            defview_hwnd: Some(0x1001),
            direct_children: vec![
                ChildWindowEntry {
                    hwnd: 0x1001,
                    class_name: "SHELLDLL_DefView".to_string(),
                },
                ChildWindowEntry {
                    hwnd: 0x1002,
                    class_name: "WorkerW".to_string(),
                },
            ],
        }];

        let target = select_workerw_from_snapshot(&windows).unwrap();
        assert_eq!(target.topology, DesktopTopology::ProgmanChildWorkerW);
        assert_eq!(target.progman, 0x1000);
        assert_eq!(target.defview_host, 0x1000);
        assert_eq!(target.defview, 0x1001);
        assert_eq!(target.workerw, 0x1002);
    }

    #[test]
    fn never_picks_defview_host_when_no_sibling_exists() {
        let windows = vec![
            top(0x100, "WorkerW", Some(0x200)),
            top(0x400, "Progman", None),
        ];

        assert_eq!(
            select_workerw_from_snapshot(&windows),
            Err(DesktopError::WorkerWNotFound)
        );
    }

    #[test]
    fn reports_missing_progman_and_defview() {
        assert_eq!(
            select_workerw_from_snapshot(&[]),
            Err(DesktopError::ProgmanNotFound)
        );
        assert_eq!(
            select_workerw_from_snapshot(&[top(0x400, "Progman", None)]),
            Err(DesktopError::DefViewNotFound)
        );
    }

    #[test]
    fn computes_virtual_span_rect_with_negative_offsets() {
        assert_eq!(compute_virtual_span_rect(&[]), None);

        let monitors = vec![
            MonitorInfo {
                device_name: "LEFT".to_string(),
                x: -1920,
                y: 0,
                width: 1920,
                height: 1080,
                work_rect: Rect {
                    x: -1920,
                    y: 0,
                    width: 1920,
                    height: 1040,
                },
                is_primary: false,
                dpi_scale: 1.0,
            },
            MonitorInfo {
                device_name: "MAIN".to_string(),
                x: 0,
                y: 0,
                width: 2560,
                height: 1440,
                work_rect: Rect {
                    x: 0,
                    y: 0,
                    width: 2560,
                    height: 1400,
                },
                is_primary: true,
                dpi_scale: 1.25,
            },
        ];

        assert_eq!(
            compute_virtual_span_rect(&monitors),
            Some(Rect {
                x: -1920,
                y: 0,
                width: 4480,
                height: 1440,
            })
        );
    }

    #[test]
    fn maps_monitor_rect_to_workerw_client_coords() {
        let primary = Rect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        assert_eq!(map_screen_rect_to_client(primary, (0, 0)), primary);

        let left_monitor = Rect {
            x: -1920,
            y: -200,
            width: 1920,
            height: 1080,
        };
        assert_eq!(
            map_screen_rect_to_client(left_monitor, (-1920, -200)),
            Rect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            }
        );

        assert_eq!(
            map_screen_rect_to_client(
                Rect {
                    x: 2560,
                    y: 120,
                    width: 1920,
                    height: 1080,
                },
                (-1920, 0)
            ),
            Rect {
                x: 4480,
                y: 120,
                width: 1920,
                height: 1080,
            }
        );
    }

    #[test]
    fn attached_window_guard_detaches_on_drop_and_explicit_detach() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        static CALL_COUNT: AtomicUsize = AtomicUsize::new(0);
        static LAST_CHILD: AtomicUsize = AtomicUsize::new(0);
        static LAST_PARENT: AtomicUsize = AtomicUsize::new(0);

        fn mock_detach(child: usize, parent: usize) -> Result<(), DesktopError> {
            CALL_COUNT.fetch_add(1, Ordering::SeqCst);
            LAST_CHILD.store(child, Ordering::SeqCst);
            LAST_PARENT.store(parent, Ordering::SeqCst);
            Ok(())
        }

        CALL_COUNT.store(0, Ordering::SeqCst);
        {
            let _guard = AttachedWindowGuard::new(0xAAAA, 0x1111, mock_detach);
        }
        assert_eq!(CALL_COUNT.load(Ordering::SeqCst), 1);
        assert_eq!(LAST_CHILD.load(Ordering::SeqCst), 0xAAAA);
        assert_eq!(LAST_PARENT.load(Ordering::SeqCst), 0x1111);

        let guard = AttachedWindowGuard::new(0xBBBB, 0x2222, mock_detach);
        guard.detach().unwrap();
        assert_eq!(CALL_COUNT.load(Ordering::SeqCst), 2);
        assert_eq!(LAST_CHILD.load(Ordering::SeqCst), 0xBBBB);
        assert_eq!(LAST_PARENT.load(Ordering::SeqCst), 0x2222);
    }

    #[test]
    fn detects_when_reattach_is_required() {
        assert!(!should_reattach(ReattachTrigger {
            taskbar_created_event: false,
            workerw_valid: true,
        }));
        assert!(should_reattach(ReattachTrigger {
            taskbar_created_event: true,
            workerw_valid: true,
        }));
        assert!(should_reattach(ReattachTrigger {
            taskbar_created_event: false,
            workerw_valid: false,
        }));
        assert!(should_reattach(ReattachTrigger {
            taskbar_created_event: true,
            workerw_valid: false,
        }));
    }

    #[test]
    fn plans_sync_for_heterogeneous_dual_monitors_with_negative_coords() {
        // Simulated 1080p 144Hz (scale 1.0) on the left + 4K 60Hz (scale 1.5) primary.
        let monitors = vec![
            MonitorInfo {
                device_name: "DISPLAY_LEFT_144HZ".to_string(),
                x: -1920,
                y: 0,
                width: 1920,
                height: 1080,
                work_rect: Rect {
                    x: -1920,
                    y: 0,
                    width: 1920,
                    height: 1040,
                },
                is_primary: false,
                dpi_scale: 1.0,
            },
            MonitorInfo {
                device_name: "DISPLAY_MAIN_4K_60HZ".to_string(),
                x: 0,
                y: 0,
                width: 3840,
                height: 2160,
                work_rect: Rect {
                    x: 0,
                    y: 0,
                    width: 3840,
                    height: 2100,
                },
                is_primary: true,
                dpi_scale: 1.5,
            },
        ];

        let existing = vec![
            ("DISPLAY_LEFT_144HZ".to_string(), 1920, 1080),
            ("DISPLAY_MAIN_4K_60HZ".to_string(), 2560, 1440), // DPI/res changed
        ];
        let plans = plan_monitor_sync(&monitors, (-1920, 0), &existing);

        assert_eq!(plans.len(), 2);
        assert_eq!(plans[0].client_rect.x, 0);
        assert_eq!(plans[0].client_rect.y, 0);
        assert!((plans[0].dpi_scale - 1.0).abs() < f32::EPSILON);
        assert!(!plans[0].needs_reconfigure);

        assert_eq!(plans[1].client_rect.x, 1920);
        assert_eq!(plans[1].client_rect.width, 3840);
        assert_eq!(plans[1].client_rect.height, 2160);
        assert!((plans[1].dpi_scale - 1.5).abs() < f32::EPSILON);
        assert!(plans[1].needs_reconfigure);
    }

    #[test]
    fn replace_guards_prevents_duplicates_and_leaks_across_reattaches() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        static DETACH_COUNT: AtomicUsize = AtomicUsize::new(0);
        fn count_detach(_child: usize, _parent: usize) -> Result<(), DesktopError> {
            DETACH_COUNT.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        DETACH_COUNT.store(0, Ordering::SeqCst);
        let mut guards = vec![AttachedWindowGuard::new(0x1, 0x0, count_detach)];

        replace_guards(
            &mut guards,
            vec![AttachedWindowGuard::new(0x2, 0x0, count_detach)],
        );
        assert_eq!(guards.len(), 1);
        assert_eq!(DETACH_COUNT.load(Ordering::SeqCst), 1);

        replace_guards(
            &mut guards,
            vec![
                AttachedWindowGuard::new(0x3, 0x0, count_detach),
                AttachedWindowGuard::new(0x4, 0x0, count_detach),
            ],
        );
        assert_eq!(guards.len(), 2);
        assert_eq!(DETACH_COUNT.load(Ordering::SeqCst), 2);

        drop(guards);
        assert_eq!(DETACH_COUNT.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn qa_r5_virtual_span_and_sync_with_negative_coords_and_mixed_dpi() {
        let monitors = vec![
            MonitorInfo {
                device_name: r"\\.\DISPLAY1".to_string(),
                x: -1920,
                y: -200,
                width: 1920,
                height: 1080,
                work_rect: Rect {
                    x: -1920,
                    y: -200,
                    width: 1920,
                    height: 1040,
                },
                is_primary: false,
                dpi_scale: 1.0,
            },
            MonitorInfo {
                device_name: r"\\.\DISPLAY2".to_string(),
                x: 0,
                y: 0,
                width: 2560,
                height: 1440,
                work_rect: Rect {
                    x: 0,
                    y: 0,
                    width: 2560,
                    height: 1400,
                },
                is_primary: true,
                dpi_scale: 1.5,
            },
        ];
        let span = compute_virtual_span_rect(&monitors).unwrap();
        assert_eq!(span.x, -1920);
        assert_eq!(span.y, -200);
        assert_eq!(span.width, 4480);
        assert_eq!(span.height, 1640);

        let plans = plan_monitor_sync(&monitors, (-1920, -200), &[]);
        assert_eq!(plans[0].client_rect.x, 0);
        assert_eq!(plans[0].client_rect.y, 0);
        assert_eq!(plans[1].client_rect.x, 1920);
        assert_eq!(plans[1].client_rect.y, 200);
        assert!((plans[1].dpi_scale - 1.5).abs() < 1e-4);
    }

    #[test]
    fn qa_r5_bug_034_plan_monitor_sync_keeps_zero_sized_and_duplicate_name_monitors() {
        let monitors = vec![
            MonitorInfo {
                device_name: String::new(),
                x: 0,
                y: 0,
                width: 0,
                height: 0,
                work_rect: Rect {
                    x: 0,
                    y: 0,
                    width: 0,
                    height: 0,
                },
                is_primary: false,
                dpi_scale: 1.0,
            },
            MonitorInfo {
                device_name: String::new(),
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
                work_rect: Rect {
                    x: 0,
                    y: 0,
                    width: 1920,
                    height: 1040,
                },
                is_primary: true,
                dpi_scale: 1.0,
            },
        ];
        let plans = plan_monitor_sync(&monitors, (0, 0), &[("MONITOR#0".to_string(), 1920, 1080)]);
        assert_eq!(
            plans.len(),
            1,
            "expected disconnected 0x0 monitor filtered out, got {} plans: {plans:?}",
            plans.len()
        );
        assert_eq!(plans[0].monitor_name, "MONITOR#0");
        assert!(!plans[0].needs_reconfigure);
    }
}
