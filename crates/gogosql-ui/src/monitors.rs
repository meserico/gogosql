//! Keeps a saved window placement on a screen that is still there: a window remembered on a
//! monitor since unplugged would otherwise open where nobody can see or drag it.

use gogosql_abstractions::WindowPlacement;

/// A monitor's area in desktop coordinates, as `(x, y, width, height)`, in logical points: the
/// unit the window placement is recorded in (egui points) and restored with (a logical
/// position), so a scaled monitor is compared in the same unit as the window.
pub type MonitorRect = (i32, i32, i32, i32);

/// A monitor's rectangle in physical pixels converted to logical points at its scale factor
/// (`1.5` at 150 %).
pub fn to_points(physical: MonitorRect, scale: f32) -> MonitorRect {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let p = |v: i32| (v as f32 / scale).round() as i32;
    (p(physical.0), p(physical.1), p(physical.2), p(physical.3))
}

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
    use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

    unsafe extern "system" fn collect(
        monitor: HMONITOR,
        _dc: HDC,
        rect: *mut RECT,
        data: LPARAM,
    ) -> windows_sys::core::BOOL {
        // SAFETY: `data` is the `Vec` passed below, alive for the whole enumeration, and `rect`
        // is the monitor's rectangle, valid for the duration of the callback; `monitor` is the
        // handle the enumeration hands over, valid for the same time.
        unsafe {
            let out = &mut *(data as *mut Vec<MonitorRect>);
            if let Some(r) = rect.as_ref() {
                let (mut dpi_x, mut dpi_y) = (96u32, 96u32);
                if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) != 0 {
                    dpi_x = 96;
                }
                out.push(to_points(
                    (r.left, r.top, r.right - r.left, r.bottom - r.top),
                    dpi_x as f32 / 96.0,
                ));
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
    fn a_scaled_monitor_is_compared_in_points() {
        // A 1920 px monitor left of the primary, at 150 %: -1280..0 in points. A window saved
        // at x = -2600 pt is off it, although in pixels (-1920..0) it would look reachable.
        let left = to_points((-1920, 0, 1920, 1080), 1.5);
        assert_eq!(left, (-1280, 0, 1280, 720));
        assert!(clamp_to_monitors(at(-2600, 64), &[(-1920, 0, 1920, 1080)]).1);
        assert!(!clamp_to_monitors(at(-2600, 64), &[(0, 0, 1920, 1080), left]).1);
        assert!(clamp_to_monitors(at(-1200, 64), &[left]).1);
        assert_eq!(to_points((10, 20, 30, 40), 0.0), (10, 20, 30, 40));
    }

    #[test]
    fn no_monitor_list_keeps_the_placement() {
        assert_eq!(clamp_to_monitors(at(-5000, 0), &[]), (at(-5000, 0), true));
    }
}
