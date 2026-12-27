//! Pure DPI-aware geometry math for Desktop Drawer edge handle and scrollable icon grid.

use vela_core::config::DrawerEdge;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GridLayout {
    pub columns: usize,
    pub tile_w: i32,
    pub tile_h: i32,
    pub pad_x: i32,
    pub content_top: i32,
    pub viewport_h: i32,
    pub content_h: i32,
    pub max_scroll: i32,
}

/// Scales a logical pixel size at 96 DPI to `dpi` with a minimum of 1px.
pub fn scale_px(logical: i32, dpi: u32) -> i32 {
    let d = dpi.max(96) as i64;
    ((logical as i64 * d + 48) / 96).max(1) as i32
}

/// Returns `true` only when the edge handle should be visible on the given monitor.
pub fn should_show_edge_handle(
    drawer_enabled: bool,
    show_edge_handle: bool,
    fullscreen_active: bool,
    monitor_maximized: bool,
) -> bool {
    drawer_enabled && show_edge_handle && !fullscreen_active && !monitor_maximized
}

/// Computes the thin edge-handle strip centered along `edge` strictly inside `work`.
pub fn compute_edge_handle_rect(work: WorkRect, edge: DrawerEdge, dpi: u32) -> WorkRect {
    let thick = scale_px(7, dpi).min(work.width.min(work.height).max(1));
    let span = scale_px(136, dpi);
    match edge {
        DrawerEdge::Left => {
            let h = span.min(work.height.max(1));
            WorkRect {
                x: work.x,
                y: work.y + (work.height - h) / 2,
                width: thick,
                height: h,
            }
        }
        DrawerEdge::Right => {
            let h = span.min(work.height.max(1));
            WorkRect {
                x: work.x + work.width - thick,
                y: work.y + (work.height - h) / 2,
                width: thick,
                height: h,
            }
        }
        DrawerEdge::Top => {
            let w = span.min(work.width.max(1));
            WorkRect {
                x: work.x + (work.width - w) / 2,
                y: work.y,
                width: w,
                height: thick,
            }
        }
        DrawerEdge::Bottom => {
            let w = span.min(work.width.max(1));
            WorkRect {
                x: work.x + (work.width - w) / 2,
                y: work.y + work.height - thick,
                width: w,
                height: thick,
            }
        }
    }
}

/// Computes the Desktop Drawer popup window bounds adjacent to `edge` inside `work`.
pub fn compute_drawer_window_rect(work: WorkRect, edge: DrawerEdge, dpi: u32) -> WorkRect {
    let margin = scale_px(12, dpi);
    let max_w = (work.width - margin * 2).max(scale_px(240, dpi).min(work.width.max(1)));
    let max_h = (work.height - margin * 2).max(scale_px(240, dpi).min(work.height.max(1)));
    let w = scale_px(620, dpi).min(max_w);
    let h = scale_px(500, dpi).min(max_h);
    let (x, y) = match edge {
        DrawerEdge::Left => (work.x + margin, work.y + (work.height - h) / 2),
        DrawerEdge::Right => (
            work.x + work.width - w - margin,
            work.y + (work.height - h) / 2,
        ),
        DrawerEdge::Top => (work.x + (work.width - w) / 2, work.y + margin),
        DrawerEdge::Bottom => (
            work.x + (work.width - w) / 2,
            work.y + work.height - h - margin,
        ),
    };
    WorkRect {
        x,
        y,
        width: w,
        height: h,
    }
}

/// Computes responsive multi-column icon grid metrics and max vertical scroll offset.
pub fn compute_grid_layout(
    window_w: i32,
    window_h: i32,
    item_count: usize,
    dpi: u32,
) -> GridLayout {
    let pad_x = scale_px(16, dpi);
    let content_top = scale_px(58, dpi);
    let pad_bottom = scale_px(14, dpi);
    let tile_w = scale_px(96, dpi);
    let tile_h = scale_px(92, dpi);
    let usable_w = (window_w - pad_x * 2).max(tile_w);
    let columns = (usable_w / tile_w).max(1) as usize;
    let grid_w = columns as i32 * tile_w;
    let centered_pad_x = ((window_w - grid_w) / 2).max(pad_x / 2);
    let rows = if item_count == 0 {
        0
    } else {
        item_count.div_ceil(columns)
    };
    let viewport_h = (window_h - content_top - pad_bottom).max(0);
    let content_h = (rows as i32).saturating_mul(tile_h);
    let max_scroll = (content_h - viewport_h).max(0);
    GridLayout {
        columns,
        tile_w,
        tile_h,
        pad_x: centered_pad_x,
        content_top,
        viewport_h,
        content_h,
        max_scroll,
    }
}

/// Clamps scroll offset cleanly to `0..=max_scroll`.
pub fn clamp_scroll(scroll_y: i32, max_scroll: i32) -> i32 {
    scroll_y.clamp(0, max_scroll.max(0))
}

/// Returns the client-space rectangle for tile `index` at `scroll_y`.
pub fn item_rect(layout: &GridLayout, index: usize, scroll_y: i32) -> WorkRect {
    let col = (index % layout.columns.max(1)) as i32;
    let row = (index / layout.columns.max(1)) as i32;
    WorkRect {
        x: layout.pad_x + col * layout.tile_w,
        y: layout.content_top + row * layout.tile_h - scroll_y,
        width: layout.tile_w,
        height: layout.tile_h,
    }
}

/// Maps a client-space cursor position `(x, y)` to a filtered item index, if inside a tile.
pub fn hit_test_grid(
    layout: &GridLayout,
    item_count: usize,
    scroll_y: i32,
    x: i32,
    y: i32,
) -> Option<usize> {
    if item_count == 0 || y < layout.content_top || y >= layout.content_top + layout.viewport_h {
        return None;
    }
    let rel_x = x - layout.pad_x;
    let rel_y = y - layout.content_top + scroll_y;
    if rel_x < 0 || rel_y < 0 {
        return None;
    }
    let col = (rel_x / layout.tile_w.max(1)) as usize;
    let row = (rel_y / layout.tile_h.max(1)) as usize;
    if col >= layout.columns {
        return None;
    }
    let idx = row.saturating_mul(layout.columns).saturating_add(col);
    (idx < item_count).then_some(idx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_handle_hides_on_fullscreen_or_maximized_monitor() {
        assert!(should_show_edge_handle(true, true, false, false));
        assert!(!should_show_edge_handle(false, true, false, false));
        assert!(!should_show_edge_handle(true, false, false, false));
        assert!(!should_show_edge_handle(true, true, true, false));
        assert!(!should_show_edge_handle(true, true, false, true));
    }

    #[test]
    fn edge_and_drawer_rects_stay_inside_work_area_across_dpi() {
        let work = WorkRect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1040,
        };
        for dpi in [96u32, 120, 144] {
            for edge in DrawerEdge::ALL {
                let hr = compute_edge_handle_rect(work, edge, dpi);
                assert!(hr.x >= work.x && hr.y >= work.y);
                assert!(hr.x + hr.width <= work.x + work.width);
                assert!(hr.y + hr.height <= work.y + work.height);

                let dr = compute_drawer_window_rect(work, edge, dpi);
                assert!(dr.x >= work.x && dr.y >= work.y);
                assert!(dr.x + dr.width <= work.x + work.width);
                assert!(dr.y + dr.height <= work.y + work.height);
            }
        }
        assert!(scale_px(100, 120) == 125);
        assert!(scale_px(100, 144) == 150);
    }

    #[test]
    fn grid_layout_scroll_clamp_and_hit_test() {
        let layout = compute_grid_layout(620, 500, 54, 96);
        assert_eq!(layout.columns, 6);
        assert!(layout.max_scroll > 0);
        assert_eq!(clamp_scroll(-20, layout.max_scroll), 0);
        assert_eq!(clamp_scroll(99999, layout.max_scroll), layout.max_scroll);

        let r0 = item_rect(&layout, 0, 0);
        assert_eq!(hit_test_grid(&layout, 54, 0, r0.x + 10, r0.y + 10), Some(0));
        // Header area above content_top must never hit-test an item.
        assert_eq!(hit_test_grid(&layout, 54, 0, r0.x + 10, 10), None);
        // After scrolling down by one row, row 1 moves into the first visible slot.
        assert_eq!(
            hit_test_grid(&layout, 54, layout.tile_h, r0.x + 10, r0.y + 10),
            Some(layout.columns)
        );
        // Out-of-bounds empty slot returns None.
        assert_eq!(
            hit_test_grid(&layout, 2, 0, r0.x + layout.tile_w * 3 + 5, r0.y + 5),
            None
        );
    }

    #[test]
    fn round4_scroll_clamp_after_filter_shrink_and_empty_hit_test_across_dpi() {
        for dpi in [96u32, 120, 144] {
            let full = compute_grid_layout(scale_px(620, dpi), scale_px(500, dpi), 54, dpi);
            let scrolled = clamp_scroll(full.max_scroll, full.max_scroll);
            assert!(scrolled > 0);
            let narrowed = compute_grid_layout(scale_px(620, dpi), scale_px(500, dpi), 2, dpi);
            assert_eq!(narrowed.max_scroll, 0);
            assert_eq!(clamp_scroll(scrolled, narrowed.max_scroll), 0);
            let empty = compute_grid_layout(scale_px(620, dpi), scale_px(500, dpi), 0, dpi);
            assert_eq!(
                hit_test_grid(&empty, 0, 0, empty.pad_x + 5, empty.content_top + 5),
                None
            );
        }
    }
}
