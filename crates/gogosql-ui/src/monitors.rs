//! Keeps a saved window placement on a screen that is still there: a window remembered on a
//! monitor since unplugged would otherwise open where nobody can see or drag it.

use gogosql_abstractions::WindowPlacement;

/// A monitor's area in desktop coordinates (physical pixels), as `(x, y, width, height)`.
pub type MonitorRect = (i32, i32, i32, i32);

/// How much of the window's top strip (where its title bar is) must be on a monitor for the
/// user to be able to grab it.
const GRAB_WIDTH: i32 = 120;
const GRAB_HEIGHT: i32 = 32;

/// The placement to open with on these monitors: unchanged when its title bar is reachable,
/// otherwise without a position (the window is centred) and no larger than the biggest monitor.
/// With no monitor list (a platform that does not say), the placement is kept as it was.
pub fn clamp_to_monitors(
    mut placement: WindowPlacement,
    monitors: &[MonitorRect],
) -> (WindowPlacement, bool) {
    if monitors.is_empty() {
        return (placement, true);
    }
    let reachable = monitors.iter().any(|&(mx, my, mw, mh)| {
        let left = placement.x.max(mx);
        let right = (placement.x.saturating_add(placement.width as i32)).min(mx.saturating_add(mw));
        let top = placement.y.max(my);
        let bottom = placement
            .y
            .saturating_add(GRAB_HEIGHT)
            .min(my.saturating_add(mh));
        right - left >= GRAB_WIDTH && bottom - top >= GRAB_HEIGHT.min(mh)
    });
    if reachable {
        return (placement, true);
    }
    let (max_w, max_h) = monitors
        .iter()
        .fold((0, 0), |(w, h), &(_, _, mw, mh)| (w.max(mw), h.max(mh)));
    placement.width = placement.width.min(max_w as f32);
    placement.height = placement.height.min(max_h as f32);
    (placement, false)
}

/// The monitors of the desktop, where the platform says.
#[cfg(windows)]
pub fn monitors() -> Vec<MonitorRect> {
    use windows_sys::Win32::Foundation::{LPARAM, RECT};
    use windows_sys::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR};

    unsafe extern "system" fn collect(
        _monitor: HMONITOR,
        _dc: HDC,
        rect: *mut RECT,
        data: LPARAM,
    ) -> windows_sys::core::BOOL {
        // SAFETY: `data` is the `Vec` passed below, alive for the whole enumeration, and `rect`
        // is the monitor's rectangle, valid for the duration of the callback.
        unsafe {
            let out = &mut *(data as *mut Vec<MonitorRect>);
            if let Some(r) = rect.as_ref() {
                out.push((r.left, r.top, r.right - r.left, r.bottom - r.top));
            }
        }
        1
    }

    let mut out: Vec<MonitorRect> = Vec::new();
    // SAFETY: a null DC and clip rectangle enumerate every monitor; the callback only writes into
    // `out`, which outlives the call.
    unsafe {
        EnumDisplayMonitors(
            std::ptr::null_mut(),
            std::ptr::null(),
            Some(collect),
            &mut out as *mut Vec<MonitorRect> as LPARAM,
        );
    }
    out
}

/// The monitors of the desktop, where the platform says. Elsewhere (Wayland places windows
/// itself) nothing is known and the placement is kept.
#[cfg(not(windows))]
pub fn monitors() -> Vec<MonitorRect> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: i32, y: i32) -> WindowPlacement {
        WindowPlacement {
            x,
            y,
            width: 1280.0,
            height: 800.0,
            is_maximized: false,
        }
    }

    #[test]
    fn a_window_on_a_monitor_stays_where_it_was() {
        let monitors = [(0, 0, 1920, 1080), (-1920, 0, 1920, 1080)];
        assert_eq!(
            clamp_to_monitors(at(-1800, 64), &monitors),
            (at(-1800, 64), true)
        );
        assert!(clamp_to_monitors(at(1700, 1000), &monitors).1);
    }

    #[test]
    fn a_window_on_a_gone_monitor_is_centred_and_fits() {
        let monitors = [(0, 0, 1280, 720)];
        let (placement, keep_position) = clamp_to_monitors(at(-1800, 64), &monitors);
        assert!(!keep_position);
        assert_eq!((placement.width, placement.height), (1280.0, 720.0));
        // Only the bottom of the window showing is not enough: the title bar is out of reach.
        assert!(!clamp_to_monitors(at(100, -700), &monitors).1);
    }

    #[test]
    fn no_monitor_list_keeps_the_placement() {
        assert_eq!(clamp_to_monitors(at(-5000, 0), &[]), (at(-5000, 0), true));
    }
}
