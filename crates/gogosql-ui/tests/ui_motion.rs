//! Headless UI test of the interface's motion: an overlay dialog animates in for a handful of
//! frames and then settles, after which an idle frame asks for no repaint; with "Reduce motion"
//! it appears at once.

use egui_kittest::Harness;
use gogosql_ui::overlays::OverlayStack;
use gogosql_ui::overlays::confirmation::Confirmation;
use gogosql_ui::state::AppState;

mod common;

struct Screen {
    app: Option<AppState>,
    stack: OverlayStack,
    dir: tempfile::TempDir,
    reduce: bool,
    open: bool,
}

fn harness(reduce: bool) -> Harness<'static, Screen> {
    let screen = Screen {
        app: None,
        stack: OverlayStack::default(),
        dir: tempfile::tempdir().unwrap(),
        reduce,
        open: false,
    };
    Harness::builder()
        .with_size([900.0, 640.0])
        .with_step_dt(1.0 / 60.0)
        .with_max_steps(60)
        .build_ui_state(
            |ui, s: &mut Screen| {
                if !common::ready(ui) {
                    return;
                }
                gogosql_ui::motion::set_reduced(ui.ctx(), s.reduce);
                let app = s.app.get_or_insert_with(|| {
                    let paths = gogosql_core::AppPaths::with_user_data_dir(s.dir.path());
                    let stores =
                        gogosql_ui::stores::Stores::open(&paths, gogosql_providers::registry());
                    AppState::new(ui.ctx().clone(), paths, stores)
                });
                if s.open && s.stack.is_empty() {
                    let now = ui.input(|i| i.time);
                    let c = Confirmation::new("Title", "Message", "OK", Vec::new());
                    s.stack.push(Box::new(c), now);
                } else if !s.open && !s.stack.is_empty() {
                    s.stack.pop();
                }
                let area = ui.ctx().content_rect();
                s.stack.show(ui.ctx(), area, app);
                let _ = app.take_commands();
            },
            screen,
        )
}

/// Frames until no repaint is wanted after `change`.
fn frames_after(h: &mut Harness<'_, Screen>, change: impl FnOnce(&mut Screen)) -> u64 {
    change(h.state_mut());
    h.run()
}

fn idle_frame_requests_nothing(h: &mut Harness<'_, Screen>) {
    h.step();
    assert!(
        !h.ctx.has_requested_repaint(),
        "an idle window must not ask for frames"
    );
}

#[test]
fn overlay_animates_then_settles() {
    let mut h = harness(false);
    h.run();
    idle_frame_requests_nothing(&mut h);
    let opening = frames_after(&mut h, |s| s.open = true);
    // 180 ms at the harness's 60 frames per second (about 11 frames), then idle.
    assert!(
        opening >= 8,
        "the dialog should fade in, took {opening} frames"
    );
    idle_frame_requests_nothing(&mut h);
    let closing = frames_after(&mut h, |s| s.open = false);
    assert!(
        closing >= 8,
        "the backdrop should fade out, took {closing} frames"
    );
    idle_frame_requests_nothing(&mut h);
}

#[test]
fn reduce_motion_is_instant() {
    let mut h = harness(true);
    h.run();
    let opening = frames_after(&mut h, |s| s.open = true);
    assert!(opening <= 3, "no animation expected, took {opening} frames");
    idle_frame_requests_nothing(&mut h);
    let closing = frames_after(&mut h, |s| s.open = false);
    assert!(closing <= 3, "no animation expected, took {closing} frames");
    idle_frame_requests_nothing(&mut h);
}
