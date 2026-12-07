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

`Cargo.toml`: unchanged (its `readme` key now points at this file).
