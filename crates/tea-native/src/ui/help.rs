//! Built-in Help documentation window (`Help → Documentation`).
//!
//! The document itself lives in the repository-level `docs/HELP.md` and is embedded with
//! `include_str!`. It holds two language sections separated by [`ZH_MARKER`] / [`EN_MARKER`]:
//! Chinese for the `zh` UI language and English for every other language. It is rendered
//! with the same safe Markdown renderer as assistant replies ([`crate::ui::markdown::draw`]),
//! so the in-app help and the repo file stay in sync by construction.
//!
//! The window is a non-modal, draggable floating card exactly like the settings sheet and
//! the small dialogs (`ui::overlays`): it lives in `Order::Middle`, remembers its position
//! in `NativeApp::floating_positions` under [`WINDOW_ID`], records its rect in
//! `NativeApp::window_rects`, and is raised above the other windows by
//! `overlays::raise_window`. The open state is kept in egui temporary data, so wiring only
//! needs:
//! 1. `pub mod help;` and a `help::draw(app, ctx);` call in `ui::draw` (after
//!    `overlays::draw` / `settings::draw`, before `overlays::draw_approval_modal`),
//! 2. a Help-menu action whose handler calls [`open`],
//! 3. an Esc branch in `ui::handle_shortcuts` that calls [`close`] when [`is_open`].

use eframe::egui::{self, pos2, vec2, Align, CornerRadius, FontId, Layout, Margin, Rect, RichText, Stroke};

use crate::app::NativeApp;
use crate::i18n::{self, Lang};

/// Window id: the key used for `floating_positions` / `window_rects` and the `Order::Middle`
/// area / layer id (`overlays::window_area_id` maps an unknown id to itself, so
/// `overlays::raise_window(ctx, WINDOW_ID)` targets this window).
pub(crate) const WINDOW_ID: &str = "help";

/// Window title dictionary key. Falls back to the key itself when a dictionary has no entry
/// yet (`help` keeps its own zh fallback below so the header is localized even before the
/// key lands in the dictionaries).
const TITLE_KEY: &str = "Documentation";

/// Bilingual help document (single source of truth for the app window and the repo file).
const HELP_DOC: &str = include_str!("../../../../docs/HELP.md");
/// Section markers inside [`HELP_DOC`] (zh first, then en).
const ZH_MARKER: &str = "<!-- lang:zh -->";
const EN_MARKER: &str = "<!-- lang:en -->";

/// Preferred outer height of the help card; shrinks with small screens.
const PREFERRED_H: f32 = 660.0;
const MIN_W: f32 = 420.0;
const MAX_W: f32 = 840.0;
/// Card chrome around the scrollable document body, subtracted from the card height:
/// 20 px top + 20 px bottom frame inner margin, 2 px frame stroke (1 px per side), the 28 px
/// title row (`ui.horizontal` is at least `interact_size.y` tall), the 8 px default item
/// spacing after that row and the explicit 2 px `add_space` before the scroll area.
const CHROME_H: f32 = 80.0;

fn open_id() -> egui::Id {
    egui::Id::new("tea-help-doc")
}

fn scroll_reset_id() -> egui::Id {
    egui::Id::new("tea-help-doc-scroll-top")
}

/// The help document for the UI language `lang`: Chinese for `zh`, English for every other
/// language. Slices the embedded `'static` document (no allocation; markers excluded).
pub(crate) fn doc_for(lang: Lang) -> &'static str {
    if let (Some(zh), Some(en)) = (HELP_DOC.find(ZH_MARKER).map(|i| i + ZH_MARKER.len()), HELP_DOC.find(EN_MARKER)) {
        if zh <= en {
            return if lang == Lang::Zh { HELP_DOC[zh..en].trim() } else { HELP_DOC[en + EN_MARKER.len()..].trim() };
        }
    }
    HELP_DOC.trim()
}

fn window_title() -> String {
    let title = i18n::t(TITLE_KEY);
    if title == TITLE_KEY && i18n::lang() == Lang::Zh {
        "帮助文档".to_string()
    } else {
        title
    }
}

/// Is the Help window open? (State lives in egui temporary data, so `NativeApp` needs no
/// field for it; reading it every frame from [`draw`] also keeps the temp entry alive.)
pub(crate) fn is_open(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(open_id()).unwrap_or(false))
}

/// Open the Help window and bring it to the front (also when it is already open but covered
/// by the main surface or another window). Scrolls back to the top of the document.
pub(crate) fn open(ctx: &egui::Context) {
    ctx.data_mut(|d| {
        d.insert_temp(open_id(), true);
        d.insert_temp(scroll_reset_id(), true);
    });
    crate::ui::overlays::raise_window(ctx, WINDOW_ID);
}

/// Close the Help window (header × or the Esc branch in `ui::handle_shortcuts`).
pub(crate) fn close(ctx: &egui::Context) {
    ctx.data_mut(|d| d.insert_temp(open_id(), false));
}

/// Open when closed, close when open (kept for the unit tests; the menu always calls
/// [`open`] so an already-open but covered window is raised instead of closed).
#[cfg(test)]
pub(crate) fn toggle(ctx: &egui::Context) {
    if is_open(ctx) {
        close(ctx);
    } else {
        open(ctx);
    }
}

/// Draw the Help window when open. Called from `ui::draw` after `overlays::draw` /
/// `settings::draw` and before `overlays::draw_approval_modal` (the fail-closed approval
/// modal stays on top).
pub(crate) fn draw(app: &mut NativeApp, ctx: &egui::Context) {
    if !is_open(ctx) {
        return;
    }
    // Fallback for builds whose `handle_shortcuts` has no Help branch yet: in the normal
    // flow `handle_shortcuts` (or the focused title-bar search box) already consumed Esc
    // before this draw runs, so this only fires when the key event is still queued.
    if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
        close(ctx);
        return;
    }
    let pal = app.theme.palette();
    let screen = ctx.content_rect();
    let w = (screen.width() - 96.0).clamp(MIN_W, MAX_W);
    let h = (screen.height() - 104.0).clamp(240.0, PREFERRED_H);
    let inner_w = w - 40.0;
    let body_h = (h - CHROME_H).max(80.0);
    // Remembered position + this frame's title-row drag, clamped into the screen.
    let (pos, dragging) = crate::ui::overlays::float_pos(app, ctx, WINDOW_ID, w, h);
    // Set by `open`: start a freshly opened document at the top (later frames keep the
    // user's scroll position in egui's ScrollArea state).
    let reset_scroll = ctx.data_mut(|d| d.remove_temp::<bool>(scroll_reset_id()).unwrap_or(false));
    let mut close_clicked = false;
    let area = egui::Area::new(egui::Id::new(WINDOW_ID)).order(egui::Order::Middle).fixed_pos(pos).show(ctx, |ui| {
        egui::Frame::new()
            .fill(pal.surface)
            .stroke(Stroke::new(1.0_f32, pal.border))
            .corner_radius(CornerRadius::same(crate::ui::R_XXL))
            .inner_margin(Margin::same(20))
            .shadow(egui::Shadow { offset: [0, 14], blur: 46, spread: 0, color: pal.shadow_color() })
            .show(ui, |ui| {
                ui.set_width(inner_w);
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    // Title row. The whole card-top strip (including the 20 px frame margin
                    // above the title) drags the window; the × button and the scrollable body
                    // are registered afterwards and win pointer interaction on their rects.
                    let top_left = ui.cursor().min;
                    let strip = Rect::from_min_size(pos2(top_left.x - 20.0, top_left.y - 20.0), vec2(inner_w + 40.0, 20.0 + 32.0));
                    let _ = crate::ui::overlays::drag_region(ui, WINDOW_ID, strip);
                    ui.horizontal(|ui| {
                        // Keep a long localized title clear of the right-aligned × button.
                        let spacing = ui.spacing().item_spacing.x;
                        let title_max = (ui.available_width() - 24.0 - spacing - 4.0).max(60.0);
                        let title = crate::ui::truncate_width(ui.painter(), &window_title(), FontId::proportional(15.5), title_max);
                        ui.add(egui::Label::new(RichText::new(title).size(15.5).color(pal.text).strong()).selectable(false));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if crate::ui::icon_button(ui, pal, crate::icons::Icon::Close, 24.0, false, i18n::t("Close")).clicked() {
                                close_clicked = true;
                            }
                        });
                    });
                    ui.add_space(2.0);
                    // Solid scrollbar: reserve a gutter so the bar never overlays wide tables or
                    // code lines in the help document.
                    crate::ui::solid_scroll_style(ui);
                    let mut scroll = egui::ScrollArea::vertical()
                        .scroll_source(crate::ui::wheel_scroll())
                        .id_salt("help-doc-scroll")
                        .max_height(body_h)
                        .auto_shrink([false, false]);
                    if reset_scroll {
                        scroll = scroll.vertical_scroll_offset(0.0);
                    }
                    scroll.show(ui, |ui| {
                        ui.set_width(inner_w);
                        crate::ui::markdown::draw(ui, pal, doc_for(i18n::lang()));
                    });
                });
            });
    });
    crate::ui::overlays::commit_window(app, WINDOW_ID, pos, dragging, area.response.rect);
    if close_clicked {
        close(ctx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doc_is_split_into_chinese_and_english_sections() {
        let zh = doc_for(Lang::Zh);
        let en = doc_for(Lang::En);
        assert!(zh.starts_with("# Tea 使用帮助"), "zh section heading: {:?}", zh.chars().take(30).collect::<String>());
        assert!(zh.contains("快捷键") && zh.contains("te run") && zh.contains("te doctor") && zh.contains("te rpc") && zh.contains("te sessions"));
        assert!(!zh.contains(EN_MARKER) && !zh.contains(ZH_MARKER));
        assert!(en.starts_with("# Tea Help"), "en section heading: {:?}", en.chars().take(30).collect::<String>());
        assert!(en.contains("Keyboard shortcuts") && en.contains("te run") && en.contains("te doctor") && en.contains("te rpc") && en.contains("te sessions"));
        assert!(!en.contains(EN_MARKER) && !en.contains(ZH_MARKER));
        // Every non-Chinese UI language gets the English document.
        for lang in [Lang::En, Lang::Ja, Lang::Ko, Lang::Ru, Lang::Fr, Lang::De] {
            assert_eq!(doc_for(lang), en);
        }
    }

    #[test]
    fn doc_shortcut_table_covers_the_implemented_bindings() {
        for doc in [doc_for(Lang::Zh), doc_for(Lang::En)] {
            for key in [
                "Ctrl+P",
                "Ctrl+Shift+O",
                "Ctrl+Shift+F",
                "Ctrl+Shift+M",
                "Ctrl+Shift+E",
                "Alt+1",
                "Ctrl+B",
                "Ctrl+N",
                "Ctrl+W",
                "Ctrl+Tab",
                "Ctrl+Shift+Tab",
                "Ctrl+S",
                "Alt+F12",
                "Ctrl+,",
                "Ctrl+Alt+S",
                "Ctrl+Shift+B",
                "Ctrl+F9",
                "Shift+F10",
                "F5",
                "Shift+F5",
                "Ctrl+F2",
                "F10",
                "F11",
                "Shift+F11",
                "Shift+F8",
                "Ctrl+Z",
                "Ctrl+Y",
                "Ctrl+Shift+Z",
                "Shift+Enter",
                "Shift+Tab",
                "Esc",
            ] {
                assert!(doc.contains(key), "help doc misses shortcut {key}");
            }
            // Features Tea does not have must be documented as unbound, not listed as bindings.
            assert!(doc.contains("Ctrl+F") && doc.contains("Ctrl+Shift+P") && doc.contains("Ctrl+D"));
        }
    }

    #[test]
    fn open_close_toggle_state_lives_in_ctx_temp_data() {
        let ctx = egui::Context::default();
        assert!(!is_open(&ctx), "closed by default");
        open(&ctx);
        assert!(is_open(&ctx));
        close(&ctx);
        assert!(!is_open(&ctx));
        toggle(&ctx);
        assert!(is_open(&ctx));
        toggle(&ctx);
        assert!(!is_open(&ctx));
        // Opening re-arms the scroll-to-top reset consumed by the next draw.
        open(&ctx);
        assert!(ctx.data_mut(|d| d.remove_temp::<bool>(scroll_reset_id()).unwrap_or(false)));
        close(&ctx);
    }
}
