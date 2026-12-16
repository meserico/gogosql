# egui_dock 0.23.0, patched for GoGoSql

This is egui_dock 0.23.0 from crates.io (MIT, see `LICENSE`), used through `[patch.crates-io]`
in the workspace `Cargo.toml`. Upstream gives its separators (splitters) role `Splitter` but no
accessible name, so screen readers announce an unnamed control. Every change is marked
`GoGoSql patch` in the source; every other file is unchanged.

## What changed

`src/dock_state/translations.rs`
- `AccessibilityTranslations` gains `splitter: String` (English default "Resize panes"), so the
  application can localize it like the other dock labels.

`src/widgets/dock_area/show/separator.rs`
- Separators and separator junctions use `WidgetInfo::labeled(Role::Splitter, true, label)`
  with that translation instead of `WidgetInfo::new(Role::Splitter)`.

It also adds minimized tabs and a menu-started move, which upstream does not offer (a drag
starts only from a held pointer, and there is no public API to start one):

`src/dock_state/mod.rs`
- `DockState` keeps `minimized: Vec<MinimizedTab<Tab>>` (the tab, its `origin` path, its
  `DockEdge` and its `extent`), serialized with the layout (`serde(default)`, so older layouts
  read) and carried by `filter_map_tabs`/`map_tabs`; `minimized()` and `minimized_mut()` reach it.
- `start_tab_move(path)`, `tab_move()`, `end_tab_move()`: a tab moving without a held button.

`src/widgets/tab_viewer.rs`
- `TabViewer::is_minimizable` (default `false`) and `TabViewer::on_minimize`.

`src/widgets/dock_area/show/leaf.rs`
- A minimizable tab's title button draws a minimize bar, is named and explained with
  `AccessibilityTranslations::minimize_button` (new, English "Minimize") and calls
  `on_minimize`; the context menu's Close is unchanged.
- A tab bar whose tabs do not fit has an arrow at each end that scrolls them, named with
  `AccessibilityTranslations::scroll_tabs_left` and `scroll_tabs_right` (new), and a tab that
  becomes active is scrolled into view.
- The tab under `tab_move()` is drawn as dragged, following the pointer.

`src/style.rs` and `src/widgets/dock_area/show/leaf.rs`
- `TabStyle::active_top_line` (default `Stroke::NONE`): a line painted along the top edge of
  every active tab, the design system's 2 px accent line.

`src/widgets/dock_area/show/mod.rs`
- While `tab_move()` is set the tab is the drag source every frame; a primary press drops it
  on the target under the pointer, Escape (or the tab vanishing) cancels.

`Cargo.toml`: unchanged (its `readme` key now points at this file).
