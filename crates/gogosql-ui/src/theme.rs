//! The shell's semantic palette and the egui style built from it.
//!
//! The shell paints itself from its own `Ggs*` palette rather
//! than from a theme's internal keys, so the look stays stable whatever egui's defaults become.
//! Neutrals carry a faint cool-blue tint so the chrome, the cards and the muted-blue / azure
//! accent read as one family. Every colour the interface paints is a token here: no other module
//! builds a colour from literal channel values.

use egui::epaint::{Shadow, Stroke};
use egui::{
    Color32, CornerRadius, FontFamily, FontId, Margin, Style, TextStyle, Theme, Vec2, Visuals,
};

/// One theme's colours.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    pub dark: bool,
    pub surface: Color32,
    pub surface_alt: Color32,
    pub chrome: Color32,
    pub card: Color32,
    pub border: Color32,
    pub border_strong: Color32,
    pub foreground: Color32,
    pub muted: Color32,
    pub hover: Color32,
    pub accent: Color32,
    pub accent_strong: Color32,
    pub accent_soft: Color32,
    pub danger: Color32,
    pub warning: Color32,
    pub success: Color32,
    pub overlay: Color32,
    pub title_bar: [Color32; 3],
    pub accent_gradient: [Color32; 2],
    pub button_bg: Color32,
    pub button_hover: Color32,
    pub button_pressed: Color32,
    pub button_fg: Color32,
    pub button_border: Color32,
    pub button_border_hover: Color32,
    pub workbench: Color32,
    pub tab_fg: Color32,
    pub tab_selected_fg: Color32,
    pub splitter_hover: Color32,
    pub null_text: Color32,
    pub pending_row: Color32,
    pub deleted_row: Color32,
    pub inserted_row: Color32,
    // Syntax colours of the SQL editor.
    pub syntax_keyword: Color32,
    pub syntax_string: Color32,
    pub syntax_number: Color32,
    pub syntax_comment: Color32,
    pub syntax_identifier: Color32,
    pub syntax_punctuation: Color32,
    /// Text and glyphs painted over the accent gradient.
    pub on_accent: Color32,
    /// The soft coloured glow under accent buttons (translucent).
    pub accent_glow: Color32,
    /// The shadow under overlay dialogs and the welcome tile (translucent).
    pub dialog_shadow: Color32,
    /// The shadow around the frameless main window where the platform draws none (translucent).
    pub window_shadow: Color32,
    /// Categorical series of charts and conditional-format rules, accent first.
    pub chart: [Color32; 8],
    /// Low, middle and high end of heat scales (plan costs, data bars).
    pub heat: [Color32; 3],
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
/// not follow the light/dark theme: a printed page is always light. Same accent family as the UI.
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
    page: hex(0xF6F8FB),
    card: hex(0xFFFFFF),
    header: hex(0xE3EDF8),
    border: hex(0xC8D1DE),
    accent: hex(0x2F6DB5),
    text: hex(0x1A2230),
    muted: hex(0x5B6678),
    primary_key: hex(0xB7791F),
    foreign_key: hex(0x2F6DB5),
    code: hex(0xEEF2F7),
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
/// Text and glyphs on a filled danger or accent surface (a hovered danger button).
pub const ON_DANGER: Color32 = Color32::WHITE;
/// The app glyph drawn on the title-bar gradient (the About dialog's tile).
pub const ON_TITLE_BAR: Color32 = Color32::WHITE;
/// The dot of a chosen radio button, on the accent fill.
pub const RADIO_DOT: Color32 = Color32::WHITE;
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
/// The colour a connection starts with when the user turns its colour on.
pub const DEFAULT_CONNECTION_COLOR: [u8; 3] = [0x4c, 0x8b, 0xf5];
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
    hex(0x2F6FD0),
    hex(0x168C9C),
    hex(0x2E8B57),
    hex(0xB7860B),
    hex(0xD06A1F),
    hex(0xC23B3B),
    hex(0xC0408A),
    hex(0x7A52C7),
];
/// The same colours, lighter, for dark surfaces.
pub const SESSION_COLORS_DARK: [Color32; SESSION_COLOR_COUNT as usize] = [
    hex(0x6FA3F2),
    hex(0x4FC3CF),
    hex(0x5CC28A),
    hex(0xE5B93E),
    hex(0xF09A55),
    hex(0xEE7070),
    hex(0xEA7DBA),
    hex(0xA98BF0),
];
pub const HEAT_SCALE: [Color32; 3] = [hex(0x3E9E6E), hex(0xD9A23A), hex(0xD0564F)];
pub const ESTIMATE_ERROR: [Color32; 3] = [hex(0xB3261E), hex(0xD0564F), hex(0xD08A2E)];

pub const LIGHT: Palette = Palette {
    dark: false,
    surface: hex(0xFFFFFF),
    surface_alt: hex(0xF6F8FB),
    chrome: hex(0xEEF2F7),
    card: hex(0xF9FAFC),
    border: hex(0xDDE3EC),
    border_strong: hex(0xC8D1DE),
    foreground: hex(0x1A2230),
    muted: hex(0x5B6678),
    hover: hex(0xE8EEF6),
    accent: hex(0x2F6DB5),
    accent_strong: hex(0x22568F),
    accent_soft: hex(0xE3EDF8),
    danger: hex(0xC62828),
    warning: hex(0xA15C07),
    success: hex(0x2E7D32),
    overlay: hexa(0xA60E_1624),
    title_bar: [hex(0x1F3D63), hex(0x2B5A8C), hex(0x3A7BB0)],
    accent_gradient: [hex(0x2A64A8), hex(0x2C78AE)],
    button_bg: hex(0xEEF2F7),
    button_hover: hex(0xE2E9F2),
    button_pressed: hex(0xD3DDEA),
    button_fg: hex(0x1E2D44),
    button_border: hex(0xD9E0EA),
    button_border_hover: hex(0xBFCBDB),
    workbench: hex(0xEEF2F7),
    tab_fg: hex(0x5B6678),
    tab_selected_fg: hex(0x22568F),
    splitter_hover: hex(0x9DB9DA),
    null_text: hex(0x8E98A8),
    pending_row: hex(0xFFF7E0),
    deleted_row: hex(0xFDE8E8),
    inserted_row: hex(0xE7F5EA),
    syntax_keyword: hex(0x2F5FA8),
    syntax_string: hex(0xA15C07),
    syntax_number: hex(0x0E7490),
    syntax_comment: hex(0x7A8494),
    syntax_identifier: hex(0x2E7D32),
    syntax_punctuation: hex(0x5B6678),
    on_accent: hex(0xFFFFFF),
    accent_glow: hexa(0x662F_6DB5),
    dialog_shadow: hexa(0x4410_2040),
    window_shadow: hexa(0x3010_2040),
    chart: CHART_SERIES,
    heat: HEAT_SCALE,
    estimate_error: ESTIMATE_ERROR,
    data_bar_low: hexa(0x283E_9E6E),
    note_fill: hex(0xFEF3C7),
    note_stroke: hex(0xD97706),
    note_text: hex(0x44403C),
};

pub const DARK: Palette = Palette {
    dark: true,
    surface: hex(0x141922),
    surface_alt: hex(0x171D27),
    chrome: hex(0x1B222D),
    card: hex(0x1D2430),
    border: hex(0x2E3846),
    border_strong: hex(0x3D4959),
    foreground: hex(0xE6EBF2),
    muted: hex(0x9AA6B6),
    hover: hex(0x252E3B),
    accent: hex(0x6FA8DC),
    accent_strong: hex(0x4F8CC9),
    accent_soft: hex(0x1E3048),
    danger: hex(0xEF7A7A),
    warning: hex(0xE8B04B),
    success: hex(0x6CC08A),
    overlay: hexa(0xD905_0709),
    title_bar: [hex(0x0F1E33), hex(0x183152), hex(0x234A75)],
    accent_gradient: [hex(0x2A64A8), hex(0x2C78AE)],
    button_bg: hex(0x222A36),
    button_hover: hex(0x2A3442),
    button_pressed: hex(0x334052),
    button_fg: hex(0xE6EBF2),
    button_border: hex(0x313B4A),
    button_border_hover: hex(0x3D4959),
    workbench: hex(0x10141B),
    tab_fg: hex(0x9AA6B6),
    tab_selected_fg: hex(0x9CC3E8),
    splitter_hover: hex(0x3A6A9C),
    null_text: hex(0x6B7686),
    pending_row: hex(0x3A3016),
    deleted_row: hex(0x3B1E22),
    inserted_row: hex(0x18332A),
    syntax_keyword: hex(0x8DB8E6),
    syntax_string: hex(0xE8B04B),
    syntax_number: hex(0x67D0E0),
    syntax_comment: hex(0x758194),
    syntax_identifier: hex(0x8FD1A3),
    syntax_punctuation: hex(0x9AA6B6),
    on_accent: hex(0xFFFFFF),
    accent_glow: hexa(0x664F_8CC9),
    dialog_shadow: hexa(0x6602_0610),
    window_shadow: hexa(0x8000_0000),
    chart: CHART_SERIES,
    heat: HEAT_SCALE,
    estimate_error: ESTIMATE_ERROR,
    data_bar_low: hexa(0x283E_9E6E),
    note_fill: hex(0x3D3420),
    note_stroke: hex(0xD9A23A),
    note_text: hex(0xF3E8C8),
};

/// Black on white with strong borders and saturated accents (WCAG AAA text contrast).
pub const HIGH_CONTRAST_LIGHT: Palette = Palette {
    surface: hex(0xFFFFFF),
    surface_alt: hex(0xFFFFFF),
    chrome: hex(0xF0F0F0),
    card: hex(0xFFFFFF),
    border: hex(0x000000),
    border_strong: hex(0x000000),
    foreground: hex(0x000000),
    muted: hex(0x222222),
    hover: hex(0xFFF59D),
    accent: hex(0x0B4A8F),
    accent_strong: hex(0x06325F),
    accent_soft: hex(0xDCE8F6),
    danger: hex(0xB00000),
    warning: hex(0x7A4100),
    success: hex(0x005A1E),
    button_bg: hex(0xFFFFFF),
    button_hover: hex(0xFFF59D),
    button_pressed: hex(0xFFE14D),
    button_fg: hex(0x000000),
    button_border: hex(0x000000),
    button_border_hover: hex(0x000000),
    workbench: hex(0xFFFFFF),
    tab_fg: hex(0x000000),
    tab_selected_fg: hex(0x06325F),
    null_text: hex(0x555555),
    syntax_keyword: hex(0x06325F),
    syntax_string: hex(0x7A2E00),
    syntax_number: hex(0x004D61),
    syntax_comment: hex(0x3D3D3D),
    syntax_identifier: hex(0x004010),
    syntax_punctuation: hex(0x000000),
    ..LIGHT
};

/// White and yellow on black, as the Windows high-contrast themes.
pub const HIGH_CONTRAST_DARK: Palette = Palette {
    surface: hex(0x000000),
    surface_alt: hex(0x000000),
    chrome: hex(0x0A0A0A),
    card: hex(0x000000),
    border: hex(0xFFFFFF),
    border_strong: hex(0xFFFFFF),
    foreground: hex(0xFFFFFF),
    muted: hex(0xE0E0E0),
    hover: hex(0x1A3A5C),
    accent: hex(0xFFFF00),
    accent_strong: hex(0xFFD700),
    accent_soft: hex(0x333300),
    danger: hex(0xFF6B6B),
    warning: hex(0xFFD700),
    success: hex(0x3FFF7F),
    button_bg: hex(0x000000),
    button_hover: hex(0x1A3A5C),
    button_pressed: hex(0x264E7A),
    button_fg: hex(0xFFFFFF),
    button_border: hex(0xFFFFFF),
    button_border_hover: hex(0xFFFF00),
    workbench: hex(0x000000),
    tab_fg: hex(0xFFFFFF),
    tab_selected_fg: hex(0xFFFF00),
    null_text: hex(0xC0C0C0),
    syntax_keyword: hex(0x00FFFF),
    syntax_string: hex(0xFFD700),
    syntax_number: hex(0x7FFF7F),
    syntax_comment: hex(0xC0C0C0),
    syntax_identifier: hex(0xFFFFFF),
    syntax_punctuation: hex(0xFFFFFF),
    ..DARK
};

/// Every Fluent control read its corners from one resource; so does every widget here.
pub const CONTROL_RADIUS: u8 = 8;
pub const CARD_RADIUS: u8 = 12;
pub const OVERLAY_RADIUS: u8 = 18;
/// Corner radius of the toast cards: fill, border and severity edge all use it.
pub const TOAST_RADIUS: u8 = 14;
/// Width of the severity edge along a toast's left side.
pub const TOAST_EDGE_WIDTH: f32 = 4.0;
pub const TITLE_BAR_HEIGHT: f32 = 40.0;
/// Text drawn on the title bar's gradient (the same in both themes, as the gradient is).
pub const TITLE_BAR_TEXT: Color32 = Color32::WHITE;
/// The translucent fill of the work-session selector on the title bar.
pub const TITLE_BAR_PILL: Color32 = Color32::from_rgba_premultiplied(34, 34, 34, 34);
/// The transparent band around the frameless main window that holds its shadow (Linux, where
/// the compositor draws neither border nor shadow for a window without decorations).
pub const WINDOW_SHADOW_MARGIN: f32 = 18.0;
/// Blur of that shadow; kept under the margin so it is never cut off.
pub const WINDOW_SHADOW_BLUR: u8 = 28;
/// Corner radius of the main window when it is not maximised (where the frame is painted).
pub const WINDOW_RADIUS: u8 = 12;
pub const STATUS_BAR_HEIGHT: f32 = 28.0;
/// The thickness of the strips holding minimized tool panels.
pub const MINIMIZED_STRIP: f32 = 30.0;

/// The family registered for the semi-bold weight (headers, titles).
pub fn semibold_family() -> FontFamily {
    FontFamily::Name("semibold".into())
}

/// The family registered for the bold weight (the welcome title).
pub fn bold_family() -> FontFamily {
    FontFamily::Name("bold".into())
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

    /// Text and glyphs on the title bar's gradient (title, caption buttons, menu headers).
    pub fn title_bar_fg(&self) -> Color32 {
        Color32::WHITE
    }

    /// Text on a `danger` fill (the unread notifications badge).
    pub fn on_danger(&self) -> Color32 {
        Color32::WHITE
    }

    /// Hover and pressed fill of the controls on the title bar's gradient.
    pub fn title_bar_hover(&self) -> Color32 {
        Color32::from_white_alpha(0x2E)
    }

    /// Hover fill of the caption buttons (minimize, maximize).
    pub fn caption_hover(&self) -> Color32 {
        Color32::from_white_alpha(0x33)
    }

    /// The soft shadow of floating cards: popups, toasts.
    pub fn float_shadow(&self) -> egui::epaint::Shadow {
        egui::epaint::Shadow {
            offset: [0, 4],
            blur: 16,
            spread: 0,
            color: Color32::from_black_alpha(0x30),
        }
    }

    /// The faint hairline that separates the session strip from the title bar's gradient.
    pub fn title_bar_separator(&self) -> Color32 {
        Color32::from_white_alpha(50)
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
        (
            TextStyle::Small,
            FontId::new(11.0, FontFamily::Proportional),
        ),
        (TextStyle::Body, FontId::new(13.0, FontFamily::Proportional)),
        (
            TextStyle::Button,
            FontId::new(13.0, FontFamily::Proportional),
        ),
        (TextStyle::Heading, FontId::new(18.0, semibold_family())),
        (
            TextStyle::Monospace,
            FontId::new(13.0, FontFamily::Monospace),
        ),
    ]
    .into();

    let radius = CornerRadius::same(CONTROL_RADIUS);
    let v = &mut style.visuals;
    v.dark_mode = p.dark;
    v.override_text_color = None;
    v.panel_fill = p.surface;
    v.window_fill = p.surface;
    v.window_stroke = Stroke::new(1.0, p.border);
    v.window_corner_radius = CornerRadius::same(CARD_RADIUS);
    v.menu_corner_radius = CornerRadius::same(CONTROL_RADIUS);
    v.window_shadow = Shadow {
        offset: [0, 10],
        blur: 28,
        spread: 0,
        color: Color32::from_black_alpha(if p.dark { 110 } else { 40 }),
    };
    v.popup_shadow = Shadow {
        offset: [0, 6],
        blur: 18,
        spread: 0,
        color: Color32::from_black_alpha(if p.dark { 100 } else { 34 }),
    };
    v.faint_bg_color = p.surface_alt;
    v.extreme_bg_color = if p.dark { hex(0x0F131A) } else { hex(0xFFFFFF) };
    v.text_edit_bg_color = Some(if p.dark { hex(0x18202A) } else { hex(0xFFFFFF) });
    v.hyperlink_color = p.accent;
    v.warn_fg_color = p.warning;
    v.error_fg_color = p.danger;
    v.selection.bg_fill = if p.dark {
        hexa(0x994F_8CC9)
    } else {
        hexa(0x552F_6DB5)
    };
    v.selection.stroke = Stroke::new(
        1.0,
        if p.dark {
            Color32::WHITE
        } else {
            p.accent_strong
        },
    );
    v.grid.striped = true;
    v.table.striped = true;
    v.indent_has_left_vline = false;
    v.collapsing_header_frame = false;

    let w = &mut v.widgets;
    w.noninteractive.bg_fill = p.surface;
    w.noninteractive.weak_bg_fill = p.surface_alt;
    w.noninteractive.bg_stroke = Stroke::new(1.0, p.border);
    w.noninteractive.fg_stroke = Stroke::new(1.0, p.foreground);
    w.noninteractive.corner_radius = radius;

    w.inactive.bg_fill = p.button_bg;
    w.inactive.weak_bg_fill = p.button_bg;
    w.inactive.bg_stroke = Stroke::new(1.0, p.button_border);
    w.inactive.fg_stroke = Stroke::new(1.0, p.button_fg);
    w.inactive.corner_radius = radius;

    w.hovered.bg_fill = p.button_hover;
    w.hovered.weak_bg_fill = p.button_hover;
    w.hovered.bg_stroke = Stroke::new(1.0, p.button_border_hover);
    w.hovered.fg_stroke = Stroke::new(1.5, p.button_fg);
    w.hovered.corner_radius = radius;
    w.hovered.expansion = 0.0;

    w.active.bg_fill = p.button_pressed;
    w.active.weak_bg_fill = p.button_pressed;
    w.active.bg_stroke = Stroke::new(1.0, p.accent);
    w.active.fg_stroke = Stroke::new(1.5, p.button_fg);
    w.active.corner_radius = radius;
    w.active.expansion = 0.0;

    w.open.bg_fill = p.button_hover;
    w.open.weak_bg_fill = p.button_hover;
    w.open.bg_stroke = Stroke::new(1.0, p.button_border_hover);
    w.open.fg_stroke = Stroke::new(1.0, p.button_fg);
    w.open.corner_radius = radius;

    let s = &mut style.spacing;
    s.item_spacing = Vec2::new(8.0, 6.0);
    s.button_padding = Vec2::new(12.0, 5.0);
    s.interact_size = Vec2::new(28.0, 26.0);
    s.menu_margin = Margin::same(6);
    s.window_margin = Margin::same(14);
    s.indent = 16.0;
    s.combo_width = 180.0;
    s.text_edit_width = 220.0;
    s.scroll.bar_width = 8.0;
    s.scroll.floating = true;

    style.interaction.selectable_labels = false;
    style
}

/// Installs both styles and lets the OS decide which one is shown. When the system states no
/// preference (a plain X11 session, for one), the light theme is shown.
pub fn install(ctx: &egui::Context) {
    ctx.options_mut(|o| o.fallback_theme = Theme::Light);
    ctx.set_style_of(Theme::Light, style_for(Theme::Light));
    ctx.set_style_of(Theme::Dark, style_for(Theme::Dark));
    ctx.set_theme(egui::ThemePreference::System);
}

/// Linear interpolation between two colours (gradients, data bars, animated fills): the one
/// colour blend of the interface. It blends the premultiplied channels `Color32` stores and
/// keeps them premultiplied, so a translucent stop is never premultiplied a second time.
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

/// The colour of a multi-stop gradient at `t`.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn light_theme_when_the_system_states_no_preference() {
        let ctx = egui::Context::default();
        install(&ctx);
        assert_eq!(ctx.theme(), Theme::Light);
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
    fn accent_matches_the_brief() {
        assert_eq!(LIGHT.accent, Color32::from_rgb(0x2F, 0x6D, 0xB5));
        assert_eq!(DARK.accent_strong, Color32::from_rgb(0x4F, 0x8C, 0xC9));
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

    #[test]
    fn text_meets_wcag_aa() {
        for p in [&LIGHT, &DARK] {
            for fg in [
                p.foreground,
                p.muted,
                p.accent,
                p.danger,
                p.warning,
                p.success,
            ] {
                assert!(contrast(fg, p.surface) >= 4.5, "{fg:?} on {:?}", p.surface);
            }
            assert!(contrast(p.button_fg, p.button_bg) >= 4.5);
            for stop in p.accent_gradient {
                assert!(contrast(p.on_accent, stop) >= 4.5, "{stop:?}");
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
