//! Motion: the one place that owns the interface's animations — their durations, their easing
//! and the "Reduce motion" switch. Every animated call site goes through these helpers; none
//! keeps its own timer or easing curve.
//!
//! Cost model (speed first): animations only run on a state change (a dialog opening, a toast
//! arriving, the pointer entering a row). The value helpers sit on egui's own animation manager
//! (`animate_bool_with_time_and_easing`, `animate_value_with_time`): one small map lookup per call,
//! no allocation, and egui asks for a repaint only while a value is still moving. The timestamp
//! helper ([`since`]) asks for a repaint only until its curve ends. An idle window therefore
//! requests no frame at all.
//!
//! "Reduce motion" is stored as the egui style's `animation_time` being zero, so egui's own
//! widgets (collapsing headers, scrolling) honour it too and there is no second flag to keep in
//! step: [`set_reduced`] writes it, [`reduced`] reads it, every duration then becomes zero.

use egui::{Color32, Context, Id};

/// egui's own default for its widgets when motion is not reduced.
const EGUI_DEFAULT: f32 = 1.0 / 12.0;

/// The duration tokens. Short and ease-out: motion confirms a change, it never makes the user
/// wait for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Speed {
    /// Hover and selection fills (100 ms).
    Quick,
    /// Reveals: accordion bodies, the main area on a session switch (150 ms).
    Standard,
    /// Dialogs and toasts entering or leaving (180 ms).
    Gentle,
}

impl Speed {
    /// The token's duration in seconds, before "Reduce motion" applies.
    pub const fn seconds(self) -> f32 {
        match self {
            Self::Quick => 0.10,
            Self::Standard => 0.15,
            Self::Gentle => 0.18,
        }
    }
}

/// Whether "Reduce motion" is on for this context.
pub fn reduced(ctx: &Context) -> bool {
    ctx.global_style().animation_time <= 0.0
}

/// Turns "Reduce motion" on or off for both themes (called by the preferences when they apply,
/// and again after the styles are rebuilt).
pub fn set_reduced(ctx: &Context, on: bool) {
    let time = if on { 0.0 } else { EGUI_DEFAULT };
    ctx.all_styles_mut(|s| s.animation_time = time);
}

/// The duration of `speed` in this context: zero with "Reduce motion".
pub fn duration(ctx: &Context, speed: Speed) -> f32 {
    if reduced(ctx) { 0.0 } else { speed.seconds() }
}

/// Cubic ease-out over `t` in 0..=1 (clamped): fast start, soft landing.
pub fn ease_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

/// 0..=1 easing towards `on` (1) or off (0) for the state keyed by `id`.
pub fn toggle(ctx: &Context, id: Id, on: bool, speed: Speed) -> f32 {
    ctx.animate_bool_with_time_and_easing(id, on, duration(ctx, speed), ease_out)
}

/// A value easing towards `target` (heights, offsets).
pub fn value(ctx: &Context, id: Id, target: f32, speed: Speed) -> f32 {
    ctx.animate_value_with_time(id, target, duration(ctx, speed))
}

/// Eased progress 0..=1 of something that started at `started_at` (seconds of input time).
/// Asks for the next frame only while the curve is still running.
pub fn since(ctx: &Context, now: f64, started_at: f64, speed: Speed) -> f32 {
    let seconds = duration(ctx, speed) as f64;
    if seconds <= 0.0 {
        return 1.0;
    }
    let t = ((now - started_at) / seconds).clamp(0.0, 1.0) as f32;
    if t < 1.0 {
        ctx.request_repaint();
    }
    ease_out(t)
}

/// A fill fading between `rest` and `active` as `active_now` changes (hover, selection).
/// The first time an id is seen it takes its state at once, so lists do not flash in.
pub fn fill(ctx: &Context, id: Id, active_now: bool, rest: Color32, active: Color32) -> Color32 {
    let t = toggle(ctx, id.with("motion_fill"), active_now, Speed::Quick);
    if t <= 0.0 {
        rest
    } else if t >= 1.0 {
        active
    } else {
        lerp(rest, active, t)
    }
}

/// Linear blend of two colours, premultiplied channels; `t` is clamped.
pub fn lerp(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_premultiplied(
        mix(a.r(), b.r()),
        mix(a.g(), b.g()),
        mix(a.b(), b.b()),
        mix(a.a(), b.a()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reduce_motion_makes_every_duration_zero() {
        let ctx = Context::default();
        assert!(!reduced(&ctx));
        assert!(duration(&ctx, Speed::Gentle) > 0.0);
        set_reduced(&ctx, true);
        assert!(reduced(&ctx));
        for s in [Speed::Quick, Speed::Standard, Speed::Gentle] {
            assert_eq!(duration(&ctx, s), 0.0);
        }
        assert_eq!(since(&ctx, 0.0, 0.0, Speed::Gentle), 1.0);
        set_reduced(&ctx, false);
        assert!(!reduced(&ctx));
    }

    #[test]
    fn tokens_are_short() {
        for s in [Speed::Quick, Speed::Standard, Speed::Gentle] {
            assert!((0.1..=0.18).contains(&s.seconds()));
        }
    }

    #[test]
    fn easing_stays_in_bounds_and_rises() {
        assert_eq!(ease_out(-1.0), 0.0);
        assert_eq!(ease_out(0.0), 0.0);
        assert_eq!(ease_out(1.0), 1.0);
        assert_eq!(ease_out(2.0), 1.0);
        let mut last = 0.0;
        for i in 1..=100 {
            let v = ease_out(i as f32 / 100.0);
            assert!((0.0..=1.0).contains(&v) && v >= last);
            last = v;
        }
        // Ease-out: past half-way at a third of the time.
        assert!(ease_out(1.0 / 3.0) > 0.5);
    }

    #[test]
    fn since_runs_then_settles() {
        let ctx = Context::default();
        assert!(since(&ctx, 0.05, 0.0, Speed::Gentle) < 1.0);
        assert_eq!(since(&ctx, 1.0, 0.0, Speed::Gentle), 1.0);
    }

    #[test]
    fn lerp_ends() {
        let (a, b) = (Color32::BLACK, Color32::WHITE);
        assert_eq!(lerp(a, b, 0.0), a);
        assert_eq!(lerp(a, b, 1.0), b);
        assert_eq!(lerp(a, b, 5.0), b);
    }
}
