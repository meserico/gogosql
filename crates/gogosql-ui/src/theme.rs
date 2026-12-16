//! The design system's tokens and the egui style built from them: the one place colours, sizes,
//! radii and type sizes live.
//!
//! The interface paints only with **role** tokens (`bg`, `surface`, `ink`, `accent`, `run`…),
//! each with a value per theme, never with a hue: change a value here and the whole interface
//! follows. Three rules come with the palette:
//! - one filled colour per view: the `run` fill of the Run button; every other hue is text, an
//!   icon, a 2–3 px band or a badge on its `*_soft` fill;
//! - text in `ink`, `ink_muted` and `ink_faint` reaches 4.5:1 on every surface in both themes,
//!   control borders and the focus ring 3:1 (checked by the tests at the bottom);
//! - a connection's own colour appears only as a [`STROKE_ENV`] band, never as a fill.
//!
//! Dark is the default theme; light is its faithful translation, not an inversion.

use egui::epaint::{Shadow, Stroke};
use egui::{Color32, CornerRadius, FontFamily, Margin, Style, TextStyle, Theme, Vec2, Visuals};

/// One theme's colours, by role.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    pub dark: bool,
    // Surfaces, from the window down to the work area.
    /// The window: title bar, document tab strip, the area behind the panels.
    pub bg: Color32,
    /// Panels and bars: explorer, properties, toolbar, status bar.
    pub surface: Color32,
    /// What sits above a panel: secondary buttons, menus, popups, dialogs, cards.
    pub surface_raised: Color32,
    /// The work area: SQL editor, result grid, text fields.
    pub surface_sunken: Color32,
    /// Hover of tree rows, menu items, ghost buttons and inactive tabs.
    pub surface_hover: Color32,
    /// A selected item without keyboard focus.
    pub surface_active: Color32,
    /// 1 px separators: decorative, never the only carrier of meaning.
    pub border: Color32,
    /// Borders of controls (fields, check boxes, combo boxes): 3:1 on every surface.
    pub border_strong: Color32,
    // Text.
    pub ink: Color32,
    /// Labels, panel headers, metadata, column types.
    pub ink_muted: Color32,
    /// Line numbers, placeholders, NULL, shortcuts.
    pub ink_faint: Color32,
    /// Disabled text and icons: exempt from the contrast minimum, so it never carries information.
    pub ink_disabled: Color32,
    // Interaction.
    /// Links, the active tab's line, focused fields, checked boxes.
    pub accent: Color32,
    /// The faint fill under accent elements: an active filter chip, the palette's current row.
    pub accent_soft: Color32,
    /// The keyboard focus ring.
    pub focus_ring: Color32,
    /// Glyphs on an `accent` fill (a chosen radio button, a chosen segment).
    pub on_accent: Color32,
    /// Selected text in the editor and in fields (translucent).
    pub selection: Color32,
    /// Selected rows and cells of the grid (translucent).
    pub selection_row: Color32,
    // Execution: the one filled colour of a view.
    pub run: Color32,
    pub run_hover: Color32,
    /// Text and icon on `run`: dark in both themes (white on orange reads 2.8:1).
    pub on_run: Color32,
    /// The running badge's halo and the fill of edited, unsaved cells.
    pub run_soft: Color32,
    // Brand.
    /// Violet text and icons: the outlined Explain plan button, highlighted keywords.
    pub brand_ink: Color32,
    /// The filled confirm button of a dialog (Connect, Save, Apply).
    pub brand_fill: Color32,
    pub on_brand: Color32,
    // States, each with its soft fill for badges and notices.
    pub success: Color32,
    pub success_soft: Color32,
    pub warning: Color32,
    pub warning_soft: Color32,
    pub danger: Color32,
    pub danger_soft: Color32,
    pub info: Color32,
    pub info_soft: Color32,
    // SQL syntax.
    pub syn_keyword: Color32,
    pub syn_function: Color32,
    pub syn_string: Color32,
    pub syn_number: Color32,
    pub syn_param: Color32,
    pub syn_type: Color32,
    pub syn_identifier: Color32,
    pub syn_operator: Color32,
    pub syn_comment: Color32,
    /// The cursor line's background in the editor (translucent).
    pub syn_current_line: Color32,
    // Result grid.
    pub grid_header: Color32,
    /// The line under a grid header, which parts it from the rows.
    pub grid_header_line: Color32,
    /// Alternate rows: almost invisible (translucent).
    pub grid_row_alt: Color32,
    // Elevation.
    /// The scrim behind a modal dialog (translucent).
    pub overlay: Color32,
    /// The shadow colour of menus, open combo boxes, tooltips and completion lists.
    pub shadow_popup: Color32,
    /// The shadow colour of dialogs and the command palette.
    pub shadow_dialog: Color32,
    /// The shadow around the frameless main window where the platform draws none (translucent).
    pub window_shadow: Color32,
    // Data visualisation.
    /// Categorical series of charts and conditional-format rules.
    pub chart: [Color32; 8],
    /// Severe, high and moderate row-estimate errors in plans.
    pub estimate_error: [Color32; 3],
    /// The faint start of a numeric data bar (translucent).
    pub data_bar_low: Color32,
    /// Sticky notes on ER diagrams: fill, border, text.
    pub note_fill: Color32,
    pub note_stroke: Color32,
    pub note_text: Color32,
}

pub const fn hex(rgb: u32) -> Color32 {
    Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

/// A translucent colour written `#AARRGGBB`.
pub const fn hexa(argb: u32) -> Color32 {
    // `from_rgba_unmultiplied` is not const, so premultiply by hand: egui stores premultiplied alpha.
    let a = (argb >> 24) & 0xFF;
    Color32::from_rgba_premultiplied(
        (((argb >> 16) & 0xFF) * a / 255) as u8,
        (((argb >> 8) & 0xFF) * a / 255) as u8,
        ((argb & 0xFF) * a / 255) as u8,
        a as u8,
    )
}

/// The export / print palette: the colours of documents meant for white paper or a browser
/// (ER diagram SVG and PDF, Graphviz and draw.io exports, the HTML schema documentation). It does
/// not follow the light/dark theme: a printed page is always light. It is the light theme's
/// roles, so a printed diagram reads as the application does.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PrintPalette {
    /// The page background behind the diagram.
    pub page: Color32,
    /// A table box / card.
    pub card: Color32,
    /// The header band of a table box, table headers in HTML.
    pub header: Color32,
    /// Box outlines and table rules.
    pub border: Color32,
    /// Relationship lines, headings and links.
    pub accent: Color32,
    /// Body text.
    pub text: Color32,
    /// Secondary text: types, nullable columns.
    pub muted: Color32,
    /// The primary-key marker.
    pub primary_key: Color32,
    /// The foreign-key marker.
    pub foreign_key: Color32,
    /// Inline code background in HTML.
    pub code: Color32,
    /// A note card on the ER diagram: its fill, outline and text.
    pub note_fill: Color32,
    pub note_stroke: Color32,
    pub note_text: Color32,
}

/// The one print palette.
pub const PRINT: PrintPalette = PrintPalette {
    page: LIGHT.bg,
    card: LIGHT.surface,
    header: LIGHT.grid_header,
    border: LIGHT.border,
    accent: LIGHT.accent,
    text: LIGHT.ink,
    muted: LIGHT.ink_muted,
    primary_key: LIGHT.warning,
    foreign_key: LIGHT.info,
    code: LIGHT.surface_hover,
    note_fill: hex(0xFEF3C7),
    note_stroke: hex(0xD97706),
    note_text: hex(0x44403C),
};

/// A colour as CSS / SVG / Graphviz `#rrggbb`.
pub fn css(c: Color32) -> String {
    format!("#{:02x}{:02x}{:02x}", c.r(), c.g(), c.b())
}

/// The print palette as the colours the transfer formats written for people to read (the HTML
/// table) paint with: that crate owns no palette, so the application hands it this one.
pub fn export_colors() -> gogosql_transfer::ExportColors {
    gogosql_transfer::ExportColors {
        text: css(PRINT.text),
        page: css(PRINT.card),
        header: css(PRINT.header),
        border: css(PRINT.border),
        muted: css(PRINT.muted),
    }
}

/// A colour as the three 0–1 components a PDF `rg` / `RG` operator takes.
pub fn pdf(c: Color32) -> String {
    format!(
        "{:.3} {:.3} {:.3}",
        c.r() as f32 / 255.0,
        c.g() as f32 / 255.0,
        c.b() as f32 / 255.0
    )
}

/// A colour the user picked (connection colour, ER colour), as stored `[r, g, b]`.
pub const fn rgb(c: [u8; 3]) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

/// Muted, colour-blind-friendly categorical series; the same in both themes so a chart exported
/// from one reads the same in the other.
pub const CHART_SERIES: [Color32; 8] = [
    hex(0x3B78C2),
    hex(0x2AA3B8),
    hex(0xD08A2E),
    hex(0x3E9E6E),
    hex(0xC8534F),
    hex(0x8A6FB8),
    hex(0x6B7A8F),
    hex(0x8FA63A),
];
/// The map background's attribution: dark text on a translucent white plate, readable over any
/// tile whatever the theme.
pub const MAP_ATTRIBUTION_TEXT: Color32 = hex(0x000000);
/// Operator names written on the flame graph's bars, which are heat colours (light enough for
/// dark text) in every theme.
pub const FLAME_LABEL_TEXT: Color32 = hex(0x000000);
pub const MAP_ATTRIBUTION_PLATE: Color32 = Color32::from_rgba_premultiplied(200, 200, 200, 200);
/// The neutral tint that draws a texture (map tile, image) with its own colours.
pub const TEXTURE_TINT: Color32 = Color32::WHITE;
/// The colours an ER diagram's table header can be given (kept as RGB in the diagram's layout
/// file, so a saved colour survives a palette change).
pub const ER_HEADER_SWATCHES: [[u8; 3]; 7] = [
    [237, 233, 254],
    [219, 234, 254],
    [220, 252, 231],
    [254, 249, 195],
    [254, 226, 226],
    [255, 237, 213],
    [229, 231, 235],
];
/// The colour picker's preset swatches, each with the localization key of its name (the
/// swatch's accessible name), in rows of seven: greys, then warm to cool.
pub const PICKER_SWATCHES: [([u8; 3], &str); 28] = [
    ([31, 35, 40], "Color_Black"),
    ([68, 75, 85], "Color_Charcoal"),
    ([128, 136, 147], "Color_Gray"),
    ([196, 201, 208], "Color_Silver"),
    ([248, 249, 250], "Color_White"),
    ([139, 90, 43], "Color_Brown"),
    ([217, 59, 59], "Color_Red"),
    ([168, 29, 58], "Color_Crimson"),
    ([240, 90, 126], "Color_Rose"),
    ([242, 143, 192], "Color_Pink"),
    ([255, 127, 102], "Color_Coral"),
    ([240, 138, 36], "Color_Orange"),
    ([245, 176, 26], "Color_Amber"),
    ([212, 160, 23], "Color_Gold"),
    ([245, 220, 59], "Color_Yellow"),
    ([128, 128, 36], "Color_Olive"),
    ([140, 198, 63], "Color_Lime"),
    ([46, 158, 91], "Color_Green"),
    ([16, 163, 127], "Color_Emerald"),
    ([22, 140, 156], "Color_Teal"),
    ([34, 184, 216], "Color_Cyan"),
    ([91, 174, 240], "Color_Sky"),
    ([47, 111, 208], "Color_Blue"),
    ([30, 52, 122], "Color_Navy"),
    ([75, 63, 196], "Color_Indigo"),
    ([122, 82, 199], "Color_Violet"),
    ([155, 63, 181], "Color_Purple"),
    ([199, 46, 158], "Color_Magenta"),
];
/// The colour a connection starts with when the user turns its colour on (the `info` blue).
pub const DEFAULT_CONNECTION_COLOR: [u8; 3] = [0x60, 0xA5, 0xFA];
/// A work session's colour: one of the palette's (which follows the theme) or one the user
/// picked, kept as `[r, g, b]` user data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionColor {
    Palette(u8),
    Custom([u8; 3]),
}

impl SessionColor {
    /// The palette index, for a palette colour.
    pub fn palette_index(self) -> Option<u8> {
        match self {
            Self::Palette(i) => Some(i),
            Self::Custom(_) => None,
        }
    }
}

/// How many colours a work session can take.
pub const SESSION_COLOR_COUNT: u8 = 8;
/// The work-session colours on light surfaces: blue, teal, green, amber, orange, red, pink,
/// violet (the order of the `Sessions_Color_N` names).
pub const SESSION_COLORS_LIGHT: [Color32; SESSION_COLOR_COUNT as usize] = [
    hex(0x1D4ED8),
    hex(0x0E7490),
    hex(0x047857),
    hex(0xA16207),
    hex(0xC2410C),
    hex(0xB91C1C),
    hex(0xA21CAF),
    hex(0x6D28D9),
];
/// The same colours, lighter, for dark surfaces.
pub const SESSION_COLORS_DARK: [Color32; SESSION_COLOR_COUNT as usize] = [
    hex(0x60A5FA),
    hex(0x22D3EE),
    hex(0x34D399),
    hex(0xFBBF24),
    hex(0xFF8152),
    hex(0xF87171),
    hex(0xE879F9),
    hex(0xA78BFA),
];
pub const HEAT_SCALE: [Color32; 3] = [hex(0x3E9E6E), hex(0xD9A23A), hex(0xD0564F)];
pub const ESTIMATE_ERROR: [Color32; 3] = [hex(0xB3261E), hex(0xD0564F), hex(0xD08A2E)];

/// The dark theme (the default).
pub const DARK: Palette = Palette {
    dark: true,
    bg: hex(0x0B0E17),
    surface: hex(0x111625),
    surface_raised: hex(0x182033),
    surface_sunken: hex(0x0D111C),
    surface_hover: hex(0x1E2740),
    surface_active: hex(0x241F45),
    border: hex(0x222B3F),
    border_strong: hex(0x66728F),
    ink: hex(0xE6EAF2),
    ink_muted: hex(0x9AA4B8),
    ink_faint: hex(0x8690A6),
    ink_disabled: hex(0x4D5770),
    accent: hex(0x00E5FF),
    accent_soft: hexa(0x1F00_E5FF),
    focus_ring: hex(0x00E5FF),
    on_accent: hex(0x0B0E17),
    selection: hexa(0x4D8B_5CF6),
    selection_row: hexa(0x2E8B_5CF6),
    run: hex(0xFF6B35),
    run_hover: hex(0xFF8152),
    on_run: hex(0x1A0D07),
    run_soft: hexa(0x26FF_6B35),
    brand_ink: hex(0xA78BFA),
    brand_fill: hex(0x7C3AED),
    on_brand: hex(0xFFFFFF),
    success: hex(0x34D399),
    success_soft: hexa(0x1F34_D399),
    warning: hex(0xFBBF24),
    warning_soft: hexa(0x1FFB_BF24),
    danger: hex(0xF87171),
    danger_soft: hexa(0x1FF8_7171),
    info: hex(0x60A5FA),
    info_soft: hexa(0x1F60_A5FA),
    syn_keyword: hex(0xA78BFA),
    syn_function: hex(0x22D3EE),
    syn_string: hex(0xFFA27A),
    syn_number: hex(0xF0ABFC),
    syn_param: hex(0xE879F9),
    syn_type: hex(0x7DB4FB),
    syn_identifier: hex(0xE6EAF2),
    syn_operator: hex(0x9AA4B8),
    syn_comment: hex(0x8690A6),
    syn_current_line: hexa(0x08FF_FFFF),
    grid_header: hex(0x1F2741),
    grid_header_line: hex(0x4D5770),
    grid_row_alt: hexa(0x05FF_FFFF),
    overlay: hexa(0xB305_0710),
    shadow_popup: hexa(0x8000_0000),
    shadow_dialog: hexa(0xA600_0000),
    window_shadow: hexa(0x8000_0000),
    chart: CHART_SERIES,
    estimate_error: ESTIMATE_ERROR,
    data_bar_low: hexa(0x283E_9E6E),
    note_fill: hex(0x3D3420),
    note_stroke: hex(0xD9A23A),
    note_text: hex(0xF3E8C8),
};

/// The light theme.
pub const LIGHT: Palette = Palette {
    dark: false,
    bg: hex(0xF4F6FA),
    surface: hex(0xFFFFFF),
    surface_raised: hex(0xFFFFFF),
    surface_sunken: hex(0xFBFCFE),
    surface_hover: hex(0xEDF0F6),
    surface_active: hex(0xEEEAFD),
    border: hex(0xDCE1EA),
    border_strong: hex(0x7D879B),
    ink: hex(0x111625),
    ink_muted: hex(0x4A5468),
    ink_faint: hex(0x5F687D),
    ink_disabled: hex(0xA3ABBB),
    accent: hex(0x0E7490),
    accent_soft: hexa(0x1A0E_7490),
    focus_ring: hex(0x0E7490),
    on_accent: hex(0xFFFFFF),
    selection: hexa(0x338B_5CF6),
    selection_row: hexa(0x1F8B_5CF6),
    run: hex(0xFF6B35),
    run_hover: hex(0xF25A22),
    on_run: hex(0x1A0D07),
    run_soft: hexa(0x1FFF_6B35),
    brand_ink: hex(0x6D28D9),
    brand_fill: hex(0x7C3AED),
    on_brand: hex(0xFFFFFF),
    success: hex(0x047857),
    success_soft: hexa(0x1A04_7857),
    warning: hex(0xA16207),
    warning_soft: hexa(0x1AA1_6207),
    danger: hex(0xB91C1C),
    danger_soft: hexa(0x14B9_1C1C),
    info: hex(0x1D4ED8),
    info_soft: hexa(0x141D_4ED8),
    syn_keyword: hex(0x6D28D9),
    syn_function: hex(0x0E7490),
    syn_string: hex(0xB4400F),
    syn_number: hex(0xA21CAF),
    syn_param: hex(0xA21CAF),
    syn_type: hex(0x1D4ED8),
    syn_identifier: hex(0x111625),
    syn_operator: hex(0x4A5468),
    syn_comment: hex(0x5F687D),
    syn_current_line: hexa(0x0811_1625),
    grid_header: hex(0xF1F3F8),
    grid_header_line: hex(0xDCE1EA),
    grid_row_alt: hexa(0x0511_1625),
    overlay: hexa(0x7311_1625),
    shadow_popup: hexa(0x1F11_1625),
    shadow_dialog: hexa(0x3311_1625),
    window_shadow: hexa(0x3011_1625),
    chart: CHART_SERIES,
    estimate_error: ESTIMATE_ERROR,
    data_bar_low: hexa(0x283E_9E6E),
    note_fill: hex(0xFEF3C7),
    note_stroke: hex(0xD97706),
    note_text: hex(0x44403C),
};

/// Black on white with strong borders and saturated accents (WCAG AAA text contrast).
pub const HIGH_CONTRAST_LIGHT: Palette = Palette {
    bg: hex(0xFFFFFF),
    surface: hex(0xFFFFFF),
    surface_raised: hex(0xFFFFFF),
    surface_sunken: hex(0xFFFFFF),
    surface_hover: hex(0xFFF59D),
    surface_active: hex(0xFFE14D),
    border: hex(0x000000),
    border_strong: hex(0x000000),
    ink: hex(0x000000),
    ink_muted: hex(0x222222),
    ink_faint: hex(0x3D3D3D),
    ink_disabled: hex(0x767676),
    accent: hex(0x0B4A8F),
    accent_soft: hex(0xDCE8F6),
    focus_ring: hex(0x0B4A8F),
    brand_ink: hex(0x4C1D95),
    success: hex(0x005A1E),
    warning: hex(0x7A4100),
    danger: hex(0xB00000),
    info: hex(0x0B3D91),
    syn_keyword: hex(0x06325F),
    syn_function: hex(0x004D61),
    syn_string: hex(0x7A2E00),
    syn_number: hex(0x6B0F75),
    syn_param: hex(0x6B0F75),
    syn_type: hex(0x0B3D91),
    syn_identifier: hex(0x000000),
    syn_operator: hex(0x000000),
    syn_comment: hex(0x3D3D3D),
    grid_header: hex(0xF0F0F0),
    grid_header_line: hex(0x000000),
    ..LIGHT
};

/// White and yellow on black, as the Windows high-contrast themes.
pub const HIGH_CONTRAST_DARK: Palette = Palette {
    bg: hex(0x000000),
    surface: hex(0x000000),
    surface_raised: hex(0x0A0A0A),
    surface_sunken: hex(0x000000),
    surface_hover: hex(0x1A3A5C),
    surface_active: hex(0x264E7A),
    border: hex(0xFFFFFF),
    border_strong: hex(0xFFFFFF),
    ink: hex(0xFFFFFF),
    ink_muted: hex(0xE0E0E0),
    ink_faint: hex(0xC0C0C0),
    ink_disabled: hex(0x8A8A8A),
    accent: hex(0xFFFF00),
    accent_soft: hex(0x333300),
    focus_ring: hex(0xFFFF00),
    on_accent: hex(0x000000),
    brand_ink: hex(0xD8C8FF),
    success: hex(0x3FFF7F),
    warning: hex(0xFFD700),
    danger: hex(0xFF6B6B),
    info: hex(0x9FCBFF),
    syn_keyword: hex(0x00FFFF),
    syn_function: hex(0x7FFFFF),
    syn_string: hex(0xFFD700),
    syn_number: hex(0x7FFF7F),
    syn_param: hex(0xFF9FFF),
    syn_type: hex(0x9FCBFF),
    syn_identifier: hex(0xFFFFFF),
    syn_operator: hex(0xFFFFFF),
    syn_comment: hex(0xC0C0C0),
    grid_header: hex(0x262626),
    grid_header_line: hex(0xFFFFFF),
    ..DARK
};

// Spacing: a 4 px grid.
pub const SPACE_HALF: f32 = 2.0;
pub const SPACE_1: f32 = 4.0;
pub const SPACE_2: f32 = 8.0;
pub const SPACE_3: f32 = 12.0;
pub const SPACE_4: f32 = 16.0;
pub const SPACE_6: f32 = 24.0;
pub const SPACE_8: f32 = 32.0;

/// One level of every tree (object explorer nodes, connections, folders): a child is drawn this
/// much further right than its parent, whatever kind of row either is.
pub const TREE_INDENT: f32 = SPACE_4;

/// Where the caret of a tree row at `depth` starts, for a row whose left edge is `left`. Every
/// tree row goes through here, so a database under a connection in a folder is always one step
/// right of its connection.
pub fn tree_x(left: f32, depth: usize) -> f32 {
    left + SPACE_2 + depth as f32 * TREE_INDENT
}

// Sizes.
/// Buttons, fields and combo boxes.
pub const CONTROL_HEIGHT: f32 = 28.0;
/// Icon buttons in panel headers and grid filters.
pub const CONTROL_SM: f32 = 22.0;
/// Rows of the result grid.
pub const ROW_HEIGHT: f32 = 24.0;
/// Rows of the object explorer's tree.
pub const TREE_ROW_HEIGHT: f32 = 22.0;
/// Document and query tabs.
pub const TAB_HEIGHT: f32 = 32.0;
/// The main toolbar.
pub const TOOLBAR_HEIGHT: f32 = 40.0;
pub const STATUS_BAR_HEIGHT: f32 = 24.0;
pub const TITLE_BAR_HEIGHT: f32 = 36.0;
/// Interface icons.
pub const ICON_SIZE: f32 = 16.0;
/// The thickness of the strips holding minimized tool panels.
pub const MINIMIZED_STRIP: f32 = 30.0;

// Radii.
/// Check boxes, badges inside cells, shortcut keys.
pub const RADIUS_XS: u8 = 3;
/// Buttons, fields, tabs (top corners only), menu items.
pub const RADIUS_SM: u8 = 5;
/// Menus, popups, tooltips, cards, toasts.
pub const RADIUS_MD: u8 = 8;
/// Dialogs and the command palette.
pub const RADIUS_LG: u8 = 12;
/// Status badges (egui clamps a radius to half the shape's height).
pub const RADIUS_PILL: u8 = 255;

// Strokes.
/// Every border and divider.
pub const STROKE_HAIRLINE: f32 = 1.0;
/// The focus ring and the active tab's line.
pub const STROKE_FOCUS: f32 = 2.0;
/// The connection colour's band on tabs and the status bar.
pub const STROKE_ENV: f32 = 3.0;

/// Width of the severity edge along a toast's left side.
pub const TOAST_EDGE_WIDTH: f32 = STROKE_ENV;
/// The transparent band around the frameless main window that holds its shadow (Linux, where
/// the compositor draws neither border nor shadow for a window without decorations).
pub const WINDOW_SHADOW_MARGIN: f32 = 18.0;
/// Blur of that shadow; kept under the margin so it is never cut off.
pub const WINDOW_SHADOW_BLUR: u8 = 28;
/// Corner radius of the main window when it is not maximised (where the frame is painted).
pub const WINDOW_RADIUS: u8 = RADIUS_LG;

/// The family registered for the medium weight (500): button, tab and field labels.
pub fn medium_family() -> FontFamily {
    FontFamily::Name("medium".into())
}

/// The family registered for the semi-bold weight (600): headings, titles, overlines.
pub fn semibold_family() -> FontFamily {
    FontFamily::Name("semibold".into())
}

/// The monospaced semi-bold (600): SQL keywords.
pub fn mono_semibold_family() -> FontFamily {
    FontFamily::Name("mono-semibold".into())
}

/// The monospaced italic: SQL comments and NULL in the grid.
pub fn mono_italic_family() -> FontFamily {
    FontFamily::Name("mono-italic".into())
}

/// The type scale. The interface scale (Preferences › Appearance) multiplies every size, so no
/// larger style is made to compensate.
pub mod font {
    use super::{medium_family, semibold_family};
    use egui::{FontFamily, FontId};

    /// 28/600: the welcome page and large empty states only.
    pub fn display() -> FontId {
        FontId::new(28.0, semibold_family())
    }
    /// 16/600: dialog and wizard titles.
    pub fn title() -> FontId {
        FontId::new(16.0, semibold_family())
    }
    /// 13/600: section titles inside a panel or dialog.
    pub fn heading() -> FontId {
        FontId::new(13.0, semibold_family())
    }
    /// 13/400: menus, tree items, fields, messages.
    pub fn body() -> FontId {
        FontId::new(13.0, FontFamily::Proportional)
    }
    /// 12/500: buttons, tabs, field labels.
    pub fn label() -> FontId {
        FontId::new(12.0, medium_family())
    }
    /// 11/600, upper case: panel headers, the only upper-case text of the interface.
    pub fn overline() -> FontId {
        FontId::new(11.0, semibold_family())
    }
    /// 11/400: notes, badges, hints under fields.
    pub fn caption() -> FontId {
        FontId::new(11.0, FontFamily::Proportional)
    }
    /// 13/20: the SQL editor, DDL previews, plans.
    pub fn code() -> FontId {
        FontId::new(13.0, FontFamily::Monospace)
    }
    /// 12/18: result grid cells (tabular figures).
    pub fn grid() -> FontId {
        FontId::new(12.0, FontFamily::Monospace)
    }
    /// 11/16: line numbers, the status bar, column types.
    pub fn code_small() -> FontId {
        FontId::new(11.0, FontFamily::Monospace)
    }
}

/// What an object explorer row shows, for the colour of its icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectTone {
    /// Databases and servers.
    Database,
    /// Tables.
    Table,
    /// Views.
    View,
    /// Functions, procedures, packages.
    Routine,
    /// Keys and indexes.
    Key,
    /// Folders, schemas and everything else.
    Neutral,
}

impl Palette {
    /// The palette matching the theme the context currently paints with.
    pub fn of(ctx: &egui::Context) -> &'static Palette {
        Self::for_dark(ctx.global_style().visuals.dark_mode)
    }

    pub fn for_dark(dark: bool) -> &'static Palette {
        // The high-contrast palettes replace both themes while the preference is on.
        match (dark, crate::workspace::prefs::high_contrast()) {
            (true, true) => &HIGH_CONTRAST_DARK,
            (false, true) => &HIGH_CONTRAST_LIGHT,
            (true, false) => &DARK,
            (false, false) => &LIGHT,
        }
    }

    /// A work session's colour, from the palette or picked by the user.
    pub fn session_color(&self, color: SessionColor) -> Color32 {
        match color {
            SessionColor::Palette(index) => self.session(index),
            SessionColor::Custom(c) => rgb(c),
        }
    }

    /// A work session's colour (its index wraps around the palette).
    pub fn session(&self, index: u8) -> Color32 {
        let i = usize::from(index % SESSION_COLOR_COUNT);
        if self.dark {
            SESSION_COLORS_DARK[i]
        } else {
            SESSION_COLORS_LIGHT[i]
        }
    }

    /// The shadow of what floats over a panel: menus, open combo boxes, tooltips, toasts.
    pub fn popup_shadow(&self) -> Shadow {
        Shadow {
            offset: [0, 8],
            blur: 24,
            spread: 0,
            color: self.shadow_popup,
        }
    }

    /// The shadow of dialogs and the command palette.
    pub fn dialog_shadow(&self) -> Shadow {
        Shadow {
            offset: [0, 24],
            blur: 64,
            spread: 0,
            color: self.shadow_dialog,
        }
    }

    /// The colour of an environment badge, so production is never mistaken for development.
    pub fn environment(&self, environment: gogosql_abstractions::ConnectionEnvironment) -> Color32 {
        use gogosql_abstractions::ConnectionEnvironment as E;
        match environment {
            E::Development => self.success,
            E::Staging => self.warning,
            E::Production => self.danger,
        }
    }

    /// The colour of an object explorer icon, by what the row is.
    pub fn object(&self, tone: ObjectTone) -> Color32 {
        match tone {
            ObjectTone::Database => self.info,
            ObjectTone::Table => self.accent,
            ObjectTone::View => self.brand_ink,
            ObjectTone::Routine => self.syn_number,
            ObjectTone::Key => self.warning,
            ObjectTone::Neutral => self.ink_muted,
        }
    }

    /// The soft fill that goes under text in `color` (a state's badge or notice).
    pub fn soft(&self, color: Color32) -> Color32 {
        [
            (self.success, self.success_soft),
            (self.warning, self.warning_soft),
            (self.danger, self.danger_soft),
            (self.info, self.info_soft),
            (self.accent, self.accent_soft),
            (self.run, self.run_soft),
        ]
        .into_iter()
        .find_map(|(c, soft)| (c == color).then_some(soft))
        .unwrap_or_else(|| color.gamma_multiply(0.12))
    }
}

/// Builds the egui style for one theme from its palette.
pub fn style_for(theme: Theme) -> Style {
    let p = Palette::for_dark(theme == Theme::Dark);
    let mut style = match theme {
        Theme::Dark => Style {
            visuals: Visuals::dark(),
            ..Style::default()
        },
        Theme::Light => Style {
            visuals: Visuals::light(),
            ..Style::default()
        },
    };

    style.text_styles = [
        (TextStyle::Small, font::caption()),
        (TextStyle::Body, font::body()),
        (TextStyle::Button, font::label()),
        (TextStyle::Heading, font::title()),
        (TextStyle::Monospace, font::code()),
    ]
    .into();

    let radius = CornerRadius::same(RADIUS_SM);
    let hair = |c| Stroke::new(STROKE_HAIRLINE, c);
    let v = &mut style.visuals;
    v.dark_mode = p.dark;
    v.override_text_color = None;
    v.panel_fill = p.surface;
    v.window_fill = p.surface_raised;
    v.window_stroke = hair(p.border);
    v.window_corner_radius = CornerRadius::same(RADIUS_LG);
    v.menu_corner_radius = CornerRadius::same(RADIUS_MD);
    v.window_shadow = p.dialog_shadow();
    v.popup_shadow = p.popup_shadow();
    v.faint_bg_color = p.grid_row_alt;
    v.extreme_bg_color = p.surface_sunken;
    v.text_edit_bg_color = Some(p.surface_sunken);
    v.hyperlink_color = p.accent;
    v.warn_fg_color = p.warning;
    v.error_fg_color = p.danger;
    v.weak_text_color = Some(p.ink_muted);
    v.selection.bg_fill = p.selection;
    // egui outlines a focused text field with the selection stroke: the 1 px focus ring.
    v.selection.stroke = Stroke::new(1.0, p.focus_ring);
    v.grid.striped = true;
    v.table.striped = true;
    v.indent_has_left_vline = false;
    v.collapsing_header_frame = false;

    let w = &mut v.widgets;
    w.noninteractive.bg_fill = p.surface;
    w.noninteractive.weak_bg_fill = p.surface;
    w.noninteractive.bg_stroke = hair(p.border);
    w.noninteractive.fg_stroke = Stroke::new(1.0, p.ink);
    w.noninteractive.corner_radius = radius;

    // Check boxes and sliders take `bg_fill`; buttons `weak_bg_fill`.
    w.inactive.bg_fill = p.surface_sunken;
    w.inactive.weak_bg_fill = p.surface_raised;
    w.inactive.bg_stroke = hair(p.border_strong);
    w.inactive.fg_stroke = Stroke::new(1.0, p.ink);
    w.inactive.corner_radius = radius;

    w.hovered.bg_fill = p.surface_hover;
    w.hovered.weak_bg_fill = p.surface_hover;
    w.hovered.bg_stroke = hair(p.border_strong);
    w.hovered.fg_stroke = Stroke::new(1.0, p.ink);
    w.hovered.corner_radius = radius;
    w.hovered.expansion = 0.0;

    w.active.bg_fill = p.surface_active;
    w.active.weak_bg_fill = p.surface_active;
    w.active.bg_stroke = Stroke::new(STROKE_FOCUS, p.focus_ring);
    w.active.fg_stroke = Stroke::new(1.0, p.ink);
    w.active.corner_radius = radius;
    w.active.expansion = 0.0;

    w.open.bg_fill = p.surface_raised;
    w.open.weak_bg_fill = p.surface_hover;
    w.open.bg_stroke = hair(p.border_strong);
    w.open.fg_stroke = Stroke::new(1.0, p.ink);
    w.open.corner_radius = radius;

    let s = &mut style.spacing;
    s.item_spacing = Vec2::new(SPACE_2, SPACE_1);
    s.button_padding = Vec2::new(SPACE_3, SPACE_1);
    s.interact_size = Vec2::new(CONTROL_HEIGHT, CONTROL_HEIGHT);
    s.menu_margin = Margin::same(SPACE_1 as i8);
    s.window_margin = Margin::same(SPACE_4 as i8);
    s.indent = SPACE_3;
    s.icon_width = ICON_SIZE;
    s.icon_width_inner = 8.0;
    s.combo_width = 180.0;
    s.text_edit_width = 220.0;
    s.scroll.bar_width = 8.0;
    s.scroll.floating = true;

    style.interaction.selectable_labels = false;
    style
}

/// Installs both styles and lets the OS decide which one is shown. When the system states no
/// preference (a plain X11 session, for one), the dark theme — the default — is shown.
pub fn install(ctx: &egui::Context) {
    ctx.options_mut(|o| o.fallback_theme = Theme::Dark);
    ctx.set_style_of(Theme::Light, style_for(Theme::Light));
    ctx.set_style_of(Theme::Dark, style_for(Theme::Dark));
    ctx.set_theme(egui::ThemePreference::System);
}

/// Linear interpolation between two colours (data bars, animated fills): the one colour blend
/// of the interface. It blends the premultiplied channels `Color32` stores and keeps them
/// premultiplied, so a translucent stop is never premultiplied a second time.
pub fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_premultiplied(
        mix(a.r(), b.r()),
        mix(a.g(), b.g()),
        mix(a.b(), b.b()),
        mix(a.a(), b.a()),
    )
}

/// The colour of a multi-stop scale at `t` (heat scales of plans and data bars).
pub fn gradient_at(stops: &[(f32, Color32)], t: f32) -> Color32 {
    match stops {
        [] => Color32::TRANSPARENT,
        [only] => only.1,
        _ => {
            let t = t.clamp(0.0, 1.0);
            for pair in stops.windows(2) {
                let (a, b) = (pair[0], pair[1]);
                if t <= b.0 {
                    let span = (b.0 - a.0).max(f32::EPSILON);
                    return lerp_color(a.1, b.1, (t - a.0) / span);
                }
            }
            stops[stops.len() - 1].1
        }
    }
}

/// A translucent colour laid over an opaque one: what the eye sees (for contrast checks).
#[cfg(test)]
fn over(top: Color32, under: Color32) -> Color32 {
    let a = top.a() as f32 / 255.0;
    let mix = |t: u8, u: u8| (t as f32 + u as f32 * (1.0 - a)).round().min(255.0) as u8;
    Color32::from_rgb(
        mix(top.r(), under.r()),
        mix(top.g(), under.g()),
        mix(top.b(), under.b()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dark_theme_when_the_system_states_no_preference() {
        let ctx = egui::Context::default();
        install(&ctx);
        assert_eq!(ctx.theme(), Theme::Dark);
    }

    #[test]
    fn lerp_keeps_ends_and_translucent_colours() {
        let (a, b) = (Color32::BLACK, Color32::WHITE);
        assert_eq!(lerp_color(a, b, 0.0), a);
        assert_eq!(lerp_color(a, b, 1.0), b);
        assert_eq!(lerp_color(a, b, 5.0), b);
        // A translucent colour blended with itself stays itself (no second premultiply).
        let half = Color32::from_rgba_unmultiplied(200, 40, 0, 128);
        assert_eq!(lerp_color(half, half, 0.5), half);
    }

    #[test]
    fn roles_match_the_design_system() {
        assert_eq!(DARK.bg, Color32::from_rgb(0x0B, 0x0E, 0x17));
        assert_eq!(DARK.accent, Color32::from_rgb(0x00, 0xE5, 0xFF));
        assert_eq!(LIGHT.accent, Color32::from_rgb(0x0E, 0x74, 0x90));
        assert_eq!(DARK.run, LIGHT.run);
        assert_eq!(DARK.on_run, LIGHT.on_run);
    }

    fn luminance(c: Color32) -> f32 {
        let ch = |v: u8| {
            let v = v as f32 / 255.0;
            if v <= 0.03928 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * ch(c.r()) + 0.7152 * ch(c.g()) + 0.0722 * ch(c.b())
    }

    fn contrast(a: Color32, b: Color32) -> f32 {
        let (x, y) = (luminance(a), luminance(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    /// Every opaque surface of a palette, the translucent ones laid over the work area.
    fn surfaces(p: &Palette) -> [(&'static str, Color32); 8] {
        [
            ("bg", p.bg),
            ("surface", p.surface),
            ("surface_raised", p.surface_raised),
            ("surface_sunken", p.surface_sunken),
            ("surface_hover", p.surface_hover),
            ("surface_active", p.surface_active),
            ("grid_header", p.grid_header),
            ("grid_row_alt", over(p.grid_row_alt, p.surface_sunken)),
        ]
    }

    const PALETTES: [(&str, &Palette); 4] = [
        ("dark", &DARK),
        ("light", &LIGHT),
        ("high contrast dark", &HIGH_CONTRAST_DARK),
        ("high contrast light", &HIGH_CONTRAST_LIGHT),
    ];

    #[test]
    fn text_reaches_4_5_to_1_on_every_surface() {
        for (theme, p) in PALETTES {
            for (surface, bg) in surfaces(p) {
                for (role, ink) in [
                    ("ink", p.ink),
                    ("ink_muted", p.ink_muted),
                    ("ink_faint", p.ink_faint),
                ] {
                    let c = contrast(ink, bg);
                    assert!(c >= 4.5, "{theme}: {role} on {surface} is {c:.2}:1");
                }
            }
        }
    }

    #[test]
    fn coloured_text_reaches_4_5_to_1_on_panels_and_the_work_area() {
        for (theme, p) in PALETTES {
            for bg in [p.surface, p.surface_sunken, p.surface_raised] {
                for (role, ink) in [
                    ("accent", p.accent),
                    ("brand_ink", p.brand_ink),
                    ("success", p.success),
                    ("warning", p.warning),
                    ("danger", p.danger),
                    ("info", p.info),
                    ("syn_keyword", p.syn_keyword),
                    ("syn_string", p.syn_string),
                    ("syn_comment", p.syn_comment),
                ] {
                    let c = contrast(ink, bg);
                    assert!(c >= 4.5, "{theme}: {role} is {c:.2}:1");
                }
            }
            assert!(contrast(p.on_run, p.run) >= 4.5, "{theme}: on_run");
            assert!(
                contrast(p.on_run, p.run_hover) >= 4.5,
                "{theme}: on_run hover"
            );
            assert!(
                contrast(p.on_brand, p.brand_fill) >= 4.5,
                "{theme}: on_brand"
            );
            assert!(contrast(p.on_accent, p.accent) >= 4.5, "{theme}: on_accent");
        }
    }

    #[test]
    fn a_grid_header_stands_out_from_its_rows() {
        for (theme, p) in [("dark", &DARK), ("high contrast dark", &HIGH_CONTRAST_DARK)] {
            for row in [p.surface_sunken, over(p.grid_row_alt, p.surface_sunken)] {
                let band = contrast(p.grid_header, row);
                assert!(band >= 1.2, "{theme}: the band is {band:.2}:1");
                let line = contrast(p.grid_header_line, row);
                assert!(line >= 2.0, "{theme}: the line is {line:.2}:1");
            }
        }
    }

    #[test]
    fn control_borders_and_focus_reach_3_to_1() {
        for (theme, p) in PALETTES {
            for bg in [p.surface, p.surface_raised, p.surface_sunken] {
                let c = contrast(p.border_strong, bg);
                assert!(c >= 3.0, "{theme}: border_strong is {c:.2}:1");
                let c = contrast(p.focus_ring, bg);
                assert!(c >= 3.0, "{theme}: focus_ring is {c:.2}:1");
            }
        }
    }

    #[test]
    fn gradient_hits_its_stops() {
        let stops = [
            (0.0, Color32::BLACK),
            (0.5, Color32::WHITE),
            (1.0, Color32::BLACK),
        ];
        assert_eq!(gradient_at(&stops, 0.0), Color32::BLACK);
        assert_eq!(gradient_at(&stops, 0.5), Color32::WHITE);
        assert_eq!(gradient_at(&stops, 1.0), Color32::BLACK);
    }

    #[test]
    fn translucent_hex_reads_alpha_first() {
        let c = hexa(0x80FF0000);
        assert_eq!(c.a(), 0x80);
    }
}
