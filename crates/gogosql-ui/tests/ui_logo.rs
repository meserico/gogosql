//! The application icon is uploaded once and painted at the requested size in the brand spots
//! (title bar, welcome page, About dialog).

use egui_kittest::Harness;

#[test]
fn logo_texture_is_shared_and_sized() {
    let mut size = egui::Vec2::ZERO;
    let mut ids = Vec::new();
    let mut h = Harness::new_ui(|ui| {
        ids.push(
            gogosql_ui::icon_texture(ui.ctx())
                .expect("the icon decodes")
                .id(),
        );
        let before = ui.cursor().min;
        gogosql_ui::show_logo(ui, 96.0);
        size = egui::vec2(96.0, ui.cursor().min.y - before.y);
    });
    h.run();
    drop(h);
    assert!(
        ids.windows(2).all(|w| w[0] == w[1]),
        "one texture for every frame"
    );
    assert!(size.y >= 96.0, "the logo takes its square");
}
