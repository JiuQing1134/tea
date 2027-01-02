//! UI rendering for the native Tea app: self-drawn title bar (brand, File / Edit /
//! Run / Help menus, embedded global search box with its results dropdown, sidebar toggle,
//! window controls), the left activity rail (Chats / Skills / Plugins / Files / Source
//! Control / Items / Memory icons pinned under the brand wordmark + settings gear at the
//! bottom), the left sidebar (the active full-height view, including the Chats history /
//! New chat manager), chat / editor main area, the independent debug window (immediate
//! viewport), settings hub and the small dialogs / modals.

pub mod agents;
pub mod catalog;
pub mod catalog_detail;
pub mod changes;
pub mod chat;
pub mod computer_use;
pub mod debug;
pub mod editor;
pub mod help;
pub mod markdown;
pub mod mcp;
pub mod menu;
pub mod overlays;
pub mod palette;
pub mod revert_confirm;
pub mod settings;
pub mod sidebar;
pub mod sidechat;
pub mod sources;
pub mod team;
pub mod title_search;
pub mod titlebar;
pub mod trace;
pub mod working;

use eframe::egui::{
    self, pos2, vec2, Align, Align2, Color32, CornerRadius, CursorIcon, FontId, Key, Layout, Margin, Modifiers, Rect, Response, RichText, Sense, Stroke, Ui,
    UiBuilder, Vec2,
};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::app::{ChatDock, MainSurface, NativeApp};
use crate::i18n::t;
use crate::icons::{self, Icon};
use crate::theme::Palette;

pub const TITLEBAR_H: f32 = 36.0;
/// Corner radius scale (a consistent rounded language across every surface).
pub const R_XS: u8 = 6;
pub const R_SM: u8 = 8;
pub const R_MD: u8 = 10;
pub const R_LG: u8 = 12;
pub const R_XL: u8 = 14;
pub const R_XXL: u8 = 18;
/// Horizontal padding a `text_field` adds around its text (8 px on each side), so callers
/// computing a row width subtract it from the outer width they want the box to occupy.
pub const FIELD_PAD_X: f32 = 16.0;

// ------------------------------------------------------------------ small painting helpers

pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let lerp = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round().clamp(0.0, 255.0) as u8;
    Color32::from_rgba_unmultiplied(lerp(a.r(), b.r()), lerp(a.g(), b.g()), lerp(a.b(), b.b()), lerp(a.a(), b.a()))
}

pub fn alpha(c: Color32, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
}

// ------------------------------------------------------------------ render-cache fingerprints

/// Fast 64-bit content hash (four parallel FNV-1a lanes over 32-byte blocks) used by
/// per-frame render caches to detect unchanged text without re-running expensive
/// transforms. Not cryptographic; always pair it with the byte length, and prefer comparing
/// the full input where that is cheap.
pub(crate) fn hash_bytes(bytes: &[u8]) -> u64 {
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    const MIX: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut h0: u64 = 0xcbf2_9ce4_8422_2325 ^ 0x243f_6a88_85a3_08d3;
    let mut h1: u64 = 0x243f_6a88_85a3_08d3;
    let mut h2: u64 = 0x1319_8a2e_0370_7344;
    let mut h3: u64 = 0xa409_3822_299f_31d0;
    let (chunks, remainder) = bytes.as_chunks::<32>();
    for c in chunks {
        let w0 = u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
        let w1 = u64::from_le_bytes([c[8], c[9], c[10], c[11], c[12], c[13], c[14], c[15]]);
        let w2 = u64::from_le_bytes([c[16], c[17], c[18], c[19], c[20], c[21], c[22], c[23]]);
        let w3 = u64::from_le_bytes([c[24], c[25], c[26], c[27], c[28], c[29], c[30], c[31]]);
        h0 = (h0 ^ w0).wrapping_mul(PRIME);
        h1 = (h1 ^ w1).wrapping_mul(PRIME);
        h2 = (h2 ^ w2).wrapping_mul(PRIME);
        h3 = (h3 ^ w3).wrapping_mul(PRIME);
    }
    for (i, chunk) in remainder.chunks(8).enumerate() {
        let mut buf = [0u8; 8];
        buf[..chunk.len()].copy_from_slice(chunk);
        let w = u64::from_le_bytes(buf);
        match i & 3 {
            0 => h0 = (h0 ^ w).wrapping_mul(PRIME),
            1 => h1 = (h1 ^ w).wrapping_mul(PRIME),
            2 => h2 = (h2 ^ w).wrapping_mul(PRIME),
            _ => h3 = (h3 ^ w).wrapping_mul(PRIME),
        }
    }
    let mut h = h0 ^ h1.rotate_left(17) ^ h2.rotate_left(31) ^ h3.rotate_left(47);
    h = (h ^ (bytes.len() as u64)).wrapping_mul(MIX);
    h ^ (h >> 29)
}

/// Palette identity for render caches: hashes every colour the UI paints with. Any theme
/// or custom-palette change produces a different hash, invalidating cached `LayoutJob`s
/// whose section formats embed colours.
pub(crate) fn palette_hash(pal: &Palette) -> u64 {
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |c: Color32| {
        let word = u64::from(u32::from_le_bytes([c.r(), c.g(), c.b(), c.a()]));
        h = (h ^ word).wrapping_mul(PRIME);
        h ^= h >> 27;
    };
    for c in [
        pal.canvas,
        pal.canvas_top,
        pal.surface,
        pal.surface_2,
        pal.surface_3,
        pal.border,
        pal.border_strong,
        pal.text,
        pal.text_2,
        pal.muted,
        pal.placeholder,
        pal.primary,
        pal.primary_soft,
        pal.primary_soft_2,
        pal.primary_ink,
        pal.success,
        pal.success_soft,
        pal.warning,
        pal.warning_soft,
        pal.danger,
        pal.danger_soft,
        pal.violet,
        pal.violet_soft,
        pal.user_bubble,
        pal.assistant_bubble,
        pal.brand_ink,
        pal.titlebar,
        pal.titlebar_hover,
        pal.titlebar_text,
        pal.titlebar_muted,
        pal.command_center,
        pal.command_center_border,
        pal.command_center_hover,
        pal.rail,
        pal.sidebar,
        pal.selected,
        pal.code_bg,
        pal.syn_keyword,
        pal.syn_string,
        pal.syn_number,
        pal.syn_comment,
        pal.syn_function,
        pal.syn_type,
        pal.syn_def,
        pal.syn_operator,
        Color32::from_rgba_unmultiplied(pal.shadow[0], pal.shadow[1], pal.shadow[2], pal.shadow[3]),
    ] {
        mix(c);
    }
    h ^= u64::from(pal.dark);
    h.wrapping_mul(PRIME) ^ (h >> 33)
}

/// Darken or lighten a filled colour by mixing it toward black (light themes) or white
/// (dark themes) — the hover / pressed step for already-filled controls. Alpha is kept.
pub fn deepen(c: Color32, pal: &Palette, t: f32) -> Color32 {
    let target = if pal.dark { Color32::WHITE } else { Color32::BLACK };
    let m = mix(Color32::from_rgb(c.r(), c.g(), c.b()), target, t);
    Color32::from_rgba_unmultiplied(m.r(), m.g(), m.b(), c.a())
}

// ------------------------------------------------------------------ interaction state colours
//
// Tea's surfaces are flat (no shadows on controls), so every control shows interaction with
// palette-aware colour steps:
//   * transparent controls / list rows: hover previews selection with `pal.selected`, and
//     holding the pointer down steps up to the primary tint `pal.primary_soft_2`;
//   * opaque text buttons: hover deepens the fill ~10–12% (toward black on light themes,
//     toward white on dark themes) and pressed deepens it again (~24–26%); tinted buttons
//     step to `pal.primary_soft_2` and flash solid accent while pressed;
//   * title-bar chrome uses `pal.titlebar_hover`, deepened when pressed;
//   * icon buttons and text buttons get a pointing-hand cursor while hovered/pressed.
// Every primary click additionally plays the short global ripple in `paint_click_feedback`.

/// Show the pointing-hand cursor while a clickable `resp` is hovered or held down.
pub fn hand_cursor(ui: &Ui, resp: &Response) {
    if resp.hovered() || resp.is_pointer_button_down_on() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
}

/// Background fill for a clickable row / list item (transparent when idle).
/// Selected and hovered rows share the `pal.selected` tint — hovering reads as a
/// pre-selection — and the row steps up to `pal.primary_soft_2` while pressed.
pub fn row_fill(pal: &Palette, resp: &Response, selected: bool) -> Color32 {
    if resp.is_pointer_button_down_on() {
        pal.primary_soft_2
    } else if selected || resp.hovered() {
        pal.selected
    } else {
        Color32::TRANSPARENT
    }
}

/// The app's standard single-line text field: 28 px tall (same as `text_button`), 8/5 px
/// padding, 12.5 px proportional or 12 px monospace text and a matching hint. Every form
/// input uses this so boxes, button heights and type sizes stay in proportion. The
/// `min_size` pins the outer height to 28 px — the font row height alone would make a
/// monospace field ~24 px, visibly shorter than the button beside it.
pub fn text_field(ui: &mut Ui, pal: &Palette, value: &mut String, hint: &str, width: f32, mono: bool) -> Response {
    let font = if mono { FontId::monospace(12.0) } else { FontId::proportional(12.5) };
    ui.add(
        egui::TextEdit::singleline(value)
            .hint_text(RichText::new(hint).size(12.0).color(pal.placeholder))
            .desired_width(width)
            .font(font)
            .text_color(pal.text)
            .margin(Margin::symmetric(8, 5))
            .min_size(Vec2::new(0.0, 28.0))
            .vertical_align(egui::Align::Center),
    )
}

/// Width a `text_button` needs for `label` (measured text + 2 × button padding; egui's
/// Button allocates the padding but not the stroke), so a row can give the remaining width
/// to a text field without clipping in any language.
pub fn button_width(ui: &Ui, label: &str) -> f32 {
    let tw = ui.painter().layout_no_wrap(label.to_string(), FontId::proportional(12.5), Color32::WHITE).size().x;
    tw + 2.0 * ui.spacing().button_padding.x
}

/// Side-panel scroll areas use solid scroll bars: they reserve their own gutter instead of
/// floating over the content, so right-aligned buttons and fields never sit underneath the
/// bar (which would swallow clicks near their right edge).
pub fn solid_scroll_style(ui: &mut Ui) {
    ui.style_mut().spacing.scroll = egui::style::ScrollStyle::solid();
}

/// A compact vector icon button with hover / active painting.
pub fn icon_button(ui: &mut Ui, pal: &Palette, icon: Icon, size: f32, active: bool, tooltip: impl AsRef<str>) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
    let tip = tooltip.as_ref();
    paint_icon_button(ui, pal, rect, &resp, icon, active, tip);
    if tip.is_empty() {
        resp
    } else {
        resp.on_hover_text(tip)
    }
}

pub fn paint_icon_button(ui: &Ui, pal: &Palette, rect: Rect, resp: &Response, icon: Icon, active: bool, label: &str) {
    paint_icon_button_rotated(ui, pal, rect, resp, icon, active, label, 0.0);
}

/// Allocate a `slot`-sized slot in the current row and paint `icon` centred in it at
/// `icon_size`. Unlike painting at a hand-computed `ui.cursor()` offset followed by
/// `add_space`, the allocated slot takes part in egui's layout: the next widget is placed
/// after the icon with the normal item spacing and both are vertically centred on the same
/// row, so the glyph can never overlap the following label.
pub fn icon_slot(ui: &mut Ui, icon: Icon, color: Color32, slot: Vec2, icon_size: f32) -> Rect {
    let (rect, _) = ui.allocate_exact_size(slot, Sense::hover());
    icons::draw(ui.painter(), Rect::from_center_size(rect.center(), Vec2::splat(icon_size)), icon, color);
    rect
}

/// `paint_icon_button` with the glyph rotated `angle` radians clockwise around its centre.
fn paint_icon_button_rotated(ui: &Ui, pal: &Palette, rect: Rect, resp: &Response, icon: Icon, active: bool, label: &str, angle: f32) {
    accessible_button(resp, if label.is_empty() { "Button" } else { label });
    let pressed = resp.is_pointer_button_down_on();
    let hovered = resp.hovered();
    let bg = if pressed {
        // Pressed: one step stronger than the hover/active `selected` tint.
        pal.primary_soft_2
    } else if active || hovered {
        pal.selected
    } else {
        Color32::TRANSPARENT
    };
    if bg != Color32::TRANSPARENT {
        ui.painter().rect_filled(rect, CornerRadius::same(R_SM), bg);
    }
    let col = if pressed || active {
        pal.primary_ink
    } else if hovered {
        pal.text
    } else {
        pal.text_2
    };
    if hovered || pressed {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let sz = (rect.width() * 0.62).round().clamp(13.0, 20.0);
    let icon_rect = Rect::from_center_size(rect.center(), Vec2::splat(sz));
    if angle == 0.0 {
        icons::draw(ui.painter(), icon_rect, icon, col);
    } else {
        icons::draw_rotated(ui.painter(), icon_rect, icon, col, angle);
    }
}

/// Duration (seconds) of the click-feedback spin on `refresh_icon_button`.
const REFRESH_SPIN_SECS: f64 = 0.7;
/// Full turns the glyph makes during the click-feedback spin (whole turns so the glyph
/// lands upright again when the animation ends).
const REFRESH_SPIN_TURNS: f32 = 2.0;

/// A refresh (`Icon::Refresh`) icon button that spins its glyph with an ease-out animation
/// for ~0.7 s after every click, so even synchronous refreshes give immediate visual
/// feedback. The animation state lives in egui temp data keyed by `spin_key`, so every
/// button needs a distinct, stable key. While spinning it keeps requesting repaints.
pub fn refresh_icon_button(ui: &mut Ui, pal: &Palette, size: f32, tooltip: impl AsRef<str>, spin_key: impl std::hash::Hash) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
    let tip = tooltip.as_ref();
    let spin_id = egui::Id::new(("tea-refresh-spin", spin_key));
    let ctx = ui.ctx().clone();
    let now = ctx.input(|i| i.time);
    if resp.clicked() {
        ctx.data_mut(|d| d.insert_temp(spin_id, now));
    }
    let mut angle = 0.0_f32;
    if let Some(start) = ctx.data(|d| d.get_temp::<f64>(spin_id)) {
        let elapsed = now - start;
        if (0.0..REFRESH_SPIN_SECS).contains(&elapsed) {
            let p = (elapsed / REFRESH_SPIN_SECS) as f32;
            let eased = 1.0 - (1.0 - p).powi(3);
            // Negative angle = counterclockwise, matching the Refresh glyph's arrowhead.
            angle = -eased * REFRESH_SPIN_TURNS * std::f32::consts::TAU;
            ctx.request_repaint();
        } else {
            ctx.data_mut(|d| d.remove::<f64>(spin_id));
        }
    }
    paint_icon_button_rotated(ui, pal, rect, &resp, Icon::Refresh, false, tip, angle);
    if tip.is_empty() {
        resp
    } else {
        resp.on_hover_text(tip)
    }
}

/// Attach a button role/name to a self-drawn interactive response. Native
/// egui widgets already publish their own WidgetInfo; this covers custom chrome.
pub fn accessible_button(response: &Response, label: impl Into<String>) {
    let label = label.into();
    response.widget_info(move || egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label.clone()));
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Btn {
    Primary,
    Soft,
    Ghost,
    Danger,
    DangerGhost,
    Subtle,
}

/// Interaction state of a [`Btn`]: idle, hovered (pointer over) or pressed (pointer held).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BtnState {
    Idle,
    Hover,
    Pressed,
}

pub fn btn_colors(pal: &Palette, kind: Btn) -> (Color32, Color32, Color32) {
    match kind {
        Btn::Primary => (pal.primary, Color32::WHITE, pal.primary),
        Btn::Soft => (pal.primary_soft, pal.primary_ink, pal.primary_soft_2),
        Btn::Ghost => (pal.surface, pal.text_2, pal.border),
        Btn::Danger => (pal.danger, if pal.dark { pal.canvas } else { Color32::WHITE }, pal.danger),
        Btn::DangerGhost => (pal.danger_soft, pal.danger, pal.danger_soft),
        Btn::Subtle => (Color32::TRANSPARENT, pal.text_2, Color32::TRANSPARENT),
    }
}

/// `(fill, fg, border)` of a [`Btn`] for one interaction state.
///
/// - `Primary` / `Danger` (solid accent): the fill deepens 12% on hover and 26% while
///   pressed (`Primary` always mixes toward black, so its white label stays >= 4.5:1 even on
///   dark themes; `Danger` deepens toward white on dark themes where its label is dark).
/// - `Soft` / `DangerGhost` (tinted): hover steps to the stronger tint (`primary_soft_2` /
///   a deepened `danger_soft`, accent border, brighter accent text) and pressed flashes the
///   solid accent fill with the accent's own foreground colour.
/// - `Ghost` / `Subtle`: hover fills with `pal.surface_3` and brightens the label to
///   `pal.text`; pressed deepens that fill one more step.
pub fn btn_colors_for(pal: &Palette, kind: Btn, state: BtnState) -> (Color32, Color32, Color32) {
    let (fill, fg, border) = btn_colors(pal, kind);
    match state {
        BtnState::Idle => (fill, fg, border),
        BtnState::Hover => match kind {
            Btn::Primary => {
                let c = mix(pal.primary, Color32::BLACK, 0.12);
                (c, fg, c)
            }
            Btn::Soft => (pal.primary_soft_2, pal.primary_ink, pal.primary),
            Btn::Ghost => (pal.surface_3, pal.text, pal.border_strong),
            Btn::Danger => {
                let c = deepen(pal.danger, pal, 0.12);
                (c, fg, c)
            }
            Btn::DangerGhost => (deepen(pal.danger_soft, pal, 0.10), deepen(pal.danger, pal, 0.15), pal.danger),
            Btn::Subtle => (pal.surface_3, pal.text, Color32::TRANSPARENT),
        },
        BtnState::Pressed => match kind {
            Btn::Primary => {
                let c = mix(pal.primary, Color32::BLACK, 0.26);
                (c, fg, c)
            }
            Btn::Soft => (pal.primary, Color32::WHITE, pal.primary),
            Btn::Ghost => (deepen(pal.surface_3, pal, 0.12), pal.text, pal.border_strong),
            Btn::Danger => {
                let c = deepen(pal.danger, pal, 0.24);
                (c, fg, c)
            }
            Btn::DangerGhost => (pal.danger, if pal.dark { pal.canvas } else { Color32::WHITE }, pal.danger),
            Btn::Subtle => (deepen(pal.surface_3, pal, 0.12), pal.text, Color32::TRANSPARENT),
        },
    }
}

/// `[idle, hover, pressed]` colour triples for a [`Btn`].
pub fn btn_state_colors(pal: &Palette, kind: Btn) -> [(Color32, Color32, Color32); 3] {
    [btn_colors_for(pal, kind, BtnState::Idle), btn_colors_for(pal, kind, BtnState::Hover), btn_colors_for(pal, kind, BtnState::Pressed)]
}

/// `[idle, hover, pressed]` colour triples for a transparent text row rendered with an
/// `egui::Button` (menu / session-menu entries, recent workspaces, call-stack frames, the
/// model chip): hover previews selection with `pal.selected` + `pal.text` and pressed steps
/// up to `pal.primary_soft_2`.
pub fn row_button_states(pal: &Palette, idle_fg: Color32) -> [(Color32, Color32, Color32); 3] {
    [
        (Color32::TRANSPARENT, idle_fg, Color32::TRANSPARENT),
        (pal.selected, pal.text, Color32::TRANSPARENT),
        (pal.primary_soft_2, pal.text, Color32::TRANSPARENT),
    ]
}

/// Add an `egui::Button` with explicit idle / hover / pressed visuals.
///
/// `egui::Button::fill` / `.stroke` override egui's hover and pressed feedback, so
/// state-aware buttons style egui's inactive / hovered / active widget visuals for the
/// duration of `add` instead, then restore the previous style. Hovered buttons expand by
/// egui's usual 1 px and pressed buttons snap back to the exact rect. The button label must
/// be a `RichText` with no explicit colour so its text follows the per-state foreground.
/// Disabled buttons keep the idle fill with `disabled_fg` text (plus egui's disabled fade)
/// and never show hover / pressed styling or the pointing-hand cursor.
pub fn state_button(
    ui: &mut Ui,
    enabled: bool,
    disabled_fg: Color32,
    states: [(Color32, Color32, Color32); 3],
    add: impl FnOnce(&mut Ui) -> Response,
) -> Response {
    let old_style = ui.style().clone();
    {
        let v = &mut ui.style_mut().visuals;
        // A colourless RichText resolves to PLACEHOLDER only when override_text_color is
        // unset; Button then tints it with the interaction state's fg via its fallback colour.
        v.override_text_color = None;
        let [(f0, g0, b0), (f1, g1, b1), (f2, g2, b2)] = states;
        let w = &mut v.widgets;
        w.inactive.weak_bg_fill = f0;
        w.inactive.bg_fill = f0;
        w.inactive.bg_stroke = Stroke::new(1.0_f32, b0);
        w.inactive.fg_stroke = Stroke::new(1.0_f32, if enabled { g0 } else { disabled_fg });
        w.inactive.expansion = 0.0;
        w.hovered.weak_bg_fill = f1;
        w.hovered.bg_fill = f1;
        w.hovered.bg_stroke = Stroke::new(1.0_f32, b1);
        w.hovered.fg_stroke = Stroke::new(1.0_f32, g1);
        w.hovered.expansion = if enabled { 1.0 } else { 0.0 };
        w.active.weak_bg_fill = f2;
        w.active.bg_fill = f2;
        w.active.bg_stroke = Stroke::new(1.0_f32, b2);
        w.active.fg_stroke = Stroke::new(1.0_f32, g2);
        w.active.expansion = 0.0;
    }
    let resp = add(ui);
    ui.set_style(old_style);
    if enabled {
        hand_cursor(ui, &resp);
    }
    resp
}

/// Extra-small button used by compact catalog rows (install / gear controls):
/// 11px label, 20px min height, 6px corner radius.
pub fn compact_button(ui: &mut Ui, pal: &Palette, label: &str, kind: Btn, enabled: bool) -> Response {
    let states = btn_state_colors(pal, kind);
    let text = RichText::new(label).size(11.0);
    state_button(ui, enabled, pal.muted, states, |ui| {
        let old_padding = ui.spacing().button_padding;
        ui.spacing_mut().button_padding = vec2(6.0, 1.0);
        let resp = ui.add_enabled(enabled, egui::Button::new(text).corner_radius(CornerRadius::same(R_XS)).min_size(vec2(0.0, 20.0)));
        ui.spacing_mut().button_padding = old_padding;
        resp
    })
}

/// Visual result of one compact catalog row.
pub struct CatalogRowHit {
    /// The item body (name label) was clicked -> open its detail tab.
    pub opened: bool,
    /// The trailing action button (Install or gear) was clicked.
    pub button_clicked: bool,
    pub row_rect: Rect,
    pub name_rect: Rect,
    pub button_rect: Option<Rect>,
}

/// One compact catalog list row: a clickable name on the left and either a small Install
/// button (`label`, `kind`, `enabled`, `tip`) or a small gear icon on the right.
pub fn catalog_row(ui: &mut Ui, pal: &Palette, name: &str, action: CatalogRowAction<'_>) -> CatalogRowHit {
    catalog_row_with_badge(ui, pal, name, None, action)
}

/// Like [`catalog_row`] but paints an optional small source/state badge before the trailing
/// action button (e.g. `VS Code` for importable IDE extensions, `Disabled` for stopped ones).
pub fn catalog_row_with_badge(ui: &mut Ui, pal: &Palette, name: &str, badge: Option<&str>, action: CatalogRowAction<'_>) -> CatalogRowHit {
    let mut opened = false;
    let mut button_clicked = false;
    let mut button_rect = None;
    let frame = egui::Frame::new()
        .fill(pal.surface_2)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(CornerRadius::same(R_MD))
        .inner_margin(Margin::symmetric(8, 3))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.set_min_height(20.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    match &action {
                        CatalogRowAction::Button { label, kind, enabled, tip } => {
                            let resp = compact_button(ui, pal, label, *kind, *enabled);
                            let resp = if tip.is_empty() { resp } else { resp.on_hover_text(*tip) };
                            button_rect = Some(resp.rect);
                            if resp.clicked() {
                                button_clicked = true;
                            }
                        }
                        CatalogRowAction::Gear { enabled, tip } => {
                            let resp = icon_button(ui, pal, Icon::Settings, 20.0, false, tip);
                            button_rect = Some(resp.rect);
                            if resp.clicked() && *enabled {
                                button_clicked = true;
                            }
                        }
                        CatalogRowAction::None => {}
                    }
                    let max_w = ui.available_width().max(24.0);
                    let (rect, resp) = ui.allocate_exact_size(vec2(max_w, 20.0), Sense::click());
                    let badge_font = FontId::proportional(10.0);
                    let badge_w =
                        badge.map(|b| ui.painter().layout_no_wrap(b.to_string(), badge_font.clone(), Color32::PLACEHOLDER).size().x + 10.0).unwrap_or(0.0);
                    let name_w = (rect.width() - 2.0 - if badge.is_some() { badge_w + 4.0 } else { 0.0 }).max(8.0);
                    let shown = truncate_width(ui.painter(), name, FontId::proportional(12.5), name_w);
                    let col = if resp.hovered() || resp.is_pointer_button_down_on() { pal.primary_ink } else { pal.text };
                    ui.painter().text(pos2(rect.left(), rect.center().y), Align2::LEFT_CENTER, &shown, FontId::proportional(12.5), col);
                    if let Some(b) = badge {
                        let b_rect = Rect::from_min_size(pos2(rect.right() - badge_w, rect.center().y - 8.0), vec2(badge_w, 16.0));
                        ui.painter().rect_filled(b_rect, CornerRadius::same(R_XS), pal.primary_soft);
                        ui.painter().text(b_rect.center(), Align2::CENTER_CENTER, b, badge_font, pal.primary_ink);
                    }
                    accessible_button(&resp, name);
                    let resp = if shown != name { resp.on_hover_text(name) } else { resp };
                    hand_cursor(ui, &resp);
                    if resp.clicked() {
                        opened = true;
                    }
                });
            });
        });
    CatalogRowHit { opened, button_clicked, row_rect: frame.response.rect, name_rect: frame.response.rect, button_rect }
}

/// Trailing control of a compact catalog row.
pub enum CatalogRowAction<'a> {
    Button { label: &'a str, kind: Btn, enabled: bool, tip: &'a str },
    Gear { enabled: bool, tip: &'a str },
    None,
}

/// A compact styled text button (12.5px, 8px corner radius, 28px min height) with visible
/// hover / pressed colour states (see [`btn_colors_for`]) and a pointing-hand cursor.
pub fn text_button(ui: &mut Ui, pal: &Palette, label: &str, kind: Btn, enabled: bool) -> Response {
    let states = btn_state_colors(pal, kind);
    let text = RichText::new(label).size(12.5);
    state_button(ui, enabled, pal.muted, states, |ui| {
        let btn = egui::Button::new(text).corner_radius(CornerRadius::same(R_SM)).min_size(vec2(0.0, 28.0));
        ui.add_enabled(enabled, btn)
    })
}

/// One button of a [`split_button_row`] dialog action row.
#[derive(Clone, Copy)]
pub struct RowButton<'a> {
    pub label: &'a str,
    pub kind: Btn,
    pub enabled: bool,
    pub tip: &'a str,
}

impl<'a> RowButton<'a> {
    pub fn new(label: &'a str, kind: Btn, enabled: bool) -> Self {
        Self { label, kind, enabled, tip: "" }
    }
    pub fn tip(mut self, tip: &'a str) -> Self {
        self.tip = tip;
        self
    }
}

fn row_button(ui: &mut Ui, pal: &Palette, b: &RowButton<'_>) -> bool {
    let resp = text_button(ui, pal, b.label, b.kind, b.enabled);
    let resp = if b.tip.is_empty() { resp } else { resp.on_hover_text(b.tip) };
    resp.clicked()
}

/// Lay out a dialog's button row: `leading` actions stay left-aligned and `trailing`
/// actions are right-aligned on the same line when every measured label (plus its frame
/// stroke) fits; when long localized labels make the row wider than `ui`, it falls back to a
/// wrapping left-to-right row so buttons never overlap each other or the card edge. Returns
/// the index into `leading ++ trailing` of the clicked button.
pub fn split_button_row(ui: &mut Ui, pal: &Palette, leading: &[RowButton<'_>], trailing: &[RowButton<'_>]) -> Option<usize> {
    let gap = ui.spacing().item_spacing.x;
    let count = leading.len() + trailing.len();
    let buttons_w: f32 = leading.iter().chain(trailing.iter()).map(|b| button_width(ui, b.label) + 2.0).sum();
    let gaps_w = gap * count.saturating_sub(1) as f32;
    let fits = buttons_w + gaps_w + 2.0 <= ui.available_width();
    let mut clicked = None;
    if fits {
        ui.horizontal(|ui| {
            for (i, b) in leading.iter().enumerate() {
                if row_button(ui, pal, b) {
                    clicked = Some(i);
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                for (i, b) in trailing.iter().enumerate().rev() {
                    if row_button(ui, pal, b) {
                        clicked = Some(leading.len() + i);
                    }
                }
            });
        });
    } else {
        ui.horizontal_wrapped(|ui| {
            for (i, b) in leading.iter().enumerate() {
                if row_button(ui, pal, b) {
                    clicked = Some(i);
                }
            }
            for (i, b) in trailing.iter().enumerate() {
                if row_button(ui, pal, b) {
                    clicked = Some(leading.len() + i);
                }
            }
        });
    }
    clicked
}

pub fn pill(ui: &mut Ui, _pal: &Palette, text: &str, fg: Color32, bg: Color32, border: Color32) -> Response {
    egui::Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0_f32, border))
        .corner_radius(CornerRadius::same(255))
        .inner_margin(egui::Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.add(egui::Label::new(RichText::new(text).size(11.0).color(fg)).selectable(false));
        })
        .response
}

/// Outer width a [`pill`] occupies for `text`: the measured 11 px label plus the 8 px inner
/// margin and 1 px frame stroke on each side (matching `Frame`'s outer-size rule). Rows can
/// use it to reserve room for a pill before truncating the text beside it.
pub fn pill_width(ui: &Ui, text: &str) -> f32 {
    ui.painter().layout_no_wrap(text.to_string(), FontId::proportional(11.0), Color32::WHITE).size().x + 18.0
}

/// Small non-cryptographic FNV-1a hasher for cache key maps (integer/char keys only).
#[derive(Default)]
struct FnvHasher(u64);

impl std::hash::Hasher for FnvHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut h = if self.0 == 0 { 0xcbf2_9ce4_8422_2325 } else { self.0 };
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        self.0 = h;
    }
    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.write(&[i]);
    }
    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.write(&i.to_le_bytes());
    }
    #[inline]
    fn write_u64(&mut self, i: u64) {
        let h = if self.0 == 0 { 0xcbf2_9ce4_8422_2325 } else { self.0 };
        self.0 = (h ^ i).wrapping_mul(0x0000_0100_0000_01b3);
    }
    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.write_u64(i as u64);
    }
}

type FastMap<K, V> = HashMap<K, V, std::hash::BuildHasherDefault<FnvHasher>>;

/// Font identity components shared by the width/result caches: `(ppp, size, family kind,
/// family-name hash)`.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct FontKey {
    ppp_bits: u32,
    size_bits: u32,
    family_kind: u8,
    family_hash: u64,
}

fn font_key(font: &FontId, ppp_bits: u32) -> FontKey {
    let (family_kind, family_hash) = match &font.family {
        egui::FontFamily::Proportional => (0u8, 0u64),
        egui::FontFamily::Monospace => (1u8, 0u64),
        egui::FontFamily::Name(name) => (2u8, hash_bytes(name.as_bytes())),
    };
    FontKey { ppp_bits, size_bits: font.size.to_bits(), family_kind, family_hash }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct CharWidthKey {
    font: FontKey,
    ch: char,
}

type CharWidthCache = Arc<Mutex<FastMap<CharWidthKey, f32>>>;

/// Per-`egui::Context` cache of single-character advances measured with
/// `Painter::layout_no_wrap` (the same call the glyph loop used), keyed by font identity and
/// pixels-per-point. Characters repeat heavily across labels, so only the first occurrence
/// of each (font, char) pays a text layout.
fn char_width_cache(ctx: &egui::Context) -> CharWidthCache {
    ctx.data_mut(|d| d.get_temp_mut_or_default::<CharWidthCache>(egui::Id::new("tea-ui-char-width-cache")).clone())
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct TruncateKey {
    font: FontKey,
    max_w_bits: u32,
    text_len: usize,
    text_hash: u64,
}

struct TruncateEntry {
    /// Normalized input text (control chars flattened to spaces) for exact hit validation.
    normalized: Box<str>,
    shown: String,
    overflow: bool,
}

#[derive(Default)]
struct TruncateCache {
    entries: FastMap<TruncateKey, TruncateEntry>,
}

type TruncateCacheHandle = Arc<Mutex<TruncateCache>>;

const TRUNCATE_CACHE_MAX: usize = 1024;
/// Long inputs are not stored in the result cache (they are rare and would dominate the
/// cache's memory); they still use the per-character advance cache.
const TRUNCATE_CACHE_MAX_CHARS: usize = 4096;

fn truncate_cache(ctx: &egui::Context) -> TruncateCacheHandle {
    ctx.data_mut(|d| d.get_temp_mut_or_default::<TruncateCacheHandle>(egui::Id::new("tea-ui-truncate-cache")).clone())
}

/// Truncate a single-line string so its rendered width fits `max_w` pixels (adds `…`),
/// measured with the same font the caller paints with — prevents text running under
/// neighbouring right-aligned controls.
///
/// The cut-off uses the exact glyph-by-glyph rule (`w + cw + ell_w > max_w` with advances
/// summed in character order). Two per-context caches keep repeated labels cheap: the full
/// result is memoized on `(font, max_w, exact text)` (validated byte-for-byte), and on a
/// result-cache miss the per-character advances are cached per `(font, char)` so an
/// overflowing label does not lay out one glyph string per character on every paint.
pub fn truncate_width(painter: &egui::Painter, s: &str, font: FontId, max_w: f32) -> String {
    if max_w <= 0.0 {
        return String::new();
    }
    let flat: std::borrow::Cow<'_, str> = if s.bytes().any(|b| b == b'\n' || b == b'\r' || b == b'\t') {
        std::borrow::Cow::Owned(s.chars().map(|c| if c == '\n' || c == '\r' || c == '\t' { ' ' } else { c }).collect())
    } else {
        std::borrow::Cow::Borrowed(s)
    };
    let ppp_bits = painter.ctx().pixels_per_point().to_bits();
    let fk = font_key(&font, ppp_bits);
    let cacheable = flat.len() <= TRUNCATE_CACHE_MAX_CHARS;
    let key = if cacheable {
        Some(TruncateKey { font: fk, max_w_bits: max_w.to_bits(), text_len: flat.len(), text_hash: hash_bytes(flat.as_bytes()) })
    } else {
        None
    };
    let result_cache = truncate_cache(painter.ctx());
    if let Some(key) = &key {
        let cache = result_cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = cache.entries.get(key) {
            if hit.normalized.as_bytes() == flat.as_bytes() {
                return if hit.overflow { hit.shown.clone() } else { flat.into_owned() };
            }
        }
    }
    let full = painter.layout_no_wrap(flat.to_string(), font.clone(), Color32::WHITE);
    let (shown, overflow) = if full.size().x <= max_w {
        (flat.to_string(), false)
    } else {
        let widths_cache = char_width_cache(painter.ctx());
        let mut widths = widths_cache.lock().unwrap_or_else(|e| e.into_inner());
        let mut width_of = |ch: char| -> f32 {
            let key = CharWidthKey { font: fk, ch };
            *widths.entry(key).or_insert_with(|| painter.layout_no_wrap(ch.to_string(), font.clone(), Color32::WHITE).size().x)
        };
        let ell_w = width_of('…');
        let mut out = String::new();
        let mut w = 0.0_f32;
        for ch in flat.chars() {
            let cw = width_of(ch);
            if w + cw + ell_w > max_w {
                break;
            }
            out.push(ch);
            w += cw;
        }
        out.push('…');
        (out, true)
    };
    if let Some(key) = key {
        let mut cache = result_cache.lock().unwrap_or_else(|e| e.into_inner());
        if cache.entries.len() >= TRUNCATE_CACHE_MAX {
            cache.entries.clear();
        }
        cache.entries.insert(key, TruncateEntry { normalized: Box::from(&*flat), shown: shown.clone(), overflow });
    }
    shown
}

/// Truncate a single-line string to at most `max_chars` characters (adds …).
pub fn truncate(s: &str, max_chars: usize) -> String {
    let flat: String = s.chars().map(|c| if c == '\n' || c == '\r' || c == '\t' { ' ' } else { c }).collect();
    if flat.chars().count() <= max_chars {
        flat
    } else if max_chars <= 1 {
        "…".to_string()
    } else {
        let mut out: String = flat.chars().take(max_chars - 1).collect();
        out.push('…');
        out
    }
}

pub fn short_id(id: &str, n: usize) -> String {
    id.chars().take(n).collect()
}

// ------------------------------------------------------------------ global click feedback

/// Duration (seconds) of the click-feedback ripple.
pub const CLICK_RIPPLE_SECS: f64 = 0.18;
/// Start / end radius (px) of the expanding ripple ring.
const CLICK_RIPPLE_R0: f32 = 9.0;
const CLICK_RIPPLE_R1: f32 = 24.0;
/// Alpha (0–255) of the ring at the moment of the click; fades to 0 by the end.
const CLICK_RIPPLE_ALPHA: f32 = 88.0;

/// Temp-data key holding the active ripple's `(start_time_secs, screen_pos)`.
fn click_ripple_id() -> egui::Id {
    egui::Id::new("tea-click-ripple")
}

/// Layer the ripple paints on: top-most `Order::Tooltip` layer, paint-only (it registers no
/// widgets, takes no focus and never intercepts pointer events).
fn click_ripple_layer() -> egui::LayerId {
    egui::LayerId::new(egui::Order::Tooltip, egui::Id::new("tea-click-ripple-layer"))
}

/// Envelope of the click ripple at `elapsed` seconds since the primary click: `Some((radius,
/// alpha))` while animating, `None` once it has finished. Pure — unit tests cover the
/// curve without a window. Ease-out cubic expansion, quadratic fade.
pub fn click_ripple_frame(elapsed: f64) -> Option<(f32, u8)> {
    if !(0.0..CLICK_RIPPLE_SECS).contains(&elapsed) {
        return None;
    }
    let p = (elapsed / CLICK_RIPPLE_SECS) as f32;
    let eased = 1.0 - (1.0 - p).powi(3);
    let radius = CLICK_RIPPLE_R0 + (CLICK_RIPPLE_R1 - CLICK_RIPPLE_R0) * eased;
    let a = (CLICK_RIPPLE_ALPHA * (1.0 - p).powi(2)).round().clamp(0.0, 255.0) as u8;
    Some((radius, a))
}

/// Global click animation: every primary click (mouse, touch or keyboard-activated button
/// produced by the OS as a click) drops a brief primary-tinted ripple at the pointer.
///
/// 1. On `pointer.primary_clicked()` the click position + frame time are stored in ctx temp
///    data (`click_ripple_id`).
/// 2. Over the next [`CLICK_RIPPLE_SECS`] (~180 ms) a soft filled disc plus a 1.6 px ring
///    expand from 9 px to 24 px (ease-out cubic) while the alpha fades 88 → 0.
/// 3. While animating, `request_repaint()` keeps frames coming even when the app is idle;
///    once finished the temp state is removed.
///
/// Called once at the very end of [`draw`] so the ripple paints above the main window,
/// floating sheets, dialogs, popups and menus. It works for custom-painted controls and
/// standard egui widgets alike (SelectableLabel, ComboBox, Checkbox, DragValue, TextEdit…).
pub fn paint_click_feedback(ctx: &egui::Context, pal: &Palette) {
    let id = click_ripple_id();
    let now = ctx.input(|i| i.time);
    let clicked = ctx.input(|i| i.pointer.primary_clicked().then(|| i.pointer.interact_pos()).flatten());
    if let Some(pos) = clicked {
        ctx.data_mut(|d| d.insert_temp(id, (now, pos)));
    }
    let Some((start, pos)) = ctx.data(|d| d.get_temp::<(f64, egui::Pos2)>(id)) else { return };
    let elapsed = now - start;
    match click_ripple_frame(elapsed) {
        Some((radius, a)) => {
            let layer = click_ripple_layer();
            ctx.move_to_top(layer);
            let painter = ctx.layer_painter(layer);
            let c = pal.primary;
            // Soft filled disc + crisp ring: stays visible on light, cream, green and black.
            painter.circle_filled(pos, radius, alpha(c, ((a as f32) * 0.40).round() as u8));
            painter.circle_stroke(pos, radius, Stroke::new(1.6_f32, alpha(c, a)));
            ctx.request_repaint();
        }
        None => {
            if !elapsed.is_nan() && (elapsed >= CLICK_RIPPLE_SECS || elapsed < 0.0) {
                ctx.data_mut(|d| d.remove::<(f64, egui::Pos2)>(id));
            }
        }
    }
}

// ------------------------------------------------------------------ top-level frame

/// Run an immediate child-viewport pass (`show_viewport_immediate`, used by the Settings
/// and Debug OS windows) while giving that window its own label text-selection state.
///
/// egui plugins live on the `Context` (shared by every viewport), and each child pass runs
/// `on_begin_pass`/`on_end_pass`. `LabelSelectionState::on_end_pass` sees that the main
/// viewport's selected labels were not visited during the child pass and clears/undoes the
/// selection — so while Settings (or Debug) was open, selecting text in the main window
/// silently stopped working. Swapping in a per-viewport saved state before the child pass
/// and swapping it back afterwards preserves the main selection *and* lets each OS window
/// keep its own selection working independently.
pub(crate) fn with_viewport_label_selection<R>(ctx: &egui::Context, viewport: egui::ViewportId, f: impl FnOnce() -> R) -> R {
    if ctx.embed_viewports() {
        return f();
    }
    type LabelSelection = egui::text_selection::LabelSelectionState;
    let Some(plugin) = ctx.plugin_opt::<LabelSelection>() else { return f() };
    let key = egui::Id::new(("tea-label-selection", viewport));
    let child = ctx.data_mut(|d| d.get_temp::<LabelSelection>(key)).unwrap_or_default();
    let root = {
        let mut guard = plugin.lock();
        std::mem::replace(&mut *guard, child)
    };
    let out = f();
    let child = {
        let mut guard = plugin.lock();
        std::mem::replace(&mut *guard, root)
    };
    ctx.data_mut(|d| d.insert_temp(key, child));
    out
}

/// Draw one frame and record its wall-clock duration in the app's startup/frame metrics.
/// Both the real eframe loop and the headless test/benchmark harnesses call this.
pub fn draw(app: &mut NativeApp, ctx: &egui::Context) {
    let t = std::time::Instant::now();
    draw_inner(app, ctx);
    app.perf.record_frame(t.elapsed());
}

fn draw_inner(app: &mut NativeApp, ctx: &egui::Context) {
    // Per-frame hit-test rects: cleared before anything is drawn this frame.
    app.catalog_row_rects.clear();
    app.catalog_action_rects.clear();
    app.plugins_tab_rects.clear();
    app.ai_change_rects.clear();
    app.diff_button_rects.clear();
    app.diff_view_rect = None;
    app.diff_tab_rect = None;
    // Dock changes requested by the chat panel header buttons are deferred to the start of
    // the next frame so this frame's layout is drawn with a single, consistent chat dock
    // (the header is drawn before the surface the chat is moving to).
    if let Some(dock) = app.pending_chat_dock.take() {
        app.set_chat_dock(dock, ctx);
    }
    // Invariant: the chat panel must stay reachable. If the sidebar is collapsed while
    // the chat is docked in it (a direct assignment that bypassed
    // `NativeApp::set_sidebar_open`, or an old persisted config), re-dock the chat to
    // the main column before drawing anything this frame.
    if app.sync_chat_dock_with_sidebar() {
        app.save_settings();
    }
    // Before this frame draws/raises any window: on a pointer press remember whether the
    // settings window was in front. On desktop settings is its own OS window: clicking the
    // main window puts main in front (and takes OS focus), so the rail gear must know the
    // pre-press front state to decide between closing settings (it was already in front)
    // and bringing it back to the front. In the embedded fallback (headless tests / backends
    // without viewports) the same question is answered from the in-window layer stack.
    if ctx.input(|i| i.pointer.any_pressed()) {
        app.settings_front_on_press = app.settings_open && settings_is_front(app, ctx);
        if !ctx.embed_viewports() {
            app.settings_window_front = false;
        }
    }
    // Used to decide whether a click this frame lands outside an already-open title-bar menu.
    let menu_was_open = app.menu_open.is_some();
    // Menus must not steal keyboard focus from the editor: egui surrenders TextEdit focus
    // on any outside click, so while a menu is open restore the last focused widget
    // (Edit → Undo / Redo / Cut / Copy / Paste / Select all rely on it).
    if app.menu_open.is_some() || app.focus_restore {
        if let Some(id) = app.last_text_focus {
            if ctx.memory(|m| m.focused()).is_none() {
                ctx.memory_mut(|m| m.request_focus(id));
            }
        }
        app.focus_restore = false;
    }
    if !app.pending_edit_keys.is_empty() {
        let events = std::mem::take(&mut app.pending_edit_keys);
        ctx.input_mut(|i| i.events.extend(events));
    }
    if app.theme_applied != Some(app.theme) {
        app.theme.palette().install(ctx);
        app.theme_applied = Some(app.theme);
    }
    while let Ok(msg) = app.rx.try_recv() {
        app.handle_msg(msg, ctx);
    }
    // Dropping image files onto the window attaches them to the composer.
    let dropped: Vec<std::path::PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect());
    for path in dropped {
        if crate::images::is_image_path(&path) && app.attach_image_file(&path, ctx) {
            app.state.toast("info", format!("{}: {}", crate::i18n::t("Image attached"), path.display()));
        }
    }
    // Retry a queued/deferred request that the sidecar rejected mid-turn-end (hooks
    // still finishing): drain again shortly until the active turn is released.
    if let Some(at) = app.drain_retry_at {
        let now = std::time::Instant::now();
        if now >= at {
            app.drain_retry_at = None;
            app.drain_queued();
        } else {
            ctx.request_repaint_after(at.saturating_duration_since(now));
        }
    }
    // Intercept OS close requests (Alt+F4 / taskbar close) when manual editor
    // edits exist. The custom title-bar close button calls
    // `request_window_close` directly for the same confirmation flow.
    if ctx.input(|i| i.viewport().close_requested()) {
        let dirty = app.dirty_file_paths();
        if !dirty.is_empty() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            if app.close_confirm.is_none() {
                app.close_confirm = Some(crate::app::CloseConfirm { intent: crate::app::CloseIntent::App, paths: dirty });
            }
            overlays::raise_window(ctx, "close-confirm");
        }
    }
    app.pump();
    // Keep the frame loop alive until an armed awaiting-turn-start latch times out, so
    // a provider that never emits `turn/started` cannot leave the composer queued forever.
    if let Some(remaining) = app.awaiting_turn_start_remaining() {
        ctx.request_repaint_after(remaining);
    }
    // Debug (DAP) worker snapshot: repaint while a launch/continue is pending.
    if app.poll_debug() {
        ctx.request_repaint_after(Duration::from_millis(80));
    }
    // Toasts dismiss themselves after a few seconds.
    if !app.state.toasts.is_empty() {
        app.state.toasts.retain(|t| t.at.elapsed() < Duration::from_secs(5));
        if !app.state.toasts.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(300));
        }
    }
    // Debounced title-bar search (runs 100 ms after the last keystroke).
    let search_due = app.search.pending && app.search.last_change.map(|t| t.elapsed() >= Duration::from_millis(100)).unwrap_or(true);
    if search_due {
        app.search.pending = false;
        app.run_search(ctx);
    }
    let changes_due = app.changes.pending && app.changes.last_change.map(|t| t.elapsed() >= Duration::from_millis(30)).unwrap_or(true);
    if changes_due {
        app.changes.pending = false;
        app.refresh_changes(ctx);
    }
    if app.search.pending || app.changes.pending {
        ctx.request_repaint_after(Duration::from_millis(45));
    }

    handle_shortcuts(app, ctx);

    let pal = app.theme.palette();
    // The main desktop surface is itself a reorderable window (`Order::Middle`), just like
    // the floating dialogs: clicking any visible part of the main UI raises it above the
    // floating windows (which stay open underneath), and clicking a floating window (or
    // opening/focusing it from an entry point) raises that window back above the main
    // surface. On desktop Settings is its own top-level OS window (see `settings::draw`),
    // so the OS window manager orders main and Settings; the embedded fallback still draws
    // Settings as an in-main `Order::Middle` layer.
    let screen = ctx.content_rect();
    let full = Rect::from_min_size(screen.min, screen.size());
    egui::Area::new(egui::Id::new("main-window")).order(egui::Order::Middle).fixed_pos(screen.min).movable(false).constrain(false).show(ctx, |ui| {
        ui.set_min_size(full.size());
        ui.painter().rect_filled(full, 0.0, pal.canvas);
        let title_rect = Rect::from_min_size(full.min, vec2(full.width(), TITLEBAR_H));
        ui.scope_builder(UiBuilder::new().max_rect(title_rect), |ui| {
            titlebar::draw(app, ui, title_rect, ctx);
        });
        let body = Rect::from_min_max(pos2(full.min.x, full.min.y + TITLEBAR_H), full.max);
        draw_body(app, ui, body, ctx);
    });

    // Independent OS debug window (eframe immediate viewport): the debug panel moved out
    // of the deleted right sidebar. Closing it only flips `debug_window_open`; the debug
    // worker thread and breakpoints stay alive and the menu can re-open it.
    if app.debug_window_open {
        let title = format!("Tea — {}", t("Debug"));
        let mut closed = false;
        let debug_viewport = egui::ViewportId::from_hash_of("tea-debug-window");
        with_viewport_label_selection(ctx, debug_viewport, || {
            ctx.show_viewport_immediate(
                debug_viewport,
                egui::ViewportBuilder::default().with_title(title).with_inner_size([340.0, 660.0]).with_min_inner_size([280.0, 360.0]).with_resizable(true),
                |ctx, _class| {
                    let pal = app.theme.palette();
                    egui::CentralPanel::default().frame(egui::Frame::new().fill(pal.sidebar)).show(ctx, |ui| {
                        crate::ui::debug::draw(app, ui, ctx);
                    });
                    crate::selection::finish_frame(ctx);
                    if ctx.input(|i| i.viewport().close_requested()) {
                        closed = true;
                    }
                },
            );
        });
        if closed {
            app.debug_window_open = false;
            ctx.request_repaint();
        }
    }

    // Dialogs opened from the settings OS window (prompt editor, Sources, catalog detail, …)
    // live in the main window's layer stack; raise them here, in the main viewport pass.
    for id in overlays::take_pending_raises(ctx) {
        ctx.move_to_top(overlays::window_layer_id(&id));
    }
    // Explicit overlay stack (lowest → highest; see `ui::overlays` module docs):
    //   1. main surface + non-blocking floating windows (Order::Middle, reorderable);
    //   2. menus/popovers and the command palette (Order::Foreground);
    //   3. blocking modals — approval/question/consent prompts, delete-chat and
    //      unsaved-changes confirmations (Order::Foreground, moved to the top and drawn
    //      last so nothing, including the palette, can cover or bypass them).
    // The command palette refuses to open/draw while a blocking modal is active
    // (`NativeApp::blocking_modal_active`).
    overlays::draw(app, ctx);
    settings::draw(app, ctx);
    trace::draw(app, ctx);
    help::draw(app, ctx);
    chat::draw_chat_menu(app, ctx);
    palette::draw(app, ctx);
    overlays::draw_blocking_modals(app, ctx);
    // A sidebar toggle executed from the command palette runs after the layout was drawn;
    // re-dock the chat now so the invariant holds by the end of this frame too.
    if app.sync_chat_dock_with_sidebar() {
        app.save_settings();
    }
    window_edges(ctx);

    // Remember the focused widget so Edit-menu commands can restore it after egui's
    // click-outside focus surrender.
    if let Some(id) = ctx.memory(|m| m.focused()) {
        app.last_text_focus = Some(id);
    }

    // Click outside an open title-bar menu closes it (clicks on the menu titles or the
    // popup are handled by the title bar / popup itself).
    if menu_was_open && app.menu_open.is_some() {
        let click = ctx.input(|i| i.pointer.any_click().then(|| i.pointer.latest_pos()).flatten());
        if let Some(p) = click {
            let on_title = app.menu_title_rects.iter().any(|(_, r)| r.contains(p));
            let on_popup = app.menu_popup_rect.map(|r| r.contains(p)).unwrap_or(false);
            if !on_title && !on_popup {
                app.menu_open = None;
            }
        }
    }

    // Clicking outside the title-bar search box / its dropdown dismisses the dropdown.
    if !app.search.hide_dropdown {
        if let (Some(box_rect), Some(dd)) = (app.search.anchor, app.search.dropdown) {
            let click = ctx.input(|i| i.pointer.any_click().then(|| i.pointer.latest_pos()).flatten());
            if let Some(p) = click {
                if !box_rect.expand(2.0).contains(p) && !dd.contains(p) {
                    app.search.hide_dropdown = true;
                }
            }
        }
    }

    // Click feedback is painted last so it floats above the main window, floating sheets,
    // dialogs, popups and menus (see `paint_click_feedback`).
    paint_click_feedback(ctx, pal);
    // Floating "Quote / Side question" action pill for the current text selection (hidden
    // while nothing is selected or a drag is still in progress).
    draw_selection_pill(app, ctx);
    // Global drag text selection: runs after every widget painted its text so it can span
    // whatever is visible in the active layer.
    crate::selection::finish_frame(ctx);
    // Right-click context menu for the current text selection (Add to conversation, Copy,
    // Side question). Drawn after the selection pass so it sees this frame's bounds.
    draw_selection_menu(app, ctx);
}

/// Floating action pill shown next to the current drag text selection: "Quote" puts the
/// selected text into the main composer as a quote block; "Side question" opens the side
/// panel with the text pre-quoted in its input. Records its rects on the app (for the
/// headless tests) and hands the pill rect to `selection` so a press on a pill button does
/// not clear the selection before the click is delivered on release.
fn draw_selection_pill(app: &mut NativeApp, ctx: &egui::Context) {
    app.selection_pill_rect = None;
    app.selection_pill_quote = None;
    app.selection_pill_side = None;
    let Some(info) = crate::selection::selection_info(ctx).filter(|i| !i.dragging) else {
        crate::selection::set_pill_rect(ctx, None);
        return;
    };
    let pal: &'static Palette = app.theme.palette();
    let screen = ctx.content_rect();
    let quote_label = t("Quote");
    let side_label = t("Side question");
    let font = FontId::proportional(11.5);
    let (qw, sw) = ctx.fonts_mut(|f| {
        (
            f.layout_no_wrap(quote_label.clone(), font.clone(), Color32::WHITE).size().x,
            f.layout_no_wrap(side_label.clone(), font.clone(), Color32::WHITE).size().x,
        )
    });
    let btn_pad_x = 10.0;
    let btn_h = 24.0;
    let pad = 4.0;
    let gap = 4.0;
    let pill_w = pad * 2.0 + (qw + 2.0 * btn_pad_x) + gap + (sw + 2.0 * btn_pad_x);
    let pill_h = pad * 2.0 + btn_h;
    // Anchor beside the drag end on the side away from the selected text (a drag that ends
    // to the right of where it began puts the pill to the right, and vice versa), so the
    // pill never covers the selection. Fall back to centred below the end when that side
    // has no room, flip above when the bottom would clip, and clamp into the window.
    let mut x = if info.anchor.x >= info.start.x { info.anchor.x + 8.0 } else { info.anchor.x - pill_w - 8.0 };
    if x + pill_w > screen.right() - 6.0 || x < screen.left() + 6.0 {
        x = info.anchor.x - pill_w * 0.5;
    }
    let mut y = info.anchor.y + 10.0;
    if y + pill_h > screen.bottom() - 6.0 {
        y = info.anchor.y - pill_h - 10.0;
    }
    x = x.clamp(screen.left() + 6.0, (screen.right() - pill_w - 6.0).max(screen.left() + 6.0));
    y = y.clamp(screen.top() + 6.0, (screen.bottom() - pill_h - 6.0).max(screen.top() + 6.0));
    let mut action: Option<&'static str> = None;
    let card = egui::Area::new(egui::Id::new("selection-action-pill"))
        .order(egui::Order::Foreground)
        .fixed_pos(pos2(x, y))
        .movable(false)
        .constrain(false)
        .show(ctx, |ui| {
            let (card, _) = ui.allocate_exact_size(vec2(pill_w, pill_h), Sense::hover());
            let painter = ui.painter();
            painter.rect_filled(card, CornerRadius::same(10), pal.surface);
            painter.rect_stroke(card, CornerRadius::same(10), Stroke::new(1.0_f32, pal.border_strong), egui::StrokeKind::Inside);
            let q_rect = Rect::from_min_size(pos2(card.left() + pad, card.top() + pad), vec2(qw + 2.0 * btn_pad_x, btn_h));
            let s_rect = Rect::from_min_size(pos2(q_rect.right() + gap, card.top() + pad), vec2(sw + 2.0 * btn_pad_x, btn_h));
            let q_resp = ui.interact(q_rect, ui.id().with("pill-quote"), Sense::click());
            let s_resp = ui.interact(s_rect, ui.id().with("pill-side"), Sense::click());
            for (rect, label, resp, kind) in [(q_rect, &quote_label, &q_resp, Btn::Soft), (s_rect, &side_label, &s_resp, Btn::Ghost)] {
                let state = if resp.is_pointer_button_down_on() {
                    BtnState::Pressed
                } else if resp.hovered() {
                    BtnState::Hover
                } else {
                    BtnState::Idle
                };
                let (fill, fg, border) = btn_colors_for(pal, kind, state);
                painter.rect_filled(rect, CornerRadius::same(7), fill);
                if border.a() > 0 {
                    painter.rect_stroke(rect, CornerRadius::same(7), Stroke::new(1.0_f32, border), egui::StrokeKind::Inside);
                }
                painter.text(rect.center(), Align2::CENTER_CENTER, label, font.clone(), fg);
                if resp.hovered() || resp.is_pointer_button_down_on() {
                    ctx.set_cursor_icon(CursorIcon::PointingHand);
                }
            }
            accessible_button(&q_resp, quote_label.clone());
            accessible_button(&s_resp, side_label.clone());
            app.selection_pill_rect = Some(card);
            app.selection_pill_quote = Some(q_rect);
            app.selection_pill_side = Some(s_rect);
            if q_resp.clicked() {
                action = Some("quote");
            }
            if s_resp.clicked() {
                action = Some("side");
            }
            card
        })
        .inner;
    crate::selection::set_pill_rect(ctx, Some(card.expand(2.0)));
    match action {
        Some("quote") => {
            app.quote_to_composer(&info.text, ctx);
            crate::selection::clear_selection_public(ctx);
        }
        Some("side") => {
            app.open_side_question(Some(&info.text), ctx);
            crate::selection::clear_selection_public(ctx);
        }
        _ => {}
    }
}

/// Right-click context menu for the current text selection: "Add to conversation" puts
/// the selected text into the main composer as a quote, "Copy" writes it to the system
/// clipboard, "Side question" opens the side panel pre-quoted. Opens only when the
/// right-click lands on the highlighted selection.
fn draw_selection_menu(app: &mut NativeApp, ctx: &egui::Context) {
    app.selection_menu_rect = None;
    app.selection_menu_hits.clear();
    let screen = ctx.content_rect();
    let right = ctx.input(|i| if i.pointer.secondary_clicked() { i.pointer.interact_pos().or(i.pointer.latest_pos()) } else { None });
    if let Some(pos) = right {
        if !app.blocking_modal_active() {
            if let Some(info) = crate::selection::selection_info(ctx).filter(|i| !i.dragging) {
                if info.bounds.expand(6.0).contains(pos) {
                    app.selection_menu = Some(crate::app::SelectionContextMenu { x: pos.x, y: pos.y, text: info.text, opened_at: ctx.input(|i| i.time) });
                    app.chat_menu = None;
                    app.session_menu = None;
                    app.rail_menu = None;
                }
            }
        }
    }
    let Some(menu) = app.selection_menu.clone() else { return };
    let pal = app.theme.palette();
    let entries = [
        ("selection_menu_add", "selection:add", "Add to conversation"),
        ("selection_menu_copy", "selection:copy", "Copy"),
        ("selection_menu_side", "selection:side", "Side question"),
    ];
    let menu_w = 196.0f32;
    let row_h = 26.0f32;
    let menu_h = 10.0 + entries.len() as f32 * row_h;
    let pos = pos2(menu.x.clamp(8.0, (screen.right() - menu_w - 8.0).max(8.0)), menu.y.clamp(8.0, (screen.bottom() - menu_h - 8.0).max(8.0)));
    let mut action: Option<&'static str> = None;
    let area = egui::Area::new(egui::Id::new("selection-context-menu")).order(egui::Order::Foreground).fixed_pos(pos).show(ctx, |ui| {
        egui::Frame::new()
            .fill(pal.surface)
            .stroke(Stroke::new(1.0_f32, pal.border))
            .corner_radius(CornerRadius::same(crate::ui::R_LG))
            .inner_margin(Margin::same(5))
            .shadow(egui::Shadow { offset: [0, 8], blur: 24, spread: 0, color: pal.shadow_color() })
            .show(ui, |ui| {
                ui.set_width(menu_w - 10.0);
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                    for (hit_key, action_key, label_key) in entries {
                        let states = row_button_states(pal, pal.text);
                        let row_w = ui.available_width();
                        let label = t(label_key);
                        let resp = state_button(ui, true, pal.muted, states, |ui| {
                            let b = egui::Button::new(RichText::new(&label).size(12.0)).corner_radius(CornerRadius::same(6)).min_size(vec2(row_w, row_h));
                            ui.add(b)
                        });
                        accessible_button(&resp, &label);
                        app.selection_menu_hits.push((hit_key.to_string(), resp.rect));
                        if resp.clicked() {
                            action = Some(action_key);
                        }
                    }
                });
            });
    });
    app.selection_menu_rect = Some(area.response.rect);
    let click = ctx.input(|i| if i.pointer.any_click() { i.pointer.interact_pos() } else { None });
    let inside = area.response.rect.contains(click.unwrap_or(pos2(-1.0, -1.0)));
    let opened_now = (ctx.input(|i| i.time) - menu.opened_at).abs() < 1e-6;
    let escape = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    match action {
        Some("selection:add") => {
            app.quote_to_composer(&menu.text, ctx);
            crate::selection::clear_selection_public(ctx);
            app.selection_menu = None;
        }
        Some("selection:copy") => {
            ctx.copy_text(menu.text.clone());
            app.selection_menu = None;
        }
        Some("selection:side") => {
            app.open_side_question(Some(&menu.text), ctx);
            crate::selection::clear_selection_public(ctx);
            app.selection_menu = None;
        }
        _ => {
            if escape || (click.is_some() && !inside && !opened_now) {
                app.selection_menu = None;
            }
        }
    }
}

/// Scroll source for Tea's scroll areas: mouse wheel and scroll bars only. Dragging the
/// content with the primary button is reserved for global text selection (`selection`).
pub fn wheel_scroll() -> egui::containers::scroll_area::ScrollSource {
    egui::containers::scroll_area::ScrollSource::MOUSE_WHEEL | egui::containers::scroll_area::ScrollSource::SCROLL_BAR
}

/// Boolean snapshot of the global shortcuts whose key events were consumed this frame
/// (see [`take_hotkeys`]).
#[derive(Clone, Copy, Debug, Default)]
struct Hotkeys {
    quick_open: bool,        // Ctrl+P
    command_palette: bool,   // Ctrl+Shift+P
    quick_symbol: bool,      // Ctrl+Shift+O
    find_in_files: bool,     // Ctrl+Shift+F
    problems: bool,          // Ctrl+Shift+M
    save: bool,              // Ctrl+S
    new_chat: bool,          // Ctrl+N
    close_tab: bool,         // Ctrl+W
    next_tab: bool,          // Ctrl+Tab
    prev_tab: bool,          // Ctrl+Shift+Tab
    toggle_sidebar: bool,    // Ctrl+B
    open_files: bool,        // Ctrl+Shift+E / Alt+1
    external_terminal: bool, // Ctrl+` / Alt+F12
    settings: bool,          // Ctrl+, / Ctrl+Alt+S
    build: bool,             // Ctrl+Shift+B / Ctrl+F9
    run: bool,               // Shift+F10
    dbg_continue: bool,      // F5 / F9
    dbg_stop: bool,          // Shift+F5 / Ctrl+F2
    dbg_next: bool,          // F10 / F8
    dbg_step_in: bool,       // F11 / F7
    dbg_step_out: bool,      // Shift+F11 / Shift+F8
    escape: bool,            // Esc (unless the search box owns it)
}

/// Remove and report `Key` press events whose modifiers match `wanted` **exactly**
/// (Shift/Alt must match too; `Modifiers::COMMAND` still means Ctrl on Windows/Linux and
/// Cmd on macOS). egui's own `InputState::consume_key` uses `matches_logically`, which
/// ignores extra Shift/Alt — with it plain `F5` would swallow `Shift+F5` and `Ctrl+B`
/// would swallow `Ctrl+Shift+B`, so every Tea binding goes through this exact matcher.
fn consume_key_exact(events: &mut Vec<egui::Event>, wanted: Modifiers, key: Key) -> bool {
    let mut hit = false;
    events.retain(|ev| {
        let matched = matches!(
            ev,
            egui::Event::Key { key: k, pressed: true, modifiers: m, .. } if *k == key && m.matches_exact(wanted)
        );
        hit |= matched;
        !matched
    });
    hit
}

/// Consume this frame's global shortcut key events from `events` and report which were
/// pressed. Pure over the event queue so unit tests can exercise the whole mapping
/// without a window. Modifiers are exact: `Ctrl+B`/`Ctrl+Shift+B`, `F5`/`Shift+F5`,
/// `F10`/`Shift+F10`, `Ctrl+Tab`/`Ctrl+Shift+Tab`, etc. never trigger each other.
fn take_hotkeys(events: &mut Vec<egui::Event>, escape_allowed: bool) -> Hotkeys {
    let cmd = Modifiers::COMMAND;
    let shift = Modifiers::SHIFT;
    let alt = Modifiers::ALT;
    let cmd_shift = Modifiers::COMMAND.plus(Modifiers::SHIFT);
    let cmd_alt = Modifiers::COMMAND.plus(Modifiers::ALT);
    // Alt+1 also reaches egui as a modifier-less `Event::Text` (Windows delivers the combo
    // as WM_SYSKEYDOWN + WM_SYSCHAR, and egui-winit only suppresses text for Ctrl/Cmd).
    // Drop that frame's text events so the Files-view shortcut never types into a field.
    let open_files_alt = consume_key_exact(events, alt, Key::Num1);
    if open_files_alt {
        events.retain(|ev| !matches!(ev, egui::Event::Text(_)));
    }
    Hotkeys {
        quick_open: consume_key_exact(events, cmd, Key::P),
        command_palette: consume_key_exact(events, cmd_shift, Key::P),
        quick_symbol: consume_key_exact(events, cmd_shift, Key::O),
        find_in_files: consume_key_exact(events, cmd_shift, Key::F),
        problems: consume_key_exact(events, cmd_shift, Key::M),
        save: consume_key_exact(events, cmd, Key::S),
        new_chat: consume_key_exact(events, cmd, Key::N),
        close_tab: consume_key_exact(events, cmd, Key::W),
        // Ctrl+Tab / Ctrl+Shift+Tab: VS Code binds the physical Ctrl+Tab on every OS (on
        // macOS Cmd+Tab belongs to the OS app switcher), so also accept the bare-CTRL shape.
        next_tab: consume_key_exact(events, cmd, Key::Tab) || consume_key_exact(events, Modifiers::CTRL, Key::Tab),
        prev_tab: consume_key_exact(events, cmd_shift, Key::Tab) || consume_key_exact(events, Modifiers::CTRL.plus(Modifiers::SHIFT), Key::Tab),
        toggle_sidebar: consume_key_exact(events, cmd, Key::B),
        open_files: consume_key_exact(events, cmd_shift, Key::E) || open_files_alt,
        external_terminal: consume_key_exact(events, cmd, Key::Backtick) || consume_key_exact(events, alt, Key::F12),
        settings: consume_key_exact(events, cmd, Key::Comma) || consume_key_exact(events, cmd_alt, Key::S),
        build: consume_key_exact(events, cmd_shift, Key::B) || consume_key_exact(events, cmd, Key::F9),
        run: consume_key_exact(events, shift, Key::F10),
        // Debug: VS Code F-keys and the RustRover (JetBrains) aliases feed the same
        // start/stop/step state machine (`debug_shortcut`).
        dbg_continue: consume_key_exact(events, Modifiers::NONE, Key::F5) || consume_key_exact(events, Modifiers::NONE, Key::F9),
        dbg_stop: consume_key_exact(events, shift, Key::F5) || consume_key_exact(events, cmd, Key::F2),
        dbg_next: consume_key_exact(events, Modifiers::NONE, Key::F10) || consume_key_exact(events, Modifiers::NONE, Key::F8),
        dbg_step_in: consume_key_exact(events, Modifiers::NONE, Key::F11) || consume_key_exact(events, Modifiers::NONE, Key::F7),
        dbg_step_out: consume_key_exact(events, shift, Key::F11) || consume_key_exact(events, shift, Key::F8),
        escape: escape_allowed && consume_key_exact(events, Modifiers::NONE, Key::Escape),
    }
}

/// Global keyboard shortcuts: **VS Code defaults first, RustRover (JetBrains) aliases
/// second — and only for features Tea actually has.** Keys for missing features are
/// deliberately left unbound so they keep their native meaning (no Ctrl+F / Ctrl+H
/// in-file find & replace, Ctrl+G go-to-line, Ctrl+Shift+A action search, Ctrl+D
/// multi-cursor, Ctrl+/ comment, Alt+Enter quick fix, Shift+F6 / F2 rename, Ctrl+Space
/// completion, Ctrl+Shift+K delete line, Ctrl+K chords).
///
/// | Keys | Action |
/// |---|---|
/// | Ctrl+P | Go to file (title-bar search, Files scope) |
/// | Ctrl+Shift+P | Command palette |
/// | Ctrl+Shift+O | Go to symbol |
/// | Ctrl+Shift+F | Find in files (content search) |
/// | Ctrl+Shift+M | Problems |
/// | Ctrl+S | Save active file |
/// | Ctrl+N | New chat |
/// | Ctrl+W | Close active tab (never the chat/agent tab) |
/// | Ctrl+Tab / Ctrl+Shift+Tab | Next / previous tab (wraps) |
/// | Ctrl+B | Toggle sidebar |
/// | Ctrl+Shift+E / Alt+1 | Files view |
/// | Ctrl+Backtick / Alt+F12 | External terminal |
/// | Ctrl+, / Ctrl+Alt+S | Settings (toggle) |
/// | Ctrl+Shift+B / Ctrl+F9 | Compile (project Build) |
/// | Shift+F10 | Run (project Run) |
/// | F5 / F9 | Start / continue debugging |
/// | Shift+F5 / Ctrl+F2 | Stop debugging |
/// | F10 / F8 | Step over |
/// | F11 / F7 | Step into |
/// | Shift+F11 / Shift+F8 | Step out |
/// | Esc | Dismiss popup/dialog or stop the running turn |
/// | Ctrl+Z, Ctrl+Y / Ctrl+Shift+Z | Undo / redo — native egui `TextEdit`, never intercepted here |
///
/// Plain text-editing keys (Ctrl+C/V/X/A/Z/Y, Tab, Shift+Tab, typed characters) are never
/// touched. Every shortcut except Esc is suspended while a blocking modal is open; the
/// menu labels in `ui::menu::entries` mirror this table.
fn handle_shortcuts(app: &mut NativeApp, ctx: &egui::Context) {
    // Global shortcuts are suspended only while a blocking modal is open (the fail-closed
    // approval/question/consent prompts and the delete-chat / unsaved-changes
    // confirmations). Floating dialogs/editors/detail windows are non-modal: they can stay
    // open while the main UI keeps working.
    let modal_open = app.blocking_modal_active();
    let search_focused = app.search.focused || app.search.box_id.map(|id| ctx.memory(|memory| memory.has_focus(id))).unwrap_or(false);
    // A focused search box owns Escape so Enter/Escape don't dismiss the
    // dropdown through two competing handlers. Open modal prompts take precedence, and the
    // command palette floats above the search box, so it owns Escape while open too.
    let search_owns_escape = search_focused && !modal_open && app.cmd_palette.is_none();
    let escape_allowed = !search_owns_escape;
    let h = ctx.input_mut(|i| take_hotkeys(&mut i.events, escape_allowed));
    if h.escape {
        dispatch_escape(app, ctx);
    }
    if modal_open {
        return;
    }
    // Ctrl+Tab / Ctrl+Shift+Tab: egui's focus manager scans the raw Tab event at frame
    // start (before `handle_shortcuts`) and schedules a focus move; cancel it so the
    // shortcut only cycles Tea tabs and never shifts widget focus.
    if h.next_tab || h.prev_tab {
        ctx.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
        cycle_tab(app, h.next_tab);
    }
    if h.new_chat {
        app.new_chat();
    }
    if h.close_tab {
        let id = if app.file_mode_split() {
            // Split mode: Ctrl+W closes the right-hand file pane (never the chat).
            app.split_file.as_ref().map(|p| format!("file:{p}")).filter(|id| app.tabs.iter().any(|t| t.id == id.as_str()))
        } else {
            let id = app.active_tab.clone();
            (id != "agent" && app.tabs.iter().any(|t| t.id == id)).then_some(id)
        };
        if let Some(id) = id {
            app.close_tab(&id);
        }
    }
    if h.settings {
        toggle_settings(app, ctx);
    }
    if h.command_palette {
        palette::open(app, ctx);
    }
    // Ctrl+P (go to file), Ctrl+Shift+O (go to symbol) and Ctrl+Shift+F (find) all focus
    // the same command box but restrict its visible/navigable result scope.
    if h.quick_open || h.quick_symbol || h.find_in_files {
        app.search.scope = if h.quick_open {
            crate::app::SearchScope::Files
        } else if h.quick_symbol {
            crate::app::SearchScope::Symbols
        } else {
            crate::app::SearchScope::Content
        };
        app.search.focus = true;
        app.search.hide_dropdown = false;
        app.search.active = 0;
    }
    if h.problems {
        toggle_problems(app, ctx);
    }
    if h.save {
        app.save_active_file();
    }
    if h.toggle_sidebar {
        app.set_sidebar_open(!app.sidebar_open, ctx);
    }
    if h.open_files {
        sidebar::select_view(app, crate::app::LeftView::Files, ctx);
    }
    if h.external_terminal {
        app.open_external_terminal();
    }
    if h.build {
        app.run_project_action(crate::app::ProjectAction::Build);
    }
    if h.run {
        app.run_project_action(crate::app::ProjectAction::Run);
    }
    if h.dbg_continue || h.dbg_stop || h.dbg_next || h.dbg_step_in || h.dbg_step_out {
        debug_shortcut(app, h.dbg_continue, h.dbg_stop, h.dbg_next, h.dbg_step_in, h.dbg_step_out);
    }
}

/// The single ordered Escape dispatcher for the main window: walks the overlay stack from
/// the topmost overlay down to the main surface and handles Esc with exactly one action.
/// Order (topmost first):
///
/// 1. fail-closed pending prompts (approval / question / consent): Esc is swallowed and
///    changes nothing — they require an explicit decision;
/// 2. delete-chat, unsaved-changes and undo confirmation: Esc dismisses only the
///    confirmation (never a running turn underneath);
/// 3. the command palette;
/// 4. in-progress drags: chat dock drag and activity-rail drag (cancelled; the later
///    pointer release is ignored);
/// 5. transient menus / popovers (chat dock menu, title-bar menu, composer popovers,
///    session menu, rail menu);
/// 6. non-blocking floating editors/dialogs (task diff, task steer, provider editor, item
///    editor, fork/rewind, prompt editor, skill/plugin detail, dialog, Help);
/// 7. the Settings window, only when it is live and in front of the main window;
/// 8. the main window itself: cancel an awaiting-start latch, stop a running turn, or
///    drain the queue.
///
/// The settings OS window consumes Esc in its own viewport (`ui::settings::draw_window`);
/// the title-bar search box keeps owning Esc while focused (`handle_shortcuts` skips
/// `take_hotkeys` for it).
fn dispatch_escape(app: &mut NativeApp, ctx: &egui::Context) {
    // 1. Fail-closed pending prompts cannot be dismissed with Esc and must not let Esc
    //    reach anything underneath.
    if !app.state.pending_approvals.is_empty() || !app.state.pending_questions.is_empty() || !app.state.pending_consents.is_empty() {
        return;
    }
    // 2. Blocking confirmations: dismiss only the confirmation itself.
    if app.delete_session_confirm.is_some() {
        app.cancel_delete_session();
        return;
    }
    if app.close_confirm.take().is_some() || app.revert_confirm.take().is_some() {
        return;
    }
    // 3. Command palette: it floats above the non-blocking UI.
    if app.cmd_palette.is_some() {
        palette::close(app);
        return;
    }
    // 4. Cancel in-progress pointer drags; the later pointer release is ignored by the
    //    chat-dock and rail drag handlers.
    if app.chat_drag.take().is_some() {
        return;
    }
    if app.rail_drag.take().is_some() {
        ctx.request_repaint();
        return;
    }
    // 5. Transient menus / popovers.
    if app.chat_menu.take().is_some() {
        return;
    }
    if app.menu_open.take().is_some() {
        return;
    }
    if app.model_popup
        || app.ws_popup
        || app.ctx_popup
        || app.subagent_popup
        || app.policy_popup
        || app.session_menu.is_some()
        || app.rail_menu.is_some()
        || app.catalog_menu.is_some()
    {
        app.model_popup = false;
        app.ws_popup = false;
        app.ctx_popup = false;
        app.subagent_popup = false;
        app.policy_popup = false;
        app.session_menu = None;
        app.rail_menu = None;
        app.catalog_menu = None;
        return;
    }
    // 6. Non-blocking floating editors / dialogs.
    if app.task_diff.take().is_some() {
        return;
    }
    if app.task_steer.take().is_some() {
        return;
    }
    if app.profile_draft.take().is_some() {
        // The provider editor guarantees no partial data was saved.
        return;
    }
    if app.item_modal.take().is_some() {
        return;
    }
    if app.branch_dialog.take().is_some() {
        return;
    }
    if app.prompt_draft.take().is_some() {
        return;
    }
    if app.skills.detail.take().is_some() || app.plugins.detail.take().is_some() {
        app.plugins.detail = None;
        return;
    }
    if app.dialog.take().is_some() {
        return;
    }
    if crate::ui::help::is_open(ctx) {
        crate::ui::help::close(ctx);
        return;
    }
    // 7. Settings: only when its window is live and in front of the main window. A buried
    //    Settings window must not swallow Esc aimed at the main window.
    if settings_escape_closes(app, ctx) {
        settings::close_settings(app, ctx);
        return;
    }
    // 8. Main window: cancel an armed prompt still waiting for `turn/started` (tell the
    //    sidecar to cancel, release the soft latch so the composer/queue are usable again,
    //    and let a queued message proceed), stop a running turn, or send the next queued
    //    message when idle.
    if app.awaiting_turn_start && !app.connecting {
        if app.rpc.is_some() {
            app.cancel_turn();
        }
        app.clear_awaiting_turn_start();
        app.drain_queued();
        return;
    }
    if (app.state.is_busy() || app.is_compacting()) && !app.connecting {
        app.cancel_turn();
        return;
    }
    if !app.queued_prompts.is_empty() {
        app.drain_queued();
    }
}

/// Does Esc pressed in the main window close Settings? Only when Settings is actually
/// live and in front: in the embedded fallback the settings sheet must be the top-most
/// in-main Middle layer (`window_is_front`), and on desktop the settings OS window must be
/// live (`settings::window_live`) and hold OS focus/front status (`settings_window_front`).
fn settings_escape_closes(app: &NativeApp, ctx: &egui::Context) -> bool {
    if !app.settings_open || !settings_is_front(app, ctx) {
        return false;
    }
    ctx.embed_viewports() || settings::window_live(ctx)
}

/// Ctrl+, / Ctrl+Alt+S: toggle the settings window; when it is already open but not in
/// front, bring it to the front instead of closing it.
fn toggle_settings(app: &mut NativeApp, ctx: &egui::Context) {
    if app.settings_open && settings_is_front(app, ctx) {
        app.settings_open = false;
    } else {
        if !app.settings_open {
            app.settings_page = crate::app::SettingsPage::Appearance;
            app.settings_window_pos = None;
        }
        app.settings_open = true;
        app.refresh_profiles();
        app.refresh_trust();
        overlays::raise_window(ctx, "settings");
    }
}

/// Is the settings window the front-most of the main/settings pair? On desktop the settings
/// window is a separate top-level OS window, so its own focus/click state decides; in the
/// embedded fallback settings is an in-main `Order::Middle` layer raised above the main
/// surface, so the layer stack decides.
fn settings_is_front(app: &NativeApp, ctx: &egui::Context) -> bool {
    if ctx.embed_viewports() {
        overlays::window_is_front(app, ctx, "settings")
    } else {
        app.settings_window_front
    }
}

/// Index Ctrl+Tab (forward) / Ctrl+Shift+Tab (backward) lands on among `len` tabs, given
/// the active tab's `current` index (`None` when the active id is stale); wraps around.
/// `None` means "stay put" (fewer than two tabs).
fn cycled_tab_index(len: usize, current: Option<usize>, forward: bool) -> Option<usize> {
    if len <= 1 {
        return None;
    }
    Some(match (current, forward) {
        (Some(i), true) => (i + 1) % len,
        (Some(i), false) => (i + len - 1) % len,
        (None, true) => 0,
        (None, false) => len - 1,
    })
}

/// Ctrl+Tab / Ctrl+Shift+Tab: switch `app.active_tab` to the next / previous tab. In
/// split mode the chat has no tab; the cycle runs over the open file tabs and swaps the
/// right-hand file pane (`app.split_file`).
fn cycle_tab(app: &mut NativeApp, forward: bool) {
    if app.file_mode_split() {
        let files: Vec<(String, String)> =
            app.tabs.iter().filter(|t| t.kind == crate::app::TabKind::File).filter_map(|t| t.path.clone().map(|p| (t.id.clone(), p))).collect();
        if files.is_empty() {
            return;
        }
        let cur = files.iter().position(|(_, p)| app.split_file.as_deref() == Some(p.as_str()));
        let next = if files.len() == 1 { cur.is_none().then_some(0) } else { cycled_tab_index(files.len(), cur, forward) };
        if let Some(next) = next {
            let id = files[next].0.clone();
            app.set_active_tab(&id);
        }
        return;
    }
    let cur = app.tabs.iter().position(|t| t.id == app.active_tab);
    let Some(next) = cycled_tab_index(app.tabs.len(), cur, forward) else { return };
    let id = app.tabs[next].id.clone();
    app.set_active_tab(&id);
}

/// F5 / Shift+F5 / F10 / F11 / Shift+F11 (VS Code) and F9 / Ctrl+F2 / F8 / F7 / Shift+F8
/// (RustRover aliases) — start/continue, stop, next, step in, step out. Keyed off the
/// active debug session state. Shared with the Run menu.
pub(crate) fn debug_shortcut(app: &mut NativeApp, f5: bool, stop: bool, next: bool, step_in: bool, step_out: bool) {
    let state = app.debug_state.get("state").and_then(|v| v.as_str()).unwrap_or("idle").to_string();
    let has = app.debug_state.get("active_id").and_then(|v| v.as_str()).is_some();
    if f5 {
        if has && state == "stopped" {
            app.debug_action("continue", None);
        } else if !has || state == "exited" {
            app.debug_launch();
        }
    }
    if stop && has {
        let sid = app.debug_active_session();
        app.debug_action("terminate", sid);
    }
    if state == "stopped" {
        if next {
            app.debug_action("next", None);
        }
        if step_in {
            app.debug_action("step_in", None);
        }
        if step_out {
            app.debug_action("step_out", None);
        }
    }
}

/// Pointer position while the widget `handle_id` is being dragged (egui computes the drag
/// state at the start of the frame). Splitter drags read this BEFORE laying out the frame
/// so the boundary follows the cursor 1:1 in the same frame, instead of applying a
/// one-frame-late `drag_delta` after the old layout has already been drawn. Also keeps
/// repainting at display rate while the drag is active so fast mouse moves stay in sync.
pub(crate) fn dragging_pointer(ctx: &egui::Context, handle_id: egui::Id) -> Option<egui::Pos2> {
    if ctx.is_being_dragged(handle_id) {
        ctx.request_repaint();
        ctx.input(|i| i.pointer.latest_pos().or_else(|| i.pointer.interact_pos()))
    } else {
        None
    }
}

/// Ctrl+Shift+M / Run → Problems…: toggle the Problems dialog.
pub fn toggle_problems(app: &mut NativeApp, ctx: &egui::Context) {
    use crate::app::{ActivityTab, Dialog};
    if app.dialog == Some(Dialog::Problems) {
        if overlays::window_is_front(app, ctx, "dialog-problems") {
            app.dialog = None;
        } else {
            // Open but covered by the main window / another window: bring it back to front.
            overlays::raise_window(ctx, "dialog-problems");
        }
    } else {
        app.dialog = Some(Dialog::Problems);
        app.dialog_tab = ActivityTab::Problems;
        overlays::raise_window(ctx, "dialog-problems");
    }
}

// ------------------------------------------------------------------ sidebar sash (VS Code-style)
//
// VS Code's SplitView gives the sidebar view `snap: true`: dragging its sash (the seam
// between the sidebar and the editor) right widens the sidebar, and dragging it far enough
// left snaps the sidebar shut; the sash then sits on the activity bar's edge, and dragging
// it right again pulls the sidebar back out (showing the last-opened view). The same gesture
// works here, with the sash kept as a persistent ±4 px grab band at the sidebar boundary
// (at the rail's right edge while collapsed) and a small three-dot grip painted on the seam.

/// Sidebar width bounds (logical px): the narrowest expanded sidebar, the widest one
/// (further capped by the window width in `draw_body`), and the width a double-click on the
/// sash restores.
const SIDE_MIN_W: f32 = 184.0;
/// The sidebar can grow far past the old 360 px cap — up to 75% of the body width while
/// always leaving at least this much room for the main chat/editor column. This lets the
/// sash be dragged past the middle of the window (user request) while keeping the main
/// pane usable.
const MAIN_MIN_W: f32 = 320.0;

/// Maximum sidebar width for a body of `avail` points beside the activity rail.
fn sidebar_max_width(avail: f32, rail_w: f32) -> f32 {
    let by_main = (avail - rail_w - MAIN_MIN_W).max(SIDE_MIN_W);
    let by_share = (avail * 0.75).max(SIDE_MIN_W);
    by_main.min(by_share).max(SIDE_MIN_W)
}
const SIDE_DEFAULT_W: f32 = 240.0;
/// Pointer distance (px from the activity rail's right edge, i.e. the sidebar's left edge)
/// below which dragging an open sidebar's sash snaps the sidebar shut.
const SIDE_COLLAPSE_AT: f32 = 120.0;
/// Pointer distance past the rail's right edge a collapsed sidebar's sash must be dragged
/// before the sidebar pulls back open (at `SIDE_MIN_W`, showing the last-opened view).
const SIDE_OPEN_DRAG_AT: f32 = 24.0;
/// Press positions at or beyond this distance from the rail's right edge belong to the sash
/// of an open sidebar (which sits `SIDE_MIN_W` or more px from the rail); closer ones are
/// the collapsed sash parked on the rail edge. Picks the drag threshold once per drag.
const SIDE_OPEN_ORIGIN_AT: f32 = SIDE_MIN_W / 2.0;
/// Half-width of the sash's invisible grab band around the seam, and the vertical pitch
/// (px) between the three grip dots painted on the seam.
const SASH_GRAB_HALF: f32 = 4.0;
const SASH_GRIP_PITCH: f32 = 4.0;

/// Whether the current sash drag began with the sidebar open. egui keeps the pointer's
/// `press_origin` fixed for the whole drag: an open sidebar's sash sits `SIDE_MIN_W` (184)
/// or more px right of the rail edge, while the collapsed sash is parked on the rail edge
/// (0 ± 4 px), so [`SIDE_OPEN_ORIGIN_AT`] (92 px) separates the two cleanly even after the
/// sidebar has collapsed or re-opened mid-drag. Falls back to the live state when egui has
/// no press origin.
fn sash_drag_started_open(press_dx_from_rail: Option<f32>, fallback_open: bool) -> bool {
    press_dx_from_rail.map_or(fallback_open, |dx| dx >= SIDE_OPEN_ORIGIN_AT)
}

/// Next `(open, width)` of the sidebar for an in-flight sash drag.
///
/// `intended` is the pointer's distance from the sidebar's left edge (the rail's right
/// edge) and `width` the current width — when the result is collapsed, `width` is returned
/// untouched so the last expanded width survives for the rail icon, Ctrl+B, a double-click
/// or the next pull out from the rail edge. One drag keeps the threshold it started with:
/// a drag that began with the sidebar open snaps it shut below [`SIDE_COLLAPSE_AT`] (and
/// re-opens it once the pointer crosses back over that threshold), while a drag that began
/// with it collapsed pulls it open past [`SIDE_OPEN_DRAG_AT`]. Mixing the two thresholds
/// inside one drag would make the sidebar oscillate while the pointer rests between them.
/// Whenever the sidebar is open its width is clamped to `min_w..=max_w`, so a pull-out
/// opens at `min_w` and widens only once the pointer passes `min_w`.
fn sash_drag_state(started_open: bool, width: f32, intended: f32, min_w: f32, max_w: f32) -> (bool, f32) {
    let max_w = max_w.max(min_w);
    let open = if started_open { intended >= SIDE_COLLAPSE_AT } else { intended > SIDE_OPEN_DRAG_AT };
    if open {
        (true, intended.clamp(min_w, max_w))
    } else {
        (false, width)
    }
}

/// Paint the sidebar sash in VS Code style. The 1 px hairline seam is already drawn by the
/// rail (collapsed, on the rail's right edge) and by the sidebar's right border (open); on
/// top of it this adds the grip: three small vertical dots at the vertical middle of
/// `body`, shown in both states so the seam reads as draggable. While hovered, pressed or
/// dragged (`hot`) the seam strengthens to a 2 px `pal.primary` bar and the dots are punched
/// out in `pal.surface` so they stay legible on the accent.
fn paint_sidebar_sash(painter: &egui::Painter, pal: &Palette, boundary_x: f32, body: Rect, hot: bool) {
    // Both the rail hairline and the sidebar border fill the pixel column
    // [boundary_x - 1, boundary_x], so the seam centre sits half a pixel inside its edge.
    let seam_x = boundary_x - 0.5;
    let cy = body.center().y;
    let (colour, radius) = if hot {
        let bar = Rect::from_min_max(pos2(seam_x - 1.0, body.top()), pos2(seam_x + 1.0, body.bottom()));
        painter.rect_filled(bar, 0.0, pal.primary);
        (pal.surface, 1.5)
    } else {
        (pal.muted, 1.25)
    };
    for k in -1..=1 {
        painter.circle_filled(pos2(seam_x, cy + k as f32 * SASH_GRIP_PITCH), radius, colour);
    }
}

// ------------------------------------------------------------------ draggable chat dock
//
// The chat can live in the main column (default), be docked at the bottom of the left
// sidebar, or float as a movable/resizable panel. A drag grip (main top bar, sidebar panel
// header, floating header) starts a drag whose drop zones are painted over the body:
// left sidebar column -> Sidebar, remaining main area -> Main, bottom strip -> Float.
// Releasing over a zone docks the chat there; Esc cancels the drag.

/// Height of the docked chat panel's header row (sidebar / floating), matching the main topbar.
pub const CHAT_HEADER_H: f32 = 48.0;
/// Height of the bottom "Float" drop strip shown while a chat drag is in progress.
const CHAT_FLOAT_STRIP_H: f32 = 72.0;
/// Width of the left sidebar drop zone when the sidebar itself is collapsed.
const CHAT_SIDEBAR_ZONE_W: f32 = 260.0;
/// Splitter thickness between the sidebar view and the chat panel docked below it.
const CHAT_SPLIT_SASH_H: f32 = 6.0;
/// Minimum height of either half of the sidebar/chat vertical split.
const CHAT_SPLIT_MIN_H: f32 = 160.0;
/// Default and minimum size of the floating chat panel.
pub const CHAT_FLOAT_W: f32 = 560.0;
pub const CHAT_FLOAT_H: f32 = 620.0;
pub const CHAT_FLOAT_MIN_W: f32 = 320.0;
pub const CHAT_FLOAT_MIN_H: f32 = 320.0;
/// Size of the bottom-right resize grip on the floating chat panel.
const CHAT_FLOAT_GRIP: f32 = 14.0;

/// Window body below the self-drawn title bar.
fn window_body(screen: Rect) -> Rect {
    Rect::from_min_max(pos2(screen.left(), screen.top() + TITLEBAR_H), screen.max)
}

/// Default rect of the floating chat panel: ~560×620 centred in the window body (below
/// the title bar), shrunk to fit when the window is smaller than the preferred size.
pub fn default_chat_float_rect(screen: Rect) -> Rect {
    let body = window_body(screen);
    let max_w = (body.width() - 16.0).max(1.0);
    let max_h = (body.height() - 16.0).max(1.0);
    let w = CHAT_FLOAT_W.min(max_w).max(CHAT_FLOAT_MIN_W.min(max_w));
    let h = CHAT_FLOAT_H.min(max_h).max(CHAT_FLOAT_MIN_H.min(max_h));
    Rect::from_center_size(body.center(), vec2(w, h))
}

/// Clamp a floating chat rect into the window body: at least 320×320 (shrunk only when the
/// window itself is smaller), at most the body minus a small margin, and kept inside the body.
fn clamp_chat_float(rect: Rect, body: Rect) -> Rect {
    let max_w = (body.width() - 8.0).max(1.0);
    let max_h = (body.height() - 8.0).max(1.0);
    let w = rect.width().clamp(CHAT_FLOAT_MIN_W.min(max_w), max_w);
    let h = rect.height().clamp(CHAT_FLOAT_MIN_H.min(max_h), max_h);
    let min_x = body.left() + 4.0;
    let max_x = (body.right() - w - 4.0).max(min_x);
    let min_y = body.top() + 4.0;
    let max_y = (body.bottom() - h - 4.0).max(min_y);
    Rect::from_min_size(pos2(rect.left().clamp(min_x, max_x), rect.top().clamp(min_y, max_y)), vec2(w, h))
}

/// Drop zones shown while the chat is being dragged: the left sidebar column (full body
/// height), the main area above the bottom strip, and the bottom "Float" strip across the
/// remaining width.
#[derive(Clone, Copy, Debug)]
struct ChatDropZones {
    sidebar: Rect,
    main: Rect,
    float: Rect,
}

fn chat_drop_zones(body: Rect, sidebar_right: f32) -> ChatDropZones {
    let left = body.left();
    let right = body.right();
    let max_split = (right - 60.0).max(left + 60.0);
    let split_x = sidebar_right.max(left + 60.0).min(max_split);
    let strip_h = CHAT_FLOAT_STRIP_H.min((body.height() * 0.5).max(0.0));
    ChatDropZones {
        sidebar: Rect::from_min_max(body.min, pos2(split_x, body.bottom())),
        main: Rect::from_min_max(pos2(split_x, body.top()), pos2(right, body.bottom() - strip_h)),
        float: Rect::from_min_max(pos2(split_x, body.bottom() - strip_h), body.max),
    }
}

/// Dock the pointer `p` would drop the chat into (`None` outside the body).
fn chat_drop_zone(zones: &ChatDropZones, p: egui::Pos2) -> Option<ChatDock> {
    if zones.float.contains(p) {
        Some(ChatDock::Float)
    } else if zones.sidebar.contains(p) {
        Some(ChatDock::Sidebar)
    } else if zones.main.contains(p) {
        Some(ChatDock::Main)
    } else {
        None
    }
}

/// Resolve an in-progress chat drag at the end of the body layout: follow the pointer,
/// resolve the drop on release, paint the three drop zones while dragging. Esc cancels the
/// drag in `handle_shortcuts` (the later pointer release is then ignored).
fn draw_chat_drag_overlay(app: &mut NativeApp, ctx: &egui::Context, body: Rect, sidebar_right: f32) {
    let Some(mut drag) = app.chat_drag else { return };
    let zones = chat_drop_zones(body, sidebar_right);
    let pointer = ctx.input(|i| i.pointer.latest_pos().or_else(|| i.pointer.interact_pos()));
    if let Some(p) = pointer {
        drag.pointer = p;
    }
    if ctx.input(|i| i.pointer.primary_released()) {
        app.chat_drag = None;
        let Some(p) = pointer else { return };
        let Some(dock) = chat_drop_zone(&zones, p) else { return };
        if dock == drag.origin && dock == app.chat_dock {
            // Dropped back where it came from: nothing moves (a floating panel released on
            // the float strip keeps its current rect; just make sure it is persisted).
            if dock == ChatDock::Float {
                app.save_settings();
            }
        } else {
            app.set_chat_dock(dock, ctx);
        }
        return;
    }
    app.chat_drag = Some(drag);

    // Translucent drop zones on a foreground layer above the main window and the float chat.
    let layer = egui::LayerId::new(egui::Order::Foreground, egui::Id::new("tea-chat-drop-overlay"));
    ctx.move_to_top(layer);
    let painter = ctx.layer_painter(layer);
    let pal = app.theme.palette();
    let hovered = chat_drop_zone(&zones, drag.pointer);
    let zone = |rect: Rect, dock: ChatDock, label: String| {
        let active = hovered == Some(dock);
        let inner = rect.shrink(4.0).intersect(body.shrink(2.0));
        if inner.width() < 24.0 || inner.height() < 20.0 {
            return;
        }
        painter.rect_filled(inner, CornerRadius::same(R_MD), alpha(pal.primary, if active { 56 } else { 22 }));
        painter.rect_stroke(
            inner,
            CornerRadius::same(R_MD),
            Stroke::new(if active { 2.0 } else { 1.0_f32 }, if active { pal.primary } else { alpha(pal.primary, 140) }),
            egui::StrokeKind::Inside,
        );
        painter.text(inner.center(), Align2::CENTER_CENTER, label, FontId::proportional(if active { 14.0 } else { 12.5 }), pal.text);
    };
    zone(zones.sidebar, ChatDock::Sidebar, t("Sidebar"));
    zone(zones.main, ChatDock::Main, t("Main area"));
    zone(zones.float, ChatDock::Float, t("Float"));
    // Hint pill centred along the top of the body.
    let hint = t("Drop on sidebar / main area / float");
    let galley = painter.layout_no_wrap(hint, FontId::proportional(12.5), pal.text);
    let pill = Rect::from_center_size(pos2(body.center().x, body.top() + 26.0), galley.size() + vec2(28.0, 14.0));
    painter.rect_filled(pill, CornerRadius::same(255), pal.surface);
    painter.rect_stroke(pill, CornerRadius::same(255), Stroke::new(1.0_f32, pal.border_strong), egui::StrokeKind::Inside);
    painter.galley(pill.center() - galley.size() / 2.0, galley, pal.text);
    ctx.set_cursor_icon(CursorIcon::Grabbing);
    ctx.request_repaint();
}

fn draw_body(app: &mut NativeApp, ui: &mut Ui, body: Rect, ctx: &egui::Context) {
    // Per-frame geometry for the headless tests; set below when each surface is drawn.
    app.chat_panel_rect = None;
    app.chat_handle_rect = None;
    app.chat_sash_rect = None;
    app.chat_dock_main_rect = None;
    app.chat_dock_sidebar_rect = None;
    app.chat_dock_float_rect = None;
    app.chat_float_move_rect = None;
    app.chat_float_resize_rect = None;
    // The viewport minimum is 1000 px. Keep the compact drawer layout
    // reachable at that minimum instead of using a threshold the window can
    // never cross.
    let narrow = body.width() <= 1000.0;
    let avail = body.width();
    // The activity rail is pinned to the far-left edge right under the brand wordmark (like an
    // editor's activity bar). It stays visible when the sidebar itself is collapsed, so its
    // icons (Skills · Plugins · Files · Source Control · Items · Memory + settings gear) are
    // always one click away.
    let rail_w = sidebar::RAIL_W;
    let rail_rect = Rect::from_min_max(pos2(body.min.x, body.min.y), pos2(body.min.x + rail_w, body.max.y));
    ui.scope_builder(UiBuilder::new().max_rect(rail_rect), |ui| {
        sidebar::draw_rail(app, ui, rail_rect, ctx);
    });
    // The rail's active-icon click collapses the sidebar directly; re-dock the chat
    // before laying out columns if it was docked there, so it never blinks out.
    if app.sync_chat_dock_with_sidebar() {
        app.save_settings();
    }

    let side_max = sidebar_max_width(avail, rail_w);
    let mut main_left = body.min.x + rail_w;
    let main_right = body.max.x;
    let side_resize_id = egui::Id::new("tea-resize-side");
    // Right edge of the left sidebar column for the chat drop zones (actual boundary when
    // open, the default sidebar width while collapsed).
    let mut drop_sidebar_right = (body.min.x + CHAT_SIDEBAR_ZONE_W).min(body.max.x - 60.0);

    if !narrow {
        // Track the pointer 1:1 before laying out the sidebar and main column, so the sash
        // is drawn at the cursor position in the same frame (no drag_delta lag) and a
        // collapse/expansion triggered by the drag shows up in that same frame. The sash is
        // live in both states: at the sidebar boundary when open, and parked on the rail's
        // right edge when collapsed so the same drag can pull the last-opened view back out
        // (`app.left_view` is never modified here, and a collapse keeps `app.side_w` as the
        // last valid width).
        if let Some(p) = dragging_pointer(ctx, side_resize_id) {
            let intended = p.x - main_left;
            let press_dx = ctx.input(|i| i.pointer.press_origin().map(|o| o.x - main_left));
            let started_open = sash_drag_started_open(press_dx, app.sidebar_open);
            let (open, w) = sash_drag_state(started_open, app.side_w, intended, SIDE_MIN_W, side_max);
            app.sidebar_open = open;
            let _ = app.sync_chat_dock_with_sidebar();
            if open {
                app.side_w = w;
            }
        }
        let side_w = if app.sidebar_open { app.side_w.clamp(SIDE_MIN_W, side_max) } else { 0.0 };
        let boundary_x = main_left + side_w;
        if app.sidebar_open {
            drop_sidebar_right = boundary_x;
            let side_rect = Rect::from_min_max(pos2(main_left, body.min.y), pos2(boundary_x, body.max.y));
            if app.chat_dock == ChatDock::Sidebar {
                draw_sidebar_with_chat(app, ui, side_rect, ctx);
            } else {
                ui.scope_builder(UiBuilder::new().max_rect(side_rect), |ui| {
                    sidebar::draw(app, ui, side_rect, ctx);
                });
            }
            main_left += side_w;
        }
        let main_rect = Rect::from_min_max(pos2(main_left, body.min.y), pos2(main_right.max(main_left + 100.0).min(body.max.x), body.max.y));
        ui.scope_builder(UiBuilder::new().max_rect(main_rect), |ui| {
            draw_main(app, ui, main_rect, ctx);
        });
        // The sash is registered AFTER the rail, sidebar and main column: in egui the last
        // widget registered in a layer wins hit-testing, so its ±4 px band around the seam
        // stays reachable above the neighbouring panes (rail icons end at x≈40, the sidebar
        // inner content at boundary-8 and the main column's padding starts at boundary+8, so
        // the band steals no clicks from real controls).
        let rz = Rect::from_min_max(pos2(boundary_x - SASH_GRAB_HALF, body.min.y), pos2(boundary_x + SASH_GRAB_HALF, body.max.y));
        let resp = ui.interact(rz, side_resize_id, Sense::click_and_drag());
        let hot = resp.hovered() || resp.dragged() || resp.is_pointer_button_down_on();
        if hot {
            ctx.set_cursor_icon(CursorIcon::ResizeColumn);
        }
        paint_sidebar_sash(ui.painter(), app.theme.palette(), boundary_x, body, hot);
        // Double-click restores the default width; on the collapsed sash it re-opens the
        // last-opened view at that width. A single click does nothing (VS Code); the rail
        // icons / Ctrl+B still toggle the sidebar.
        if resp.double_clicked() {
            app.side_w = SIDE_DEFAULT_W.clamp(SIDE_MIN_W, side_max);
            app.set_sidebar_open(true, ctx);
        }
        if resp.drag_stopped() {
            app.save_settings();
        }
    } else {
        // Narrow layout: rail + sidebar drawer overlay + chat/editor full width.
        let main_rect = Rect::from_min_max(pos2(main_left, body.min.y), body.max);
        ui.scope_builder(UiBuilder::new().max_rect(main_rect), |ui| {
            draw_main(app, ui, main_rect, ctx);
        });
        if app.sidebar_open {
            let w = app.side_w.clamp(200.0, 320.0).min(body.width() - rail_w - 20.0).max(200.0);
            let sr = Rect::from_min_max(pos2(main_left, body.min.y), pos2(main_left + w, body.max.y));
            drop_sidebar_right = sr.right();
            ui.painter().rect_filled(
                Rect::from_min_max(pos2(body.min.x + rail_w, body.min.y), pos2((sr.right() + 16.0).min(body.max.x), body.max.y)),
                0,
                Color32::from_black_alpha(24),
            );
            ui.scope_builder(UiBuilder::new().max_rect(sr), |ui| {
                if app.chat_dock == ChatDock::Sidebar {
                    draw_sidebar_with_chat(app, ui, sr, ctx);
                } else {
                    sidebar::draw(app, ui, sr, ctx);
                }
            });
        }
    }

    // Floating chat panel: its own Middle-order area above the main window, drawn after the
    // main column so it starts on top and is raised when clicked.
    if app.chat_dock == ChatDock::Float {
        draw_float_chat(app, ctx);
    }
    // Drop-zone overlay + drop resolution for an in-progress chat drag.
    draw_chat_drag_overlay(app, ctx, body, drop_sidebar_right);
}

/// Sidebar column while the chat is docked in the sidebar: the active sidebar view on top,
/// a 6 px draggable horizontal sash, and the chat panel (header + timeline/composer) below.
/// The split share `app.chat_sidebar_ratio` (0.25..=0.75) is the chat's share of the height
/// above the sash; dragging tracks the pointer 1:1 and persists on release, double-click
/// resets it to 0.5.
fn draw_sidebar_with_chat(app: &mut NativeApp, ui: &mut Ui, side_rect: Rect, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let sash_id = egui::Id::new("tea-resize-chat-sidebar");
    let total = (side_rect.height() - CHAT_SPLIT_SASH_H).max(1.0);
    let min_part = CHAT_SPLIT_MIN_H.min(total * 0.5);
    // Track the pointer 1:1 before laying out so the split follows the cursor in the same
    // frame the sash is dragged.
    if let Some(p) = dragging_pointer(ctx, sash_id) {
        let top_h = (p.y - side_rect.top() - CHAT_SPLIT_SASH_H * 0.5).clamp(min_part, (total - min_part).max(min_part));
        app.chat_sidebar_ratio = crate::settings::normalize_chat_sidebar_ratio((total - top_h) / total);
    }
    app.chat_sidebar_ratio = crate::settings::normalize_chat_sidebar_ratio(app.chat_sidebar_ratio);
    let chat_h = (total * app.chat_sidebar_ratio).clamp(min_part, (total - min_part).max(min_part));
    let top_h = total - chat_h;
    let top_rect = Rect::from_min_max(side_rect.min, pos2(side_rect.right(), side_rect.top() + top_h));
    let sash_rect = Rect::from_min_max(pos2(side_rect.left(), top_rect.bottom()), pos2(side_rect.right(), top_rect.bottom() + CHAT_SPLIT_SASH_H));
    let chat_rect = Rect::from_min_max(pos2(side_rect.left(), sash_rect.bottom()), side_rect.max);

    ui.scope_builder(UiBuilder::new().max_rect(top_rect), |ui| {
        sidebar::draw(app, ui, top_rect, ctx);
    });

    // 6 px horizontal splitter between the sidebar view and the chat panel.
    let sresp = ui.interact(sash_rect, sash_id, Sense::click_and_drag());
    let hot = sresp.hovered() || sresp.dragged() || sresp.is_pointer_button_down_on();
    if hot {
        ctx.set_cursor_icon(CursorIcon::ResizeVertical);
    }
    ui.painter().rect_filled(sash_rect, 0.0, pal.sidebar);
    ui.painter().rect_filled(Rect::from_min_max(sash_rect.min, pos2(sash_rect.right(), sash_rect.top() + 1.0)), 0.0, pal.border);
    ui.painter().rect_filled(Rect::from_min_max(pos2(sash_rect.left(), sash_rect.bottom() - 1.0), sash_rect.max), 0.0, pal.border);
    if hot {
        ui.painter().rect_filled(
            Rect::from_min_max(pos2(sash_rect.left(), sash_rect.center().y - 1.0), pos2(sash_rect.right(), sash_rect.center().y + 1.0)),
            0.0,
            pal.primary,
        );
    }
    for k in -1..=1 {
        ui.painter().circle_filled(pos2(sash_rect.center().x + k as f32 * 4.0, sash_rect.center().y), 1.25, if hot { pal.surface } else { pal.muted });
    }
    app.chat_sash_rect = Some(sash_rect);
    let sresp = sresp.on_hover_text(t("Reset split"));
    if sresp.double_clicked() {
        app.reset_chat_sidebar_ratio(ctx);
    }
    if sresp.drag_stopped() {
        app.save_settings();
    }

    // Chat panel below the sash: its own 48 px header (grip, "Chat", dock buttons) and the
    // regular chat timeline + composer (draw_chat) in the remaining rect.
    ui.painter().rect_filled(chat_rect, 0.0, pal.canvas);
    // Right hairline continuing the sidebar's border down to the bottom of the column.
    ui.painter().rect_filled(Rect::from_min_max(pos2(chat_rect.right() - 1.0, chat_rect.top()), chat_rect.max), 0.0, pal.border);
    let header = Rect::from_min_size(chat_rect.min, vec2(chat_rect.width(), CHAT_HEADER_H));
    ui.scope_builder(UiBuilder::new().max_rect(header), |ui| {
        chat::draw_docked_header(app, ui, header, ctx, ChatDock::Sidebar);
    });
    let body = Rect::from_min_max(pos2(chat_rect.left(), header.bottom()), chat_rect.max);
    ui.scope_builder(UiBuilder::new().max_rect(body), |ui| {
        chat::draw_chat(app, ui, body, ctx);
    });
}

/// Floating chat panel: an `Order::Middle` area (`tea-chat-float`) above the main window.
/// The header grip starts a dock drag (same drop zones as the main grip), dragging the
/// "Chat" title moves the panel, the header buttons dock it to the main area / sidebar and
/// the bottom-right 14 px grip resizes it (min 320×320). The rect lives in `app.chat_float`
/// and is persisted on move / resize stop.
fn draw_float_chat(app: &mut NativeApp, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let screen = ctx.content_rect();
    let body = window_body(screen);
    let base = app.chat_float.unwrap_or_else(|| default_chat_float_rect(screen));
    let mut rect = clamp_chat_float(base, body);
    let move_id = egui::Id::new("tea-chat-float-move");
    let resize_id = egui::Id::new("tea-resize-chat-float");
    // Moving follows the header-title drag delta (same pattern as the floating dialogs).
    let moving = ctx.is_being_dragged(move_id) || ctx.drag_stopped_id() == Some(move_id);
    if moving {
        let delta = ctx.input(|i| i.pointer.delta());
        rect = clamp_chat_float(Rect::from_min_size(rect.min + delta, rect.size()), body);
    }
    // Resizing tracks the bottom-right grip 1:1 in the same frame.
    if let Some(p) = dragging_pointer(ctx, resize_id) {
        let max_w = (body.width() - 8.0).max(CHAT_FLOAT_MIN_W.min(body.width()));
        let max_h = (body.height() - 8.0).max(CHAT_FLOAT_MIN_H.min(body.height()));
        let w = (p.x - rect.left()).clamp(CHAT_FLOAT_MIN_W.min(body.width()), max_w);
        let h = (p.y - rect.top()).clamp(CHAT_FLOAT_MIN_H.min(body.height()), max_h);
        rect = clamp_chat_float(Rect::from_min_size(rect.min, vec2(w, h)), body);
    }
    app.chat_float = Some(rect);
    let mut persist = moving && ctx.drag_stopped_id() == Some(move_id);

    let mut grip_rect = Rect::NOTHING;
    let mut main_btn = Rect::NOTHING;
    let mut sidebar_btn = Rect::NOTHING;
    let mut resize_rect = Rect::NOTHING;
    let mut move_rect = Rect::NOTHING;
    let _ = egui::Area::new(egui::Id::new("tea-chat-float")).order(egui::Order::Middle).fixed_pos(rect.min).constrain(false).movable(false).show(ctx, |ui| {
        let radius = CornerRadius::same(R_LG);
        let (card, _) = ui.allocate_exact_size(rect.size(), Sense::hover());
        let shadow = egui::Shadow { offset: [0, 12], blur: 36, spread: 0, color: pal.shadow_color() };
        ui.painter().add(egui::Shape::from(shadow.as_shape(card, radius)));
        ui.painter().rect_filled(card, radius, pal.canvas);
        ui.painter().rect_stroke(card, radius, Stroke::new(1.0_f32, pal.border_strong), egui::StrokeKind::Inside);
        let header = Rect::from_min_size(card.min, vec2(card.width(), CHAT_HEADER_H));
        ui.painter().rect_filled(header, CornerRadius { nw: R_LG, ne: R_LG, sw: 0, se: 0 }, pal.surface);
        ui.painter().rect_filled(Rect::from_min_max(pos2(header.left(), header.bottom() - 1.0), header.max), 0.0, pal.border);

        let cy = header.center().y;
        grip_rect = Rect::from_min_size(pos2(header.left() + 8.0, cy - chat::CHAT_GRIP_W / 2.0), vec2(chat::CHAT_GRIP_W, chat::CHAT_GRIP_W));
        let _ = chat::chat_grip(app, ui, "chat-float-grip", grip_rect, ctx);
        let btn = 24.0;
        sidebar_btn = Rect::from_center_size(pos2(header.right() - 8.0 - btn / 2.0, cy), vec2(btn, btn));
        main_btn = Rect::from_center_size(pos2(sidebar_btn.left() - 2.0 - btn / 2.0, cy), vec2(btn, btn));
        // The "Chat" title drags the panel; right-click opens the dock menu.
        move_rect = Rect::from_min_max(pos2(grip_rect.right() + 2.0, header.top()), pos2(main_btn.left() - 4.0, header.bottom()));
        let move_resp = ui.interact(move_rect, move_id, Sense::click_and_drag());
        crate::ui::accessible_button(&move_resp, format!("{} — {}", t("Chat"), t("Drag to move the chat")));
        ui.painter().text(pos2(move_rect.left() + 4.0, cy), Align2::LEFT_CENTER, t("Chat"), FontId::proportional(13.0), pal.text);
        if move_resp.dragged() {
            ctx.set_cursor_icon(CursorIcon::Grabbing);
        } else if move_resp.hovered() {
            ctx.set_cursor_icon(CursorIcon::Grab);
        }
        if move_resp.secondary_clicked() {
            if let Some(p) = move_resp.interact_pointer_pos() {
                chat::open_chat_menu(app, p, ctx);
            }
        }
        // The frame the title drag starts is only visible inside this closure (the pre-layout
        // `is_being_dragged` check above still sees last frame's state), so apply its pointer
        // delta to the stored rect for the next frame; the panel then follows the pointer with
        // the full delta instead of dropping the first drag step.
        if move_resp.drag_started() {
            let delta = ctx.input(|i| i.pointer.delta());
            app.chat_float = Some(clamp_chat_float(Rect::from_min_size(rect.min + delta, rect.size()), body));
        }
        let _ = move_resp.on_hover_text(t("Drag to move the chat"));
        let tip = t("Dock chat to main area");
        if chat::chat_header_button(ui, pal, main_btn, "chat-float-main", Icon::PanelRight, &tip) {
            chat::request_chat_dock(app, ChatDock::Main, ctx);
        }
        let tip = t("Dock chat to sidebar");
        if chat::chat_header_button(ui, pal, sidebar_btn, "chat-float-sidebar", Icon::PanelLeft, &tip) {
            chat::request_chat_dock(app, ChatDock::Sidebar, ctx);
        }
        // Chat body below the header (inset 1 px so it stays inside the card border).
        let content = Rect::from_min_max(pos2(card.left() + 1.0, header.bottom()), pos2(card.right() - 1.0, card.bottom() - 1.0));
        ui.scope_builder(UiBuilder::new().max_rect(content), |ui| {
            chat::draw_chat(app, ui, content, ctx);
        });
        // Bottom-right resize grip (registered last so it wins the corner).
        resize_rect = Rect::from_min_max(pos2(card.right() - CHAT_FLOAT_GRIP, card.bottom() - CHAT_FLOAT_GRIP), card.max);
        let rresp = ui.interact(resize_rect, resize_id, Sense::click_and_drag());
        let hot = rresp.hovered() || rresp.dragged() || rresp.is_pointer_button_down_on();
        if hot {
            ctx.set_cursor_icon(CursorIcon::ResizeNwSe);
        }
        for i in 0..3 {
            let off = 4.0 + i as f32 * 3.5;
            ui.painter().line_segment(
                [pos2(resize_rect.right() - off, resize_rect.bottom() - 2.0), pos2(resize_rect.right() - 2.0, resize_rect.bottom() - off)],
                Stroke::new(1.0_f32, if hot { pal.primary } else { pal.muted }),
            );
        }
        let rresp = rresp.on_hover_text(t("Resize chat"));
        if rresp.drag_stopped() {
            persist = true;
        }
    });
    app.chat_handle_rect = Some(grip_rect);
    app.chat_dock_main_rect = Some(main_btn);
    app.chat_dock_sidebar_rect = Some(sidebar_btn);
    app.chat_float_move_rect = Some(move_rect);
    app.chat_float_resize_rect = Some(resize_rect);
    if persist {
        app.save_settings();
        ctx.request_repaint();
    }
}

/// Main column: top bar (title + tabs) + content (chat / editor / split chat + editor).
/// Also hosts the Team board (activity-bar placement) and the "Agents | Team" tab strip
/// (agents-tab placement) at the top of the main area.
fn draw_main(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context) {
    // Defensive: the Team view key only exists on the activity rail in activity_bar
    // placement; in agents_tab placement it maps to the Agents view's Team tab.
    if app.left_view == crate::app::LeftView::Team && app.team_in_agents_tab() {
        app.left_view = crate::app::LeftView::Agents;
        app.team_tab = true;
    }
    // Resolve once what the main column shows from left_view + active_tab + split_file +
    // agents.selected; every branch below dispatches on this single value.
    let surface = app.resolve_surface();
    // Agents view with the Team placement: the shared tab strip sits at the top of the
    // main column; the Team tab takes over the rest of the column.
    let mut body = rect;
    if app.left_view == crate::app::LeftView::Agents && app.team_in_agents_tab() {
        let pal = app.theme.palette();
        let strip_h = team::MAIN_TABS_H;
        let strip = Rect::from_min_size(rect.min, vec2(rect.width(), strip_h));
        ui.painter().rect_filled(strip, 0.0, pal.surface);
        ui.painter().rect_filled(Rect::from_min_max(pos2(strip.left(), strip.bottom() - 1.0), strip.max), 0.0, pal.border);
        let tabs_rect = strip.shrink2(vec2(14.0, 4.0));
        ui.scope_builder(UiBuilder::new().max_rect(tabs_rect).layout(Layout::left_to_right(Align::Center)), |ui| {
            team::draw_tabs(app, ui, ctx);
        });
        body = Rect::from_min_max(pos2(rect.left(), rect.top() + strip_h), rect.max);
    }
    match surface {
        // Team board (activity-bar placement fills the column; agents_tab placement uses
        // the body below the shared tab strip).
        MainSurface::Team => {
            ui.scope_builder(UiBuilder::new().max_rect(body), |ui| {
                team::draw_main(app, ui, body, ctx);
            });
        }
        // Agents detail / new-agent form takes over the main column while selected; the
        // active chat and any background sidecars keep running untouched underneath.
        MainSurface::NewAgentForm | MainSurface::AgentDetail { .. } => {
            ui.scope_builder(UiBuilder::new().max_rect(body), |ui| {
                crate::ui::agents::draw_detail(app, ui, body, ctx);
            });
        }
        MainSurface::Chat | MainSurface::File { .. } | MainSurface::Diff { .. } | MainSurface::Catalog { .. } => {
            draw_chat_column(app, ui, body, ctx, &surface);
        }
    }
}

/// The chat / editor main column (gradient backdrop + top bar + chat/editor/split view).
fn draw_chat_column(app: &mut NativeApp, ui: &mut Ui, rect: Rect, ctx: &egui::Context, surface: &MainSurface) {
    let pal = app.theme.palette();
    // Subtle top gradient like the web UI (canvas-top → canvas over 240px).
    let top_h = 240.0_f32.min(rect.height());
    if pal.canvas_top != pal.canvas {
        let steps = 24;
        for i in 0..steps {
            let t = i as f32 / steps as f32;
            let col = mix(pal.canvas_top, pal.canvas, t);
            let y0 = rect.top() + top_h * (i as f32 / steps as f32);
            let y1 = rect.top() + top_h * ((i + 1) as f32 / steps as f32);
            ui.painter().rect_filled(Rect::from_min_max(pos2(rect.left(), y0), pos2(rect.right(), y1 + 0.5)), 0, col);
        }
        ui.painter().rect_filled(Rect::from_min_max(pos2(rect.left(), rect.top() + top_h), rect.max), 0, pal.canvas);
    }
    let topbar_h = 48.0;
    let top_rect = Rect::from_min_size(rect.min, vec2(rect.width(), topbar_h));
    ui.scope_builder(UiBuilder::new().max_rect(top_rect), |ui| {
        chat::draw_topbar(app, ui, top_rect, ctx);
    });
    let content = Rect::from_min_max(pos2(rect.left(), rect.top() + topbar_h), rect.max);
    // AI change review tab: a full-width side-by-side diff (even while split mode is on).
    if let MainSurface::Diff { path } = surface {
        ui.scope_builder(UiBuilder::new().max_rect(content), |ui| {
            changes::draw_diff_view(app, ui, content, ctx, path);
        });
        return;
    }
    // Catalog detail tab (Skills / Plugins / MCP): full-width repository introduction.
    if let MainSurface::Catalog { key } = surface {
        ui.scope_builder(UiBuilder::new().max_rect(content), |ui| {
            catalog_detail::draw(app, ui, content, ctx, key);
        });
        return;
    }
    // Chat docked elsewhere (sidebar bottom or floating panel): the main column keeps the
    // top bar and shows the open file (full width) or a hint pointing at the docked chat.
    if app.chat_dock != ChatDock::Main {
        sidechat::clear_rects(app);
        draw_docked_main(app, ui, content, ctx, surface);
        return;
    }
    // Side-question panel: docked right column beside the chat/editor, with a draggable
    // seam that resizes it (double-click restores the default width).
    let (content, side_rect) = if app.side_chat.open {
        let (main_rect, side_rect) = split_side_panel(app, ui, content, ctx);
        (main_rect, Some(side_rect))
    } else {
        sidechat::clear_rects(app);
        (content, None)
    };
    let split_path = match surface {
        // Split mode (default): chat on the left, the opened file in the right-hand pane.
        MainSurface::File { path } if app.file_mode_split() => Some(path.as_str()),
        _ => None,
    };
    if let Some(path) = split_path {
        draw_split_view(app, ui, content, ctx, path);
    } else {
        let show_editor = matches!(surface, MainSurface::File { .. });
        ui.scope_builder(UiBuilder::new().max_rect(content), |ui| {
            if show_editor {
                editor::draw_editor(app, ui, content, ctx);
            } else {
                chat::draw_chat(app, ui, content, ctx);
            }
        });
    }
    if let Some(side_rect) = side_rect {
        ui.scope_builder(UiBuilder::new().max_rect(side_rect), |ui| {
            sidechat::draw(app, ui, side_rect, ctx);
        });
    }
}

/// Main column body while the chat is docked in the sidebar or floating: a file opened in
/// the split pane (or the active file tab in tabs mode) fills the column; otherwise a
/// centred empty-state hint says where the chat went and how to bring it back.
fn draw_docked_main(app: &mut NativeApp, ui: &mut Ui, content: Rect, ctx: &egui::Context, surface: &MainSurface) {
    if let MainSurface::File { path } = surface {
        ui.scope_builder(UiBuilder::new().max_rect(content), |ui| {
            if app.file_mode_split() {
                // Split mode: the right-hand file pane now takes the full main column width.
                editor::draw_editor_for(app, ui, content, ctx, path, true);
            } else {
                editor::draw_editor(app, ui, content, ctx);
            }
        });
        return;
    }
    let pal = app.theme.palette();
    let (title_key, hint_key) = match app.chat_dock {
        ChatDock::Sidebar => ("Chat is docked in the sidebar", "Drag the handle back to the main area to dock the chat"),
        ChatDock::Float => ("Chat is floating", "Drag to move the chat"),
        ChatDock::Main => return,
    };
    let wrap = (content.width() - 48.0).max(120.0);
    let title = ui.painter().layout(t(title_key), FontId::proportional(14.0), pal.text, wrap);
    let hint = ui.painter().layout(t(hint_key), FontId::proportional(12.0), pal.muted, wrap);
    let title_size = title.size();
    let hint_size = hint.size();
    let gap = 6.0;
    let total_h = title_size.y + gap + hint_size.y;
    let top = (content.center().y - total_h / 2.0).max(content.top() + 12.0);
    ui.painter().galley(pos2(content.center().x - title_size.x / 2.0, top), title, pal.text);
    ui.painter().galley(pos2(content.center().x - hint_size.x / 2.0, top + title_size.y + gap), hint, pal.muted);
}

/// Split `content` into the chat/editor column (left) and the docked side-question panel
/// (right). The panel width comes from `app.side_chat.width`, clamped so the main column
/// keeps most of the space; the seam between them is a draggable sash (double-click resets
/// to the default width).
fn split_side_panel(app: &mut NativeApp, ui: &mut Ui, content: Rect, ctx: &egui::Context) -> (Rect, Rect) {
    let resize_id = egui::Id::new("tea-resize-sidechat");
    let min_w = crate::state::SIDE_PANEL_MIN_W;
    let max_w = crate::state::SIDE_PANEL_MAX_W.min((content.width() - 300.0).max(min_w));
    if let Some(p) = dragging_pointer(ctx, resize_id) {
        app.side_chat.width = (content.right() - p.x).clamp(min_w, max_w);
    }
    let w = app.side_chat.width.clamp(min_w, max_w);
    let seam = content.right() - w;
    let main_rect = Rect::from_min_max(content.min, pos2(seam, content.max.y));
    let side_rect = Rect::from_min_max(pos2(seam, content.min.y), content.max);
    let handle = Rect::from_min_max(pos2(seam - 4.0, content.top()), pos2(seam + 4.0, content.bottom()));
    let resp = ui.interact(handle, resize_id, Sense::click_and_drag());
    if resp.hovered() || resp.dragged() {
        ctx.set_cursor_icon(CursorIcon::ResizeColumn);
    }
    if resp.double_clicked() {
        app.side_chat.width = crate::state::SIDE_PANEL_DEFAULT_W;
    }
    (main_rect, side_rect)
}

/// Minimum width of each pane in the side-by-side split layout. Narrower main columns (e.g.
/// a wide sidebar on the minimum window size) stack the chat above the file pane vertically
/// instead of squeezing both below this width.
const SPLIT_MIN_PANE_W: f32 = 300.0;

/// Geometry of the chat | file split: `(chat_rect, file_rect, stacked_vertically)`.
/// 50/50 side by side when the content is at least two minimum panes wide (plus the 1 px
/// divider); otherwise a 50/50 vertical stack so both panes stay usable.
fn split_pane_rects(content: Rect) -> (Rect, Rect, bool) {
    if content.width() >= SPLIT_MIN_PANE_W * 2.0 + 1.0 {
        let mid = content.center().x;
        let left = Rect::from_min_max(content.min, pos2(mid - 0.5, content.max.y));
        let right = Rect::from_min_max(pos2(mid + 0.5, content.min.y), content.max);
        (left, right, false)
    } else {
        let mid = content.center().y;
        let top = Rect::from_min_max(content.min, pos2(content.max.x, mid - 0.5));
        let bottom = Rect::from_min_max(pos2(content.min.x, mid + 0.5), content.max);
        (top, bottom, true)
    }
}

/// Split file view: the chat stays live in the left pane while the file editor (with its
/// own Save and close × buttons) occupies the right pane. The two panes are 50/50 with a
/// 1 px divider, or stacked 50/50 when the main column is too narrow for side by side.
fn draw_split_view(app: &mut NativeApp, ui: &mut Ui, content: Rect, ctx: &egui::Context, path: &str) {
    let (chat_rect, file_rect, vertical) = split_pane_rects(content);
    let pal = app.theme.palette();
    let divider = if vertical {
        Rect::from_min_max(pos2(content.left(), chat_rect.bottom()), pos2(content.right(), file_rect.top()))
    } else {
        Rect::from_min_max(pos2(chat_rect.right(), content.top()), pos2(file_rect.left(), content.bottom()))
    };
    ui.painter().rect_filled(divider, 0.0, pal.border);
    ui.scope_builder(UiBuilder::new().max_rect(chat_rect), |ui| {
        chat::draw_chat(app, ui, chat_rect, ctx);
    });
    ui.scope_builder(UiBuilder::new().max_rect(file_rect), |ui| {
        editor::draw_editor_for(app, ui, file_rect, ctx, path, true);
    });
}

/// Which window edge (if any) the pointer is over for undecorated-window resizing.
///
/// Only LEFT, RIGHT and BOTTOM have 5 px resize bands. The TOP band is intentionally excluded:
/// it is reserved for the title bar's drag-to-move region, so pressing/gripping the very top
/// of the window must reach the title bar's `StartDrag`, not start a north resize. winit 0.30
/// removes `WS_SIZEBOX` for undecorated windows and provides no `NCHITTEST` border, so this
/// helper is the only edge-resize path. Corner precedence: bottom+left => SouthWest,
/// bottom+right => SouthEast; top-left within 5 px of the left edge => West and top-right =>
/// East (no north component).
pub(crate) fn edge_resize_dir(pointer: egui::Pos2, screen: Rect) -> Option<egui::ResizeDirection> {
    use egui::ResizeDirection as D;
    const EDGE: f32 = 5.0;
    if !screen.contains(pointer) {
        return None;
    }
    let l = pointer.x - screen.left() < EDGE;
    let r = screen.right() - pointer.x < EDGE;
    let b = screen.bottom() - pointer.y < EDGE;
    match (l, r, b) {
        (true, _, true) => Some(D::SouthWest),
        (_, true, true) => Some(D::SouthEast),
        (true, _, _) => Some(D::West),
        (_, true, _) => Some(D::East),
        (_, _, true) => Some(D::South),
        _ => None,
    }
}

/// Undecorated-window edge resizing (Windows/Linux) for the main window. macOS keeps its
/// native traffic lights and resize behaviour through the overlay-style title bar. The
/// Settings OS window is intentionally fixed-size and does not call this.
pub(crate) fn window_edges(ctx: &egui::Context) {
    if cfg!(target_os = "macos") {
        return;
    }
    let (maximized, screen, pointer, pressed) =
        ctx.input(|i| (i.viewport().maximized.unwrap_or(false), i.content_rect(), i.pointer.hover_pos(), i.pointer.primary_pressed()));
    if maximized {
        return;
    }
    let Some(p) = pointer else { return };
    let Some(dir) = edge_resize_dir(p, screen) else { return };
    use egui::ResizeDirection as D;
    ctx.set_cursor_icon(match dir {
        D::NorthWest | D::SouthEast => CursorIcon::ResizeNwSe,
        D::NorthEast | D::SouthWest => CursorIcon::ResizeNeSw,
        D::North | D::South => CursorIcon::ResizeVertical,
        _ => CursorIcon::ResizeHorizontal,
    });
    if pressed {
        ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(dir));
    }
}

#[cfg(test)]
mod shortcut_tests {
    use super::*;

    fn press(key: Key, modifiers: Modifiers) -> egui::Event {
        egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }
    }

    /// egui-winit sets `ctrl` and `command` together for Ctrl on Windows/Linux; headless
    /// tests only set `command`. Both shapes must match `Modifiers::COMMAND` patterns.
    fn backend_ctrl(m: Modifiers) -> Modifiers {
        Modifiers { ctrl: true, command: true, ..m }
    }

    fn pressed_fields(h: &Hotkeys) -> Vec<&'static str> {
        let mut v = Vec::new();
        macro_rules! collect {
            ($($f:ident),* $(,)?) => { $(if h.$f { v.push(stringify!($f)); })* };
        }
        collect!(
            quick_open,
            command_palette,
            quick_symbol,
            find_in_files,
            problems,
            save,
            new_chat,
            close_tab,
            next_tab,
            prev_tab,
            toggle_sidebar,
            open_files,
            external_terminal,
            settings,
            build,
            run,
            dbg_continue,
            dbg_stop,
            dbg_next,
            dbg_step_in,
            dbg_step_out,
            escape
        );
        v
    }

    #[test]
    fn exact_modifiers_keep_shift_variants_independent() {
        let mut events = vec![
            press(Key::F5, Modifiers::NONE),
            press(Key::F5, Modifiers::SHIFT),
            press(Key::F10, Modifiers::NONE),
            press(Key::F10, Modifiers::SHIFT),
            press(Key::F8, Modifiers::NONE),
            press(Key::F8, Modifiers::SHIFT),
            press(Key::B, Modifiers::COMMAND),
            press(Key::B, Modifiers::COMMAND.plus(Modifiers::SHIFT)),
            press(Key::Tab, Modifiers::COMMAND),
            press(Key::Tab, Modifiers::COMMAND.plus(Modifiers::SHIFT)),
        ];
        // Plain F5 must not swallow Shift+F5 (egui's `consume_key` would).
        assert!(consume_key_exact(&mut events, Modifiers::NONE, Key::F5));
        assert_eq!(events.len(), 9);
        assert!(consume_key_exact(&mut events, Modifiers::SHIFT, Key::F5));
        assert!(!consume_key_exact(&mut events, Modifiers::NONE, Key::F5));
        // Ctrl+B must not swallow Ctrl+Shift+B; Ctrl+Tab must not swallow Ctrl+Shift+Tab.
        assert!(consume_key_exact(&mut events, Modifiers::COMMAND, Key::B));
        assert_eq!(events.len(), 7);
        assert!(consume_key_exact(&mut events, Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::B));
        assert_eq!(events.len(), 6);
        assert!(consume_key_exact(&mut events, Modifiers::COMMAND, Key::Tab));
        assert_eq!(events.len(), 5);
        assert!(consume_key_exact(&mut events, Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::Tab));
        assert_eq!(events.len(), 4);
        assert!(consume_key_exact(&mut events, Modifiers::SHIFT, Key::F10));
        assert!(consume_key_exact(&mut events, Modifiers::NONE, Key::F10));
        assert!(consume_key_exact(&mut events, Modifiers::NONE, Key::F8));
        assert!(consume_key_exact(&mut events, Modifiers::SHIFT, Key::F8));
        assert!(events.is_empty());
    }

    #[test]
    fn backend_and_headless_modifier_shapes_both_match() {
        let mut events = vec![press(Key::N, backend_ctrl(Modifiers::COMMAND)), press(Key::W, Modifiers::COMMAND)];
        let h = take_hotkeys(&mut events, true);
        assert_eq!(pressed_fields(&h), vec!["new_chat", "close_tab"]);
        assert!(events.is_empty());

        // Ctrl+Shift+N / Ctrl+Alt+N are not Ctrl+N.
        let mut events =
            vec![press(Key::N, backend_ctrl(Modifiers::COMMAND.plus(Modifiers::SHIFT))), press(Key::N, backend_ctrl(Modifiers::COMMAND.plus(Modifiers::ALT)))];
        let h = take_hotkeys(&mut events, true);
        assert!(pressed_fields(&h).is_empty());
        assert_eq!(events.len(), 2);
    }

    #[test]
    fn every_bound_shortcut_maps_to_its_action() {
        let cases: &[(&str, Key, Modifiers, &str)] = &[
            ("Ctrl+P", Key::P, Modifiers::COMMAND, "quick_open"),
            ("Ctrl+Shift+P", Key::P, Modifiers::COMMAND.plus(Modifiers::SHIFT), "command_palette"),
            ("Ctrl+Shift+O", Key::O, Modifiers::COMMAND.plus(Modifiers::SHIFT), "quick_symbol"),
            ("Ctrl+Shift+F", Key::F, Modifiers::COMMAND.plus(Modifiers::SHIFT), "find_in_files"),
            ("Ctrl+Shift+M", Key::M, Modifiers::COMMAND.plus(Modifiers::SHIFT), "problems"),
            ("Ctrl+S", Key::S, Modifiers::COMMAND, "save"),
            ("Ctrl+N", Key::N, Modifiers::COMMAND, "new_chat"),
            ("Ctrl+W", Key::W, Modifiers::COMMAND, "close_tab"),
            ("Ctrl+Tab", Key::Tab, Modifiers::COMMAND, "next_tab"),
            ("Ctrl+Tab (physical Ctrl, macOS VS Code shape)", Key::Tab, Modifiers::CTRL, "next_tab"),
            ("Ctrl+Shift+Tab", Key::Tab, Modifiers::COMMAND.plus(Modifiers::SHIFT), "prev_tab"),
            ("Ctrl+Shift+Tab (physical Ctrl, macOS VS Code shape)", Key::Tab, Modifiers::CTRL.plus(Modifiers::SHIFT), "prev_tab"),
            ("Ctrl+B", Key::B, Modifiers::COMMAND, "toggle_sidebar"),
            ("Ctrl+Shift+E", Key::E, Modifiers::COMMAND.plus(Modifiers::SHIFT), "open_files"),
            ("Alt+1", Key::Num1, Modifiers::ALT, "open_files"),
            ("Ctrl+`", Key::Backtick, Modifiers::COMMAND, "external_terminal"),
            ("Alt+F12", Key::F12, Modifiers::ALT, "external_terminal"),
            ("Ctrl+,", Key::Comma, Modifiers::COMMAND, "settings"),
            ("Ctrl+Alt+S", Key::S, Modifiers::COMMAND.plus(Modifiers::ALT), "settings"),
            ("Ctrl+Shift+B", Key::B, Modifiers::COMMAND.plus(Modifiers::SHIFT), "build"),
            ("Ctrl+F9", Key::F9, Modifiers::COMMAND, "build"),
            ("Shift+F10", Key::F10, Modifiers::SHIFT, "run"),
            ("F5", Key::F5, Modifiers::NONE, "dbg_continue"),
            ("F9", Key::F9, Modifiers::NONE, "dbg_continue"),
            ("Shift+F5", Key::F5, Modifiers::SHIFT, "dbg_stop"),
            ("Ctrl+F2", Key::F2, Modifiers::COMMAND, "dbg_stop"),
            ("F10", Key::F10, Modifiers::NONE, "dbg_next"),
            ("F8", Key::F8, Modifiers::NONE, "dbg_next"),
            ("F11", Key::F11, Modifiers::NONE, "dbg_step_in"),
            ("F7", Key::F7, Modifiers::NONE, "dbg_step_in"),
            ("Shift+F11", Key::F11, Modifiers::SHIFT, "dbg_step_out"),
            ("Shift+F8", Key::F8, Modifiers::SHIFT, "dbg_step_out"),
            ("Esc", Key::Escape, Modifiers::NONE, "escape"),
        ];
        let check = |name: &str, key: Key, mods: Modifiers, field: &str| {
            let mut ev = vec![press(key, mods)];
            let h = take_hotkeys(&mut ev, true);
            assert_eq!(pressed_fields(&h), vec![field], "{name} ({mods:?})");
            assert!(ev.is_empty(), "{name} key press must be consumed");
        };
        for (name, key, mods, field) in cases {
            // Check both the headless shape and the real backend shape (ctrl+command).
            check(name, *key, *mods, field);
            if mods.command {
                check(name, *key, backend_ctrl(*mods), field);
            }
        }
    }

    #[test]
    fn missing_feature_shortcuts_stay_unbound() {
        let untouched: &[(&str, Key, Modifiers)] = &[
            ("Ctrl+Z undo (native TextEdit)", Key::Z, Modifiers::COMMAND),
            ("Ctrl+Shift+Z redo (native TextEdit)", Key::Z, Modifiers::COMMAND.plus(Modifiers::SHIFT)),
            ("Ctrl+Y redo (native TextEdit)", Key::Y, Modifiers::COMMAND),
            ("Ctrl+C copy", Key::C, Modifiers::COMMAND),
            ("Ctrl+V paste", Key::V, Modifiers::COMMAND),
            ("Ctrl+X cut", Key::X, Modifiers::COMMAND),
            ("Ctrl+A select all", Key::A, Modifiers::COMMAND),
            ("Tab focus/indent", Key::Tab, Modifiers::NONE),
            ("Shift+Tab (composer mode switch / editor outdent)", Key::Tab, Modifiers::SHIFT),
            ("Ctrl+F in-file find (missing)", Key::F, Modifiers::COMMAND),
            ("Ctrl+H in-file replace (missing)", Key::H, Modifiers::COMMAND),
            ("Ctrl+G go to line (missing)", Key::G, Modifiers::COMMAND),
            ("Ctrl+Shift+A actions (missing)", Key::A, Modifiers::COMMAND.plus(Modifiers::SHIFT)),
            ("Ctrl+D multi-cursor (missing)", Key::D, Modifiers::COMMAND),
            ("Ctrl+/ comment (missing)", Key::Slash, Modifiers::COMMAND),
            ("Alt+Enter quick fix (missing)", Key::Enter, Modifiers::ALT),
            ("Shift+F6 rename (missing)", Key::F6, Modifiers::SHIFT),
            ("F2 rename (missing)", Key::F2, Modifiers::NONE),
            ("Ctrl+Space completion (missing)", Key::Space, Modifiers::COMMAND),
            ("Ctrl+Shift+K delete line (missing)", Key::K, Modifiers::COMMAND.plus(Modifiers::SHIFT)),
            ("Ctrl+K chord prefix (missing)", Key::K, Modifiers::COMMAND),
            ("plain W typing", Key::W, Modifiers::NONE),
            ("plain N typing", Key::N, Modifiers::NONE),
            ("Shift+N typing", Key::N, Modifiers::SHIFT),
            ("Ctrl+Shift+N (unbound)", Key::N, Modifiers::COMMAND.plus(Modifiers::SHIFT)),
            ("Ctrl+Alt+N (unbound)", Key::N, Modifiers::COMMAND.plus(Modifiers::ALT)),
            ("Alt+2 (unbound)", Key::Num2, Modifiers::ALT),
        ];
        let check = |name: &str, key: Key, mods: Modifiers| {
            let mut ev = vec![press(key, mods)];
            let h = take_hotkeys(&mut ev, true);
            assert!(pressed_fields(&h).is_empty(), "{name} ({mods:?}) must not trigger a shortcut");
            assert_eq!(ev.len(), 1, "{name} ({mods:?}) must not be consumed");
        };
        for (name, key, mods) in untouched {
            check(name, *key, *mods);
            if mods.command {
                check(name, *key, backend_ctrl(*mods));
            }
        }
    }

    #[test]
    fn alt_1_drops_its_companion_text_event_only() {
        // Windows delivers Alt+1 as WM_SYSKEYDOWN + WM_SYSCHAR, so the frame carries both
        // the key event and a modifier-less Text("1"); both must be swallowed together.
        let mut ev = vec![press(Key::Num1, Modifiers::ALT), egui::Event::Text("1".into())];
        let h = take_hotkeys(&mut ev, true);
        assert_eq!(pressed_fields(&h), vec!["open_files"]);
        assert!(ev.is_empty(), "Alt+1 must not leak its character into the focused field");

        // A plain typed "1" (no Alt key event) passes through untouched.
        let mut ev = vec![egui::Event::Text("1".into()), press(Key::Num1, Modifiers::NONE)];
        let h = take_hotkeys(&mut ev, true);
        assert!(pressed_fields(&h).is_empty());
        assert_eq!(ev.len(), 2);
    }

    #[test]
    fn escape_defers_to_the_search_box_when_disallowed() {
        let mut ev = vec![press(Key::Escape, Modifiers::NONE)];
        let h = take_hotkeys(&mut ev, false);
        assert!(!h.escape);
        assert_eq!(ev.len(), 1);
        let h = take_hotkeys(&mut ev, true);
        assert!(h.escape);
        assert!(ev.is_empty());
    }

    #[test]
    fn tab_cycle_wraps_and_skips_single_tab() {
        assert_eq!(cycled_tab_index(0, None, true), None);
        assert_eq!(cycled_tab_index(1, Some(0), true), None);
        assert_eq!(cycled_tab_index(1, Some(0), false), None);
        assert_eq!(cycled_tab_index(3, Some(0), true), Some(1));
        assert_eq!(cycled_tab_index(3, Some(2), true), Some(0));
        assert_eq!(cycled_tab_index(3, Some(0), false), Some(2));
        assert_eq!(cycled_tab_index(3, Some(1), false), Some(0));
        assert_eq!(cycled_tab_index(3, None, true), Some(0));
        assert_eq!(cycled_tab_index(3, None, false), Some(2));
    }
}

#[cfg(test)]
mod interaction_tests {
    use super::*;
    use crate::theme::ThemeId;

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
    fn deepen_darkens_light_themes_and_lightens_the_dark_theme() {
        let light = ThemeId::Light.palette();
        let dark = ThemeId::Black.palette();
        for pal in [ThemeId::Light, ThemeId::Cream, ThemeId::Green].iter().map(|t| t.palette()) {
            let d = deepen(pal.surface_3, pal, 0.12);
            assert!(luminance(d) < luminance(pal.surface_3), "light theme hover must darken");
        }
        let d = deepen(dark.surface_3, dark, 0.12);
        assert!(luminance(d) > luminance(dark.surface_3), "dark theme hover must lighten");
        // Alpha is preserved.
        let half = alpha(Color32::from_rgb(10, 20, 30), 128);
        assert_eq!(deepen(half, light, 0.2).a(), 128);
    }

    #[test]
    fn every_button_kind_changes_colour_on_hover_and_press() {
        let kinds = [Btn::Primary, Btn::Soft, Btn::Ghost, Btn::Danger, Btn::DangerGhost, Btn::Subtle];
        for theme in ThemeId::ALL {
            let pal = theme.palette();
            for kind in kinds {
                let idle = btn_colors_for(pal, kind, BtnState::Idle);
                let hover = btn_colors_for(pal, kind, BtnState::Hover);
                let pressed = btn_colors_for(pal, kind, BtnState::Pressed);
                assert_ne!(hover, idle, "{} {kind:?}: hover must differ from idle", theme.id());
                assert_ne!(pressed, hover, "{} {kind:?}: pressed must differ from hover", theme.id());
                assert_eq!(btn_state_colors(pal, kind), [idle, hover, pressed]);
                // Rows: hover previews selection, pressed steps up to the primary tint.
                let rows = row_button_states(pal, pal.text_2);
                assert_eq!(rows[1].0, pal.selected);
                assert_eq!(rows[2].0, pal.primary_soft_2);
                assert_ne!(rows[0], rows[1]);
                assert_ne!(rows[1], rows[2]);
            }
        }
    }

    #[test]
    fn button_states_keep_readable_label_contrast() {
        let kinds = [Btn::Primary, Btn::Soft, Btn::Ghost, Btn::Danger, Btn::DangerGhost, Btn::Subtle];
        for theme in ThemeId::ALL {
            let pal = theme.palette();
            for kind in kinds {
                for (state, min) in [(BtnState::Idle, 4.5), (BtnState::Hover, 4.0), (BtnState::Pressed, 4.5)] {
                    let (fill, fg, _) = btn_colors_for(pal, kind, state);
                    // A transparent fill shows the surface behind the label.
                    let bg = if fill.a() == 0 { pal.surface } else { fill };
                    let ratio = contrast(fg, bg);
                    assert!(ratio >= min, "{} {kind:?} {state:?}: label contrast {ratio:.2}:1 is below {min}:1 (fg {:?} on {:?})", theme.id(), fg, bg);
                }
            }
        }
    }

    #[test]
    fn click_ripple_envelope_expands_and_fades() {
        assert!(click_ripple_frame(-0.01).is_none());
        assert!(click_ripple_frame(CLICK_RIPPLE_SECS).is_none());
        assert!(click_ripple_frame(CLICK_RIPPLE_SECS + 1.0).is_none());
        let (r0, a0) = click_ripple_frame(0.0).expect("ripple starts immediately");
        assert!((r0 - CLICK_RIPPLE_R0).abs() < 1e-3);
        assert_eq!(a0 as f32, CLICK_RIPPLE_ALPHA);
        let (rm, am) = click_ripple_frame(CLICK_RIPPLE_SECS / 2.0).expect("ripple mid-way");
        assert!(rm > r0 && rm < CLICK_RIPPLE_R1, "radius grows: {r0} -> {rm}");
        assert!(am < a0 && am > 0, "alpha fades: {a0} -> {am}");
        let (r_end, a_end) = click_ripple_frame(CLICK_RIPPLE_SECS - 1e-4).expect("ripple near the end");
        assert!(r_end > rm && r_end <= CLICK_RIPPLE_R1 + 1e-3);
        assert!(a_end < am);
        // Monotonic expansion and fade across the whole animation.
        let mut prev_r = 0.0_f32;
        let mut prev_a = u8::MAX;
        for i in 0..20 {
            let t = CLICK_RIPPLE_SECS * i as f64 / 20.0;
            let (r, a) = click_ripple_frame(t).unwrap();
            assert!(r >= prev_r, "radius must not shrink");
            assert!(a <= prev_a, "alpha must not rise");
            prev_r = r;
            prev_a = a;
        }
    }
}

#[cfg(test)]
mod sash_tests {
    use super::*;

    const MAX: f32 = 900.0;

    #[test]
    fn open_drag_right_widens_and_clamps() {
        // 1:1 pointer tracking between the minimum and the maximum width.
        assert_eq!(sash_drag_state(true, 240.0, 272.0, SIDE_MIN_W, MAX), (true, 272.0));
        assert_eq!(sash_drag_state(true, 240.0, SIDE_MIN_W, SIDE_MIN_W, MAX), (true, SIDE_MIN_W));
        assert_eq!(sash_drag_state(true, 240.0, 900.0, SIDE_MIN_W, MAX), (true, MAX));
        // Never wider than the window allows.
        assert_eq!(sash_drag_state(true, 240.0, 900.0, SIDE_MIN_W, 184.0), (true, 184.0));
    }

    #[test]
    fn open_drag_left_below_threshold_collapses_and_keeps_last_width() {
        assert_eq!(sash_drag_state(true, 240.0, SIDE_COLLAPSE_AT, SIDE_MIN_W, MAX), (true, SIDE_MIN_W));
        let (open, w) = sash_drag_state(true, 240.0, SIDE_COLLAPSE_AT - 0.5, SIDE_MIN_W, MAX);
        assert!(!open, "dragging below SIDE_COLLAPSE_AT snaps the sidebar shut");
        assert_eq!(w, 240.0, "collapse keeps the last expanded width for the next reopen");
        // Dragging further left never overwrites the stored width with a tiny value.
        assert_eq!(sash_drag_state(true, 240.0, 0.0, SIDE_MIN_W, MAX), (false, 240.0));
        assert_eq!(sash_drag_state(true, 240.0, -30.0, SIDE_MIN_W, MAX), (false, 240.0));
    }

    #[test]
    fn continuing_the_same_drag_right_reopens_at_min_width() {
        // Same drag (started open): once collapsed, crossing the collapse threshold back to
        // the right re-opens the sidebar at the minimum width, then tracks the pointer.
        assert_eq!(sash_drag_state(true, 240.0, SIDE_COLLAPSE_AT + 1.0, SIDE_MIN_W, MAX), (true, SIDE_MIN_W));
        assert_eq!(sash_drag_state(true, 240.0, 200.0, SIDE_MIN_W, MAX), (true, 200.0));
        // A resting pointer reproduces the same state on the following frame (no flicker).
        for x in [0.0, 60.0, SIDE_COLLAPSE_AT - 1.0, SIDE_COLLAPSE_AT + 1.0, 180.0] {
            let a = sash_drag_state(true, 240.0, x, SIDE_MIN_W, MAX);
            let b = sash_drag_state(true, a.1, x, SIDE_MIN_W, MAX);
            assert_eq!(a, b, "frame N+1 with the pointer resting at {x} must reproduce frame N");
        }
    }

    #[test]
    fn collapsed_drag_stays_closed_within_threshold_and_opens_past_it() {
        assert_eq!(sash_drag_state(false, 240.0, 0.0, SIDE_MIN_W, MAX), (false, 240.0));
        assert_eq!(sash_drag_state(false, 240.0, SIDE_OPEN_DRAG_AT, SIDE_MIN_W, MAX), (false, 240.0));
        assert_eq!(sash_drag_state(false, 240.0, SIDE_OPEN_DRAG_AT + 1.0, SIDE_MIN_W, MAX), (true, SIDE_MIN_W));
        assert_eq!(sash_drag_state(false, 240.0, 200.0, SIDE_MIN_W, MAX), (true, 200.0));
        // A resting pointer reproduces the same state on the following frame (no flicker).
        for x in [0.0, 23.0, 25.0, 100.0] {
            let a = sash_drag_state(false, 240.0, x, SIDE_MIN_W, MAX);
            let b = sash_drag_state(false, a.1, x, SIDE_MIN_W, MAX);
            assert_eq!(a, b, "frame N+1 with the pointer resting at {x} must reproduce frame N");
        }
    }

    #[test]
    fn drag_threshold_is_chosen_from_where_the_drag_started() {
        // Pressing the collapsed sash on the rail edge starts a pull-out drag.
        assert!(!sash_drag_started_open(Some(0.0), true));
        assert!(!sash_drag_started_open(Some(-SASH_GRAB_HALF), true));
        assert!(!sash_drag_started_open(Some(SASH_GRAB_HALF), true));
        // Pressing the open sash (SIDE_MIN_W or more px from the rail) starts a resize drag.
        assert!(sash_drag_started_open(Some(SIDE_MIN_W), false));
        assert!(sash_drag_started_open(Some(SIDE_MIN_W - SASH_GRAB_HALF), false));
        assert!(sash_drag_started_open(Some(240.0), false));
        // No press origin recorded: fall back to the live state.
        assert!(sash_drag_started_open(None, true));
        assert!(!sash_drag_started_open(None, false));
    }

    #[test]
    fn double_click_width_is_clamped_to_the_available_max() {
        assert_eq!(SIDE_DEFAULT_W.clamp(SIDE_MIN_W, 360.0), 240.0);
        assert_eq!(SIDE_DEFAULT_W.clamp(SIDE_MIN_W, 184.0), 184.0);
        assert_eq!(SIDE_DEFAULT_W.clamp(SIDE_MIN_W, 200.0), 200.0);
    }
}

#[cfg(test)]
mod split_view_tests {
    use super::*;

    #[test]
    fn split_panes_are_side_by_side_when_wide_and_stack_when_narrow() {
        let content = Rect::from_min_max(pos2(284.0, 84.0), pos2(1280.0, 800.0));
        let (chat, file, vertical) = split_pane_rects(content);
        assert!(!vertical, "wide main column splits side by side");
        assert!(chat.width() >= 300.0 && file.width() >= 300.0);
        assert!((chat.width() - file.width()).abs() <= 1.0, "50/50 split");
        assert!((chat.right() - file.left()).abs() <= 1.0, "1 px divider between the panes");
        assert_eq!(chat.left(), content.left());
        assert_eq!(file.right(), content.right());
        assert_eq!(file.top(), content.top());
        assert_eq!(chat.height(), content.height());
        assert_eq!(file.height(), content.height());

        // Narrow main column: stacks chat above the file pane instead of squeezing both.
        let narrow = Rect::from_min_max(pos2(44.0, 84.0), pos2(44.0 + 500.0, 700.0));
        let (chat, file, vertical) = split_pane_rects(narrow);
        assert!(vertical, "narrow main column stacks vertically");
        assert_eq!(chat.left(), narrow.left());
        assert_eq!(chat.width(), narrow.width());
        assert_eq!(file.width(), narrow.width());
        assert!((chat.bottom() - file.top()).abs() <= 1.0, "1 px divider between stacked panes");
        assert!((chat.height() - file.height()).abs() <= 1.0, "50/50 vertical split");
        // The two-pane side-by-side threshold is inclusive at 2 * min pane + divider.
        let tight = Rect::from_min_max(pos2(0.0, 0.0), pos2(600.0, 500.0));
        assert!(split_pane_rects(tight).2);
        let threshold = Rect::from_min_max(pos2(0.0, 0.0), pos2(SPLIT_MIN_PANE_W * 2.0 + 1.0, 500.0));
        assert!(!split_pane_rects(threshold).2);
    }
}

#[cfg(test)]
mod chat_dock_tests {
    use super::*;

    #[test]
    fn chat_drop_zones_partition_the_body_and_map_pointer_to_dock() {
        let body = Rect::from_min_max(pos2(0.0, 36.0), pos2(1280.0, 800.0));
        let zones = chat_drop_zones(body, 286.0);
        assert_eq!(zones.sidebar.left(), body.left());
        assert_eq!(zones.sidebar.right(), 286.0);
        assert_eq!(zones.sidebar.bottom(), body.bottom());
        assert_eq!(zones.main.left(), 286.0);
        assert_eq!(zones.main.right(), body.right());
        assert_eq!(zones.main.top(), body.top());
        assert_eq!(zones.main.bottom(), body.bottom() - CHAT_FLOAT_STRIP_H);
        assert_eq!(zones.float.left(), 286.0);
        assert_eq!(zones.float.top(), body.bottom() - CHAT_FLOAT_STRIP_H);
        assert_eq!(zones.float.bottom(), body.bottom());
        assert_eq!(chat_drop_zone(&zones, pos2(120.0, 400.0)), Some(ChatDock::Sidebar));
        assert_eq!(chat_drop_zone(&zones, pos2(800.0, 300.0)), Some(ChatDock::Main));
        assert_eq!(chat_drop_zone(&zones, pos2(800.0, 780.0)), Some(ChatDock::Float));
        assert_eq!(chat_drop_zone(&zones, pos2(-5.0, 300.0)), None, "outside the body drops nowhere");
        // A very narrow body still yields ordered, non-overlapping zones without panicking.
        let tiny = Rect::from_min_max(pos2(0.0, 0.0), pos2(100.0, 80.0));
        let z = chat_drop_zones(tiny, 286.0);
        assert!(z.sidebar.right() <= z.main.left());
        assert!(z.main.left() <= z.float.left());
        assert!(z.main.bottom() <= z.float.top());
    }

    #[test]
    fn default_float_rect_is_centred_and_clamps_into_the_body() {
        let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(1280.0, 800.0));
        let r = default_chat_float_rect(screen);
        let body = window_body(screen);
        assert!(body.contains_rect(r), "default float rect {r:?} inside body {body:?}");
        assert!((r.width() - CHAT_FLOAT_W).abs() < 0.01 && (r.height() - CHAT_FLOAT_H).abs() < 0.01);
        assert!((r.center().x - body.center().x).abs() < 0.01 && (r.center().y - body.center().y).abs() < 0.01);
        // Small windows shrink the panel to fit instead of overflowing.
        let small = Rect::from_min_max(pos2(0.0, 0.0), pos2(600.0, 420.0));
        let r = default_chat_float_rect(small);
        assert!(window_body(small).contains_rect(r), "small window float rect {r:?} fits");
        // Clamping enforces the 320×320 minimum and keeps the panel inside the body.
        let tiny = Rect::from_min_size(pos2(1270.0, 790.0), vec2(20.0, 20.0));
        let c = clamp_chat_float(tiny, body);
        assert_eq!((c.width(), c.height()), (CHAT_FLOAT_MIN_W, CHAT_FLOAT_MIN_H));
        assert!(body.contains_rect(c), "clamped float rect {c:?} stays inside {body:?}");
    }
}

#[cfg(test)]
mod viewport_selection_tests {
    use super::*;
    use egui::text_selection::LabelSelectionState;
    use egui::{Event, PointerButton, Pos2, RawInput, Rect};

    fn frame(ctx: &egui::Context, time: f64, events: Vec<Event>) {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(400.0, 200.0));
        let input = RawInput { screen_rect: Some(screen), time: Some(time), events, ..Default::default() };
        let _ = ctx.run(input, |ctx| {
            egui::Area::new(egui::Id::new("select-test")).fixed_pos(pos2(20.0, 20.0)).show(ctx, |ui| {
                ui.add(egui::Label::new("hello selectable world").selectable(true));
            });
        });
    }

    #[test]
    fn child_viewport_pass_does_not_clear_main_label_selection() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        frame(&ctx, 0.0, vec![]);
        frame(&ctx, 0.1, vec![Event::PointerMoved(pos2(24.0, 29.0))]);
        frame(&ctx, 0.2, vec![Event::PointerButton { pos: pos2(24.0, 29.0), button: PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE }]);
        frame(&ctx, 0.3, vec![Event::PointerMoved(pos2(140.0, 29.0))]);
        assert!(ctx.plugin::<LabelSelectionState>().lock().has_selection(), "main viewport has an active label selection before the child pass");

        ctx.set_embed_viewports(false);
        let child = egui::ViewportId::from_hash_of("tea-test-child");
        with_viewport_label_selection(&ctx, child, || {
            assert!(!ctx.plugin::<LabelSelectionState>().lock().has_selection(), "child viewport starts with its own selection state");
            // Simulate the child pass clearing/modifying its own state.
            ctx.plugin::<LabelSelectionState>().lock().clear_selection();
        });
        assert!(ctx.plugin::<LabelSelectionState>().lock().has_selection(), "main selection survives the nested child viewport pass");
        ctx.set_embed_viewports(true);
    }
}

#[cfg(test)]
mod truncate_width_tests {
    use super::*;

    /// The original glyph-by-glyph implementation, kept verbatim as the equivalence oracle.
    fn reference_truncate_width(painter: &egui::Painter, s: &str, font: FontId, max_w: f32) -> String {
        let flat: String = s.chars().map(|c| if c == '\n' || c == '\r' || c == '\t' { ' ' } else { c }).collect();
        if max_w <= 0.0 {
            return String::new();
        }
        let full = painter.layout_no_wrap(flat.clone(), font.clone(), Color32::WHITE);
        if full.size().x <= max_w {
            return flat;
        }
        let ell_w = painter.layout_no_wrap("…".to_string(), font.clone(), Color32::WHITE).size().x;
        let mut out = String::new();
        let mut w = 0.0_f32;
        for ch in flat.chars() {
            let cw = painter.layout_no_wrap(ch.to_string(), font.clone(), Color32::WHITE).size().x;
            if w + cw + ell_w > max_w {
                break;
            }
            out.push(ch);
            w += cw;
        }
        out.push('…');
        out
    }

    #[test]
    fn cached_truncate_width_matches_the_glyph_by_glyph_reference() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let samples = [
            "src/very/long/path/to/some/module/file_name_that_overflows.rs",
            "短いテキストと長いファイル名のテスト — 中文混排 with ASCII tail 1234567890",
            "a\tb\nc\rd",
            "simple",
            "uniform_width_monospace_label_0123456789_0123456789_0123456789",
        ];
        let fonts = [FontId::proportional(12.0), FontId::monospace(11.0), FontId::proportional(10.5)];
        let widths = [0.0_f32, 12.0, 40.0, 120.0, 240.0, 600.0];
        let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0))), ..Default::default() };
        let mut checked = 0;
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let painter = ui.painter();
                for font in &fonts {
                    for s in samples {
                        for &max_w in &widths {
                            let want = reference_truncate_width(painter, s, font.clone(), max_w);
                            let got = truncate_width(painter, s, font.clone(), max_w);
                            assert_eq!(got, want, "first call font={font:?} max_w={max_w} text={s:?}");
                            let again = truncate_width(painter, s, font.clone(), max_w);
                            assert_eq!(again, want, "cached call font={font:?} max_w={max_w} text={s:?}");
                            checked += 1;
                        }
                    }
                }
            });
        });
        assert!(checked >= 80, "checked {checked} truncation cases");
    }
}

#[cfg(test)]
#[path = "props_ui.rs"]
mod props;
