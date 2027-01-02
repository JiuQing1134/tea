//! Cross-platform themes for the native Tea UI.
//!
//! Four palettes — Default (light), Cream (米黄), Bean green (豆沙绿) and Pure black (纯黑)
//! — drive every surface, including the self-drawn VS Code-style title bar. The window
//! chrome is drawn by the app itself (no OS-native title-bar tinting APIs), so the same
//! colours apply on Windows, macOS and Linux.

use eframe::egui::{self, Color32, CornerRadius, FontFamily, FontId, Stroke, TextStyle, Visuals};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ThemeId {
    #[default]
    Light,
    Cream,
    Green,
    Black,
}

impl ThemeId {
    pub const ALL: [ThemeId; 4] = [ThemeId::Light, ThemeId::Cream, ThemeId::Green, ThemeId::Black];

    pub fn id(self) -> &'static str {
        match self {
            ThemeId::Light => "light",
            ThemeId::Cream => "cream",
            ThemeId::Green => "green",
            ThemeId::Black => "black",
        }
    }

    pub fn from_id(s: &str) -> ThemeId {
        match s.trim().to_ascii_lowercase().as_str() {
            "cream" => ThemeId::Cream,
            "green" => ThemeId::Green,
            "black" => ThemeId::Black,
            _ => ThemeId::Light,
        }
    }

    /// i18n key for the picker label.
    pub fn label_key(self) -> &'static str {
        match self {
            ThemeId::Light => "Default",
            ThemeId::Cream => "Cream",
            ThemeId::Green => "Bean green",
            ThemeId::Black => "Pure black",
        }
    }

    pub fn palette(self) -> &'static Palette {
        match self {
            ThemeId::Light => &LIGHT,
            ThemeId::Cream => &CREAM,
            ThemeId::Green => &GREEN,
            ThemeId::Black => &BLACK,
        }
    }
}

pub struct Palette {
    pub dark: bool,
    // canvas & surfaces
    pub canvas: Color32,
    pub canvas_top: Color32,
    pub surface: Color32,
    pub surface_2: Color32,
    pub surface_3: Color32,
    pub border: Color32,
    pub border_strong: Color32,
    // text
    pub text: Color32,
    pub text_2: Color32,
    pub muted: Color32,
    pub placeholder: Color32,
    // brand / primary
    pub primary: Color32,
    pub primary_soft: Color32,
    pub primary_soft_2: Color32,
    pub primary_ink: Color32,
    // semantic
    pub success: Color32,
    pub success_soft: Color32,
    pub warning: Color32,
    pub warning_soft: Color32,
    pub danger: Color32,
    pub danger_soft: Color32,
    pub violet: Color32,
    pub violet_soft: Color32,
    // chat bubbles
    pub user_bubble: Color32,
    pub assistant_bubble: Color32,
    // brand wordmark ("Tea")
    pub brand_ink: Color32,
    // VS Code-style window chrome
    pub titlebar: Color32,
    pub titlebar_hover: Color32,
    pub titlebar_text: Color32,
    pub titlebar_muted: Color32,
    pub command_center: Color32,
    pub command_center_border: Color32,
    pub command_center_hover: Color32,
    pub rail: Color32,
    pub sidebar: Color32,
    pub selected: Color32,
    pub code_bg: Color32,
    pub shadow: [u8; 4],
    // editor syntax highlight colours
    pub syn_keyword: Color32,
    pub syn_string: Color32,
    pub syn_number: Color32,
    pub syn_comment: Color32,
    pub syn_function: Color32,
    pub syn_type: Color32,
    pub syn_def: Color32,
    pub syn_operator: Color32,
}

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

/// 默认（浅色）
pub static LIGHT: Palette = Palette {
    dark: false,
    canvas: rgb(0xf7f9fc),
    canvas_top: rgb(0xf1f7ff),
    surface: rgb(0xffffff),
    surface_2: rgb(0xf4f7fb),
    surface_3: rgb(0xe9eef5),
    border: rgb(0xe1e8f1),
    border_strong: rgb(0xcbd6e4),
    text: rgb(0x1f2a37),
    text_2: rgb(0x526174),
    muted: rgb(0x5f6d80),
    placeholder: rgb(0x5f6d80),
    primary: rgb(0x1768c4),
    primary_soft: rgb(0xeaf4ff),
    primary_soft_2: rgb(0xd9ecff),
    primary_ink: rgb(0x175fae),
    success: rgb(0x087f5b),
    success_soft: rgb(0xe8f8f0),
    warning: rgb(0x9a5b00),
    warning_soft: rgb(0xfff6e5),
    danger: rgb(0xc92a2a),
    danger_soft: rgb(0xfdecec),
    violet: rgb(0x5c4bc2),
    violet_soft: rgb(0xf0eefe),
    user_bubble: rgb(0x1768c4),
    assistant_bubble: rgb(0xf1f4f8),
    brand_ink: rgb(0x1d6b41),
    titlebar: rgb(0xeff3f8),
    titlebar_hover: rgb(0xdfe8f2),
    titlebar_text: rgb(0x1f2a37),
    titlebar_muted: rgb(0x526174),
    command_center: rgb(0xe3eaf2),
    command_center_border: rgb(0xd0dbe8),
    command_center_hover: rgb(0xd9e3ee),
    rail: rgb(0xf4f7fb),
    sidebar: rgb(0xffffff),
    selected: rgb(0xeaf4ff),
    code_bg: rgb(0xf2f5f9),
    syn_keyword: rgb(0x2f6feb),
    syn_string: rgb(0x1a8f5b),
    syn_number: rgb(0xc25e00),
    syn_comment: rgb(0x7d8a9d),
    syn_function: rgb(0x7c4ddb),
    syn_type: rgb(0x0e8fa8),
    syn_def: rgb(0x1f2a37),
    syn_operator: rgb(0x526174),
    shadow: [16, 24, 40, 46],
};

/// 米黄 Cream
pub static CREAM: Palette = Palette {
    dark: false,
    canvas: rgb(0xf5eedd),
    canvas_top: rgb(0xf8f2e4),
    surface: rgb(0xfdf9ef),
    surface_2: rgb(0xf4ecd9),
    surface_3: rgb(0xece2cc),
    border: rgb(0xe4d8bf),
    border_strong: rgb(0xd3c3a3),
    text: rgb(0x3b3324),
    text_2: rgb(0x5d5240),
    muted: rgb(0x6b5f4b),
    placeholder: rgb(0x736955),
    primary: rgb(0x8a5a1e),
    primary_soft: rgb(0xefe1c4),
    primary_soft_2: rgb(0xe3d0a7),
    primary_ink: rgb(0x7a4e16),
    success: rgb(0x2f6f2d),
    success_soft: rgb(0xe7f0d6),
    warning: rgb(0x8a5c13),
    warning_soft: rgb(0xf8ebcf),
    danger: rgb(0x9f372f),
    danger_soft: rgb(0xf6dfd8),
    violet: rgb(0x5f4790),
    violet_soft: rgb(0xece5f2),
    user_bubble: rgb(0x8a5a1e),
    assistant_bubble: rgb(0xf1e8d5),
    brand_ink: rgb(0x2f5a27),
    titlebar: rgb(0xeee3cc),
    titlebar_hover: rgb(0xe0d2b4),
    titlebar_text: rgb(0x3b3324),
    titlebar_muted: rgb(0x5d5240),
    command_center: rgb(0xe5d7b8),
    command_center_border: rgb(0xd3c3a3),
    command_center_hover: rgb(0xdccbaa),
    rail: rgb(0xf0e6d1),
    sidebar: rgb(0xf6efdf),
    selected: rgb(0xefe1c4),
    code_bg: rgb(0xf1e8d5),
    syn_keyword: rgb(0x7a4e16),
    syn_string: rgb(0x3d7a3a),
    syn_number: rgb(0xb05b1c),
    syn_comment: rgb(0x93856d),
    syn_function: rgb(0x6f4fa0),
    syn_type: rgb(0x1f7377),
    syn_def: rgb(0x3b3324),
    syn_operator: rgb(0x5d5240),
    shadow: [61, 46, 16, 46],
};

/// 豆沙绿 Bean green — #C7EDCC canvas with a VS Code-style tonal green chrome
/// (title bar = sidebar #b6e0bb, rail #a9d7b0, no near-white panels).
pub static GREEN: Palette = Palette {
    dark: false,
    canvas: rgb(0xc7edcc),
    canvas_top: rgb(0xc4ebc9),
    surface: rgb(0xd6f0d9),
    surface_2: rgb(0xc0e8c5),
    surface_3: rgb(0xb3dfb9),
    border: rgb(0xa1cfa7),
    border_strong: rgb(0x84b78c),
    text: rgb(0x000000),
    text_2: rgb(0x2d4c38),
    muted: rgb(0x446650),
    placeholder: rgb(0x446650),
    primary: rgb(0x256b41),
    primary_soft: rgb(0xa6d8ae),
    primary_soft_2: rgb(0x8cc697),
    primary_ink: rgb(0x195a34),
    success: rgb(0x165d37),
    success_soft: rgb(0xb2debd),
    warning: rgb(0x7a540e),
    warning_soft: rgb(0xe6d9b0),
    danger: rgb(0x9a312c),
    danger_soft: rgb(0xe6c4c0),
    violet: rgb(0x46407f),
    violet_soft: rgb(0xc8cae8),
    user_bubble: rgb(0x256b41),
    assistant_bubble: rgb(0xd9f2dc),
    brand_ink: rgb(0x195a34),
    titlebar: rgb(0xb6e0bb),
    titlebar_hover: rgb(0xa3d3a9),
    titlebar_text: rgb(0x000000),
    titlebar_muted: rgb(0x2d4c38),
    command_center: rgb(0xa9d7b0),
    command_center_border: rgb(0x8fc298),
    command_center_hover: rgb(0x9fd0a7),
    rail: rgb(0xa9d7b0),
    sidebar: rgb(0xb6e0bb),
    selected: rgb(0xa6d8ae),
    code_bg: rgb(0xb9e3c0),
    syn_keyword: rgb(0x14532d),
    syn_string: rgb(0x2a6b4b),
    syn_number: rgb(0x7a4a12),
    syn_comment: rgb(0x4f6f59),
    syn_function: rgb(0x3a4d8f),
    syn_type: rgb(0x1c5f6e),
    syn_def: rgb(0x142e1d),
    syn_operator: rgb(0x2d4c38),
    shadow: [14, 46, 26, 50],
};

/// 纯黑 Pure black (OLED)
pub static BLACK: Palette = Palette {
    dark: true,
    canvas: rgb(0x000000),
    canvas_top: rgb(0x000000),
    surface: rgb(0x0c0c0c),
    surface_2: rgb(0x141414),
    surface_3: rgb(0x1d1d1d),
    border: rgb(0x242424),
    border_strong: rgb(0x3a3a3a),
    text: rgb(0xededed),
    text_2: rgb(0xc4c4c4),
    muted: rgb(0x8f8f8f),
    placeholder: rgb(0x8b8b8b),
    primary: rgb(0x2563eb),
    primary_soft: rgb(0x0f2238),
    primary_soft_2: rgb(0x17365a),
    primary_ink: rgb(0x6cb0ff),
    success: rgb(0x3ddc97),
    success_soft: rgb(0x0e2a1e),
    warning: rgb(0xf3b545),
    warning_soft: rgb(0x2b2110),
    danger: rgb(0xff7b72),
    danger_soft: rgb(0x331514),
    violet: rgb(0xa78bfa),
    violet_soft: rgb(0x1f1a38),
    user_bubble: rgb(0x2563eb),
    assistant_bubble: rgb(0x151515),
    brand_ink: rgb(0x8fe0ab),
    titlebar: rgb(0x000000),
    titlebar_hover: rgb(0x1f1f1f),
    titlebar_text: rgb(0xededed),
    titlebar_muted: rgb(0xa8a8a8),
    command_center: rgb(0x141414),
    command_center_border: rgb(0x2d2d2d),
    command_center_hover: rgb(0x1d1d1d),
    rail: rgb(0x0c0c0c),
    sidebar: rgb(0x0c0c0c),
    selected: rgb(0x0f2238),
    code_bg: rgb(0x121212),
    syn_keyword: rgb(0x7aa2ff),
    syn_string: rgb(0x7ec699),
    syn_number: rgb(0xf0a35e),
    syn_comment: rgb(0x7d7d7d),
    syn_function: rgb(0xc3a6ff),
    syn_type: rgb(0x5fd0e6),
    syn_def: rgb(0xe8e8e8),
    syn_operator: rgb(0xb3b3b3),
    shadow: [0, 0, 0, 120],
};

impl Palette {
    pub fn shadow_color(&self) -> Color32 {
        Color32::from_rgba_unmultiplied(self.shadow[0], self.shadow[1], self.shadow[2], self.shadow[3])
    }

    pub fn visuals(&self) -> Visuals {
        let mut v = if self.dark { Visuals::dark() } else { Visuals::light() };
        v.override_text_color = Some(self.text);
        v.weak_text_color = Some(self.text_2);
        v.panel_fill = self.surface;
        v.window_fill = self.surface;
        v.window_stroke = Stroke::new(1.0_f32, self.border);
        v.window_corner_radius = CornerRadius::same(14);
        v.extreme_bg_color = self.surface_2;
        v.text_edit_bg_color = Some(self.surface_2);
        v.faint_bg_color = self.surface_2;
        v.code_bg_color = self.surface_2;
        v.hyperlink_color = self.primary_ink;
        v.warn_fg_color = self.warning;
        v.error_fg_color = self.danger;
        // Selected-text highlight: a deep, saturated block with white glyphs (like a code
        // editor selection). Light/cream/green use their primary accent (blue / deep beige
        // / deep bean green); the pure-black theme uses black + white text. This gives a
        // much clearer contrast than the old pale tint + colored text (where selected text
        // barely differed from unselected text).
        v.selection.bg_fill = if self.dark { Color32::BLACK } else { self.primary };
        v.selection.stroke = Stroke::new(1.0_f32, Color32::WHITE);
        v.widgets.noninteractive.bg_fill = self.surface;
        v.widgets.noninteractive.weak_bg_fill = self.surface;
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, self.border);
        v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, self.text);
        v.widgets.inactive.bg_fill = self.surface_2;
        v.widgets.inactive.weak_bg_fill = self.surface_2;
        v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, self.border);
        v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, self.text_2);
        v.widgets.hovered.bg_fill = self.surface_3;
        v.widgets.hovered.weak_bg_fill = self.surface_3;
        v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, self.border_strong);
        v.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, self.text);
        v.widgets.active.bg_fill = self.primary_soft;
        v.widgets.active.weak_bg_fill = self.primary_soft;
        v.widgets.active.bg_stroke = Stroke::new(1.0_f32, self.primary);
        v.widgets.active.fg_stroke = Stroke::new(1.0_f32, self.text);
        v.widgets.open.bg_fill = self.surface_2;
        v.widgets.open.weak_bg_fill = self.surface_2;
        v.widgets.open.bg_stroke = Stroke::new(1.0_f32, self.border_strong);
        v.widgets.open.fg_stroke = Stroke::new(1.0_f32, self.text);
        // Rounded corners everywhere (controls, inputs, menus).
        v.widgets.noninteractive.corner_radius = CornerRadius::same(12);
        v.widgets.inactive.corner_radius = CornerRadius::same(9);
        v.widgets.hovered.corner_radius = CornerRadius::same(9);
        v.widgets.active.corner_radius = CornerRadius::same(9);
        v.widgets.open.corner_radius = CornerRadius::same(9);
        v.window_corner_radius = CornerRadius::same(16);
        v.menu_corner_radius = CornerRadius::same(12);
        v
    }

    pub fn install(&self, ctx: &egui::Context) {
        ctx.set_theme(if self.dark { egui::ThemePreference::Dark } else { egui::ThemePreference::Light });
        let mut style = (*ctx.style()).clone();
        style.visuals = self.visuals();
        style.text_styles = [
            (TextStyle::Heading, FontId::new(17.0, FontFamily::Proportional)),
            (TextStyle::Body, FontId::new(13.5, FontFamily::Proportional)),
            (TextStyle::Monospace, FontId::new(12.5, FontFamily::Monospace)),
            (TextStyle::Button, FontId::new(13.0, FontFamily::Proportional)),
            (TextStyle::Small, FontId::new(11.0, FontFamily::Proportional)),
        ]
        .into_iter()
        .collect();
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(11.0, 5.0);
        style.spacing.scroll.bar_width = 8.0;
        style.spacing.interact_size = egui::vec2(34.0, 28.0);
        style.interaction.tooltip_delay = 0.45;
        // Text selection is handled globally (see `crate::selection`): every painted text
        // row in the active layer can be dragged across, not just one label's own column.
        style.interaction.selectable_labels = false;
        style.interaction.multi_widget_text_select = false;
        // Snappy, consistent widget transitions (checkbox, collapsing header, combo popups).
        style.animation_time = 0.15;
        style.visuals.clone_from(&self.visuals());
        ctx.set_style(style);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_ids_round_trip_and_unknown_falls_back() {
        for id in ThemeId::ALL {
            assert_eq!(ThemeId::from_id(id.id()), id);
        }
        assert_eq!(ThemeId::from_id(" GREEN "), ThemeId::Green);
        assert_eq!(ThemeId::from_id("oat"), ThemeId::Light);
        assert_eq!(ThemeId::from_id(""), ThemeId::Light);
        assert_eq!(ThemeId::from_id("beans"), ThemeId::Light);
    }

    #[test]
    fn green_is_a_tonal_ladder_and_black_is_pure() {
        let g = ThemeId::Green.palette();
        assert_eq!(g.canvas, rgb(0xc7edcc), "豆沙绿 canvas stays #C7EDCC");
        assert_eq!(g.titlebar, rgb(0xb6e0bb));
        assert_eq!(g.sidebar, rgb(0xb6e0bb), "title bar and sidebar share the same green tone");
        assert!(g.rail.r() < g.sidebar.r() && g.sidebar.r() < g.canvas.r());
        assert!(!g.dark);
        let b = ThemeId::Black.palette();
        assert_eq!(b.canvas, Color32::BLACK);
        assert_eq!(b.titlebar, Color32::BLACK);
        assert!(b.dark);
        let l = ThemeId::Light.palette();
        assert_eq!(l.titlebar, rgb(0xeff3f8));
        let c = ThemeId::Cream.palette();
        assert_eq!(c.titlebar, rgb(0xeee3cc));
    }

    fn luminance(color: Color32) -> f64 {
        fn linear(channel: u8) -> f64 {
            let channel = channel as f64 / 255.0;
            if channel <= 0.04045 {
                channel / 12.92
            } else {
                ((channel + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * linear(color.r()) + 0.7152 * linear(color.g()) + 0.0722 * linear(color.b())
    }

    fn contrast(a: Color32, b: Color32) -> f64 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn selection_highlight_is_a_deep_block_with_white_text() {
        for theme in ThemeId::ALL {
            let pal = theme.palette();
            let v = pal.visuals();
            let expected_bg = if pal.dark { Color32::BLACK } else { pal.primary };
            assert_eq!(v.selection.bg_fill, expected_bg, "{theme:?} selection background");
            assert_eq!(v.selection.stroke.color, Color32::WHITE, "{theme:?} selected text is white");
            assert!(contrast(Color32::WHITE, expected_bg) >= 4.5, "{theme:?} selection contrast");
        }
    }

    #[test]
    fn default_palettes_meet_wcag_aa_for_normal_text() {
        for theme in ThemeId::ALL {
            let pal = theme.palette();
            let pairs = [
                ("text/surface", pal.text, pal.surface),
                ("secondary/surface", pal.text_2, pal.surface),
                ("muted/surface_2", pal.muted, pal.surface_2),
                ("placeholder/surface_2", pal.placeholder, pal.surface_2),
                ("primary ink/soft", pal.primary_ink, pal.primary_soft),
                ("primary ink/selected", pal.primary_ink, pal.selected),
                ("success/soft", pal.success, pal.success_soft),
                ("warning/soft", pal.warning, pal.warning_soft),
                ("danger/soft", pal.danger, pal.danger_soft),
                ("violet/soft", pal.violet, pal.violet_soft),
                ("titlebar secondary", pal.titlebar_muted, pal.titlebar),
                ("user bubble", Color32::WHITE, pal.user_bubble),
                ("primary button", Color32::WHITE, pal.primary),
            ];
            for (label, fg, bg) in pairs {
                let ratio = contrast(fg, bg);
                assert!(ratio >= 4.5, "{} {label}: {ratio:.2}:1 is below WCAG AA 4.5:1", theme.id());
            }
            let danger_fg = if pal.dark { pal.canvas } else { Color32::WHITE };
            let ratio = contrast(danger_fg, pal.danger);
            assert!(ratio >= 4.5, "{} danger button: {ratio:.2}:1 is below WCAG AA", theme.id());
        }
    }
}
