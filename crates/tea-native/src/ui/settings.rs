//! Settings hub overlay: category home + sub-pages (Appearance & language, Models &
//! API provider profiles, Prompts). The former New session settings, Workspace trust and
//! Host/balance/session pages are now small dialogs (`crate::ui::overlays::draw_dialog`)
//! that reuse the content functions below (`session_defaults`, `trust`, `about`).

use eframe::egui::{self, pos2, vec2, Align, Align2, Color32, CornerRadius, FontId, Layout, Margin, Rect, RichText, ScrollArea, Sense, Stroke, Ui, UiBuilder};
use serde_json::{json, Value};

use crate::app::{ActivityTab, ComposerMode, Dialog, NativeApp, ProfileDraft, ProfileView, PromptDraft, SettingsPage};
use crate::i18n::{self, t, tv, Lang};
use crate::icons::{self, Icon};
use crate::theme::{Palette, ThemeId};
use crate::ui::{hand_cursor, Btn};

fn page_title(p: SettingsPage) -> &'static str {
    match p {
        SettingsPage::Home => "Settings",
        SettingsPage::Appearance => "Appearance & language",
        SettingsPage::Providers => "Models & API",
        SettingsPage::Prompts => "Prompts",
        SettingsPage::Skills => "Skills",
        SettingsPage::Plugins => "Plugins",
        SettingsPage::Mcp => "MCP services",
        SettingsPage::ComputerUse => "Computer Use",
        SettingsPage::AgentSession => "Agent & session",
        SettingsPage::Trust => "Workspace trust",
        SettingsPage::Host => "Usage & runtime",
        SettingsPage::Agents => "Agents",
        SettingsPage::AgentTrace => "Agent Trace",
        SettingsPage::About => "About Tea",
    }
}

fn page_sub(p: SettingsPage) -> &'static str {
    match p {
        SettingsPage::Home => "",
        SettingsPage::Appearance => "Theme palette and interface language",
        SettingsPage::Providers => "OpenAI-compatible and Anthropic endpoints with their API keys",
        SettingsPage::Prompts => "Saved prompt templates — click one to insert it into the composer",
        SettingsPage::Skills => "Installed skills and the bundled catalog — install, remove or inspect",
        SettingsPage::Plugins => "Installed plugins and the bundled catalog — install, enable, disable or inspect",
        SettingsPage::Mcp => "Installed MCP servers, plugin-provided MCP and marketplaces for Claude / Codex / DeepSeek",
        SettingsPage::ComputerUse => "Observe and control local apps with per-application consent",
        SettingsPage::AgentSession => "Agent permissions, reasoning, planning, verification and step budget for new and current sessions",
        SettingsPage::Trust => "Workspace trust, session safety and persisted approvals",
        SettingsPage::Host => "Provider balance and usage, sidecar host and the current session",
        SettingsPage::Agents => "Supported coding agents, local detection and ACP readiness",
        SettingsPage::AgentTrace => "Inspect what each agent sent to the model, what it thought and how it answered",
        SettingsPage::About => "App version, configuration directory and sidecar binary",
    }
}

/// Compact "Repositories" entry at the top of the Settings → Skills / Plugins pages: a
/// muted scope caption ("Skill repositories" on the Skills page, "Plugin repositories" on
/// the Plugins page) plus a Soft button that opens the non-modal Sources dialog scoped to
/// that page. The sidebar Skills / Plugins toolbars have their own scoped repositories
/// entry as well.
fn repositories_entry(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context, scope: &str) {
    let pal = app.theme.palette();
    let scope = crate::ui::sources::scope_of(scope);
    let title = t(crate::ui::sources::scope_title_key(scope));
    ui.horizontal(|ui| {
        // Truncate the caption to the room left beside the measured button so a long
        // translation never runs under / pushes out the right-aligned Repositories button.
        let btn_label = t("Repositories");
        let gap = ui.spacing().item_spacing.x;
        let btn_w = crate::ui::button_width(ui, &btn_label);
        let caption = crate::ui::truncate_width(ui.painter(), &title, FontId::proportional(11.5), (ui.available_width() - btn_w - gap - 4.0).max(40.0));
        ui.add(egui::Label::new(RichText::new(caption).size(11.5).color(pal.muted)).selectable(false))
            .on_hover_text(t(crate::ui::sources::scope_entry_tip_key(scope)));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if crate::ui::text_button(ui, pal, &btn_label, Btn::Soft, true).clicked() {
                app.open_sources(scope, ctx);
            }
        });
    });
    ui.add_space(6.0);
}

/// Opt-in security audit plugin (`tea-audit`) card on Settings → Plugins.
///
/// The audit engine is not compiled into Tea: the gates (`plugin_market`
/// install/enable, `skill` first-use, CLI install gates, `te audit ...`) are
/// dormant unless the plugin is installed, its engine binary was compiled and
/// it is enabled. This card is the explicit opt-in surface: "Install audit
/// plugin" downloads `plugins/tea-audit` from the Tea GitHub repository on
/// demand and compiles its standalone Rust engine with cargo; "Enable audit" /
/// "Disable audit" toggles the gate; the risk warning is always visible beside
/// those controls.
fn audit_plugin_card(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let status = tea_workspace::plugins::audit_plugin_status(&tea_workspace::config_dir());
    app.audit_plugin_rects.clear();
    egui::Frame::new()
        .fill(pal.surface_2)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(CornerRadius::same(crate::ui::R_MD))
        .inner_margin(egui::Margin::same(10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.add(egui::Label::new(RichText::new(t("Security audit plugin")).size(12.5).color(pal.text).strong()).selectable(false));
                    let active = status.enabled && status.ready;
                    let (label, fg, bg) = if active {
                        (t("Enabled"), pal.success, pal.success_soft)
                    } else if status.installed {
                        (t("Installed · disabled"), pal.warning, pal.warning_soft)
                    } else {
                        (t("Not installed"), pal.muted, pal.surface)
                    };
                    crate::ui::pill(ui, pal, &label, fg, bg, pal.border);
                    ui.add(egui::Label::new(RichText::new(format!("{} · JiuQing1134/tea plugins/tea-audit", status.name)).size(10.5).color(pal.muted)).selectable(false));
                });
                ui.add(
                    egui::Label::new(
                        RichText::new(t("Audits third-party skills, plugins and MCP servers before install or first use. Optional — not installed by default; downloaded on demand from the Tea GitHub repository (plugins/tea-audit)."))
                            .size(11.0)
                            .color(pal.muted),
                    )
                    .wrap(),
                );
                ui.add(
                    egui::Label::new(
                        RichText::new(t("Installing downloads the source and compiles its engine locally with cargo (a Rust toolchain is required)."))
                            .size(11.0)
                            .color(pal.muted),
                    )
                    .wrap(),
                );
                ui.add_space(4.0);
                // Risk warning: always visible above the install/enable/disable controls.
                egui::Frame::new()
                    .fill(pal.warning_soft)
                    .stroke(Stroke::new(1.0_f32, pal.warning))
                    .corner_radius(CornerRadius::same(crate::ui::R_SM))
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.add(
                            egui::Label::new(
                                RichText::new(t("Risk of enabling: the audit plugin contains realistic attack-command examples (PowerShell download / encoded commands) used as detection signatures. Antivirus software (e.g. Huorong) may falsely flag and delete these files or binaries containing them (Backdoor/Meterpreter.bd on 2026-12-29)."))
                                    .size(11.0)
                                    .color(pal.text),
                            )
                            .wrap(),
                        );
                        ui.add(
                            egui::Label::new(
                                RichText::new(t("When enabled, Tea sends the contents of third-party skills, plugins and MCP configs to your configured model for review, and may block installs or first uses until you trust that version."))
                                    .size(11.0)
                                    .color(pal.text),
                            )
                            .wrap(),
                        );
                    });
                ui.add_space(5.0);
                let busy = app.plugins.loading;
                ui.horizontal_wrapped(|ui| {
                    if status.installed {
                        if status.ready {
                            let verb = if status.enabled { "disable" } else { "enable" };
                            let label = t(if status.enabled { "Disable audit" } else { "Enable audit" });
                            let resp = crate::ui::text_button(ui, pal, &label, if status.enabled { Btn::Ghost } else { Btn::Soft }, !busy);
                            app.audit_plugin_rects.insert(verb.to_string(), resp.rect);
                            if resp.clicked() {
                                app.plugin_action(verb, &status.name, ctx);
                            }
                        } else {
                            // Source installed (e.g. from a plugin repository) but the
                            // engine binary was never compiled: offer an explicit build.
                            let build = crate::ui::text_button(ui, pal, &t("Build audit plugin"), Btn::Soft, !busy);
                            app.audit_plugin_rects.insert("build".to_string(), build.rect);
                            if build.clicked() {
                                app.plugin_action("build", &status.name, ctx);
                            }
                        }
                        let rm = crate::ui::text_button(ui, pal, &t("Remove audit plugin"), Btn::DangerGhost, !busy);
                        app.audit_plugin_rects.insert("remove".to_string(), rm.rect);
                        if rm.clicked() {
                            app.plugin_action("remove", &status.name, ctx);
                        }
                    } else {
                        let resp = crate::ui::text_button(ui, pal, &t("Install audit plugin"), Btn::Soft, !busy);
                        app.audit_plugin_rects.insert("install".to_string(), resp.rect);
                        if resp.clicked() {
                            app.plugin_action("install", &status.name, ctx);
                        }
                    }
                });
            });
        });
    ui.add_space(6.0);
}

/// Dedicated viewport id of the settings OS window (eframe immediate viewport).
pub(crate) fn viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("tea-settings-window")
}

/// Fixed inner size of the settings OS window. The settings window is a movable but
/// non-resizable panel (like a preferences window): dragging its edges must never resize it.
const WINDOW_W: f32 = 940.0;
const WINDOW_H: f32 = 660.0;

/// egui temp-data flag: is the settings OS viewport currently alive (shown this pass)?
fn live_id() -> egui::Id {
    egui::Id::new("tea-settings-window-live")
}

pub(crate) fn window_live(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(live_id()).unwrap_or(false))
}

fn set_window_live(ctx: &egui::Context, live: bool) {
    ctx.data_mut(|d| d.insert_temp(live_id(), live));
}

fn effective_page(app: &NativeApp) -> SettingsPage {
    if app.settings_page == SettingsPage::Home {
        SettingsPage::Appearance
    } else {
        app.settings_page
    }
}

/// Close the settings window from inside its own UI (Back / × / Esc / close request):
/// flips `settings_open` and, on desktop, hands focus back to the main Tea window so it
/// returns to the front.
pub(crate) fn close_settings(app: &mut NativeApp, ctx: &egui::Context) {
    if !app.settings_open {
        return;
    }
    app.settings_open = false;
    crate::ui::catalog::invalidate_agent_detection(ctx);
    if !ctx.embed_viewports() {
        ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Focus);
        ctx.request_repaint_of(egui::ViewportId::ROOT);
    }
}

/// Initial outer position of the settings window: centred on the main Tea window (so it
/// opens on the monitor the user is working on). When the main window lies on the primary
/// monitor the result is clamped into that monitor so the new window is never created
/// mostly off-screen; on multi-monitor setups the main window's monitor keeps it centred.
pub(crate) fn initial_window_pos(main_rect: Rect, monitor_size: Option<egui::Vec2>) -> egui::Pos2 {
    let mut p = pos2(main_rect.center().x - WINDOW_W / 2.0, main_rect.center().y - WINDOW_H / 2.0);
    if let Some(ms) = monitor_size {
        // `monitor_size` has no monitor origin, so only clamp when the main window is
        // clearly on the primary monitor (virtual-desktop origin 0,0).
        let on_primary = main_rect.min.x >= 0.0 && main_rect.min.y >= 0.0 && main_rect.right() <= ms.x && main_rect.bottom() <= ms.y;
        if on_primary {
            let max_x = (ms.x - WINDOW_W).max(0.0);
            let max_y = (ms.y - WINDOW_H).max(0.0);
            p.x = p.x.clamp(0.0, max_x);
            p.y = p.y.clamp(0.0, max_y);
        }
    }
    pos2(p.x.round(), p.y.round())
}

fn initial_window_pos_for(ctx: &egui::Context) -> Option<egui::Pos2> {
    let (main_rect, monitor) = ctx.input(|i| {
        let vp = i.viewport();
        (vp.outer_rect.or(vp.inner_rect), vp.monitor_size)
    });
    main_rect.map(|r| initial_window_pos(r, monitor))
}

fn viewport_builder(title: String, pos: Option<egui::Pos2>) -> egui::ViewportBuilder {
    let mut builder = egui::ViewportBuilder::default()
        .with_title(title)
        .with_inner_size([WINDOW_W, WINDOW_H])
        // Fixed size: min == max == inner size plus `resizable(false)` pins the window on
        // every backend (Windows/Linux ignore edge drags, X11 size hints, macOS style mask).
        .with_min_inner_size([WINDOW_W, WINDOW_H])
        .with_max_inner_size([WINDOW_W, WINDOW_H])
        .with_resizable(false)
        .with_maximized(false)
        .with_maximize_button(false)
        .with_app_id("dev.tea.settings");
    // Windows/Linux: Tea draws its own chrome (borderless window dragged from the content
    // header via `ViewportCommand::StartDrag`), matching the main Tea window. The window is
    // fixed-size and is never resized from its edges (`window_edges` is not called for it).
    // macOS keeps its native title bar and traffic lights; `with_resizable(false)` disables
    // native edge resizing there too.
    #[cfg(target_os = "macos")]
    {
        builder = builder.with_decorations(true);
    }
    #[cfg(not(target_os = "macos"))]
    {
        builder = builder.with_decorations(false);
    }
    if let Some(pos) = pos {
        builder = builder.with_position(pos);
    }
    builder
}

pub fn draw(app: &mut NativeApp, ctx: &egui::Context) {
    if !app.settings_open {
        // Leaving the settings sheet drops the cached Agents detection so the next entry
        // re-probes once (and Refresh re-probes explicitly).
        crate::ui::catalog::invalidate_agent_detection(ctx);
        set_window_live(ctx, false);
        app.settings_window_pos = None;
        app.settings_window_front = false;
        return;
    }
    let native = !ctx.embed_viewports();
    let was_live = window_live(ctx);
    // Place a freshly opened settings window near the main window once; while it is open the
    // builder keeps passing the same position (so no per-frame OuterPosition is sent and the
    // OS owns the window's position, including any moves outside the main window / monitor).
    if native && app.settings_window_pos.is_none() {
        app.settings_window_pos = initial_window_pos_for(ctx);
    }
    let page = effective_page(app);
    let title = format!("Tea — {}", t(page_title(page)));
    let builder = viewport_builder(title, app.settings_window_pos);
    crate::ui::with_viewport_label_selection(ctx, viewport_id(), || {
        ctx.show_viewport_immediate(viewport_id(), builder, |ctx, class| {
            if class == egui::ViewportClass::Embedded {
                draw_embedded(app, ctx);
                return;
            }
            draw_window(app, ctx, !was_live);
        });
    });
    set_window_live(ctx, native && app.settings_open);
    if native && app.settings_open && !was_live {
        app.settings_window_front = true;
    }
}

/// Fallback for backends without native viewports (the headless UI tests and any embed-only
/// backend): keep the draggable, non-modal in-main floating sheet.
fn draw_embedded(app: &mut NativeApp, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let screen = ctx.content_rect();
    let sheet_w = (screen.width() - 60.0).clamp(380.0, 940.0);
    let sheet_h = (screen.height() - 90.0).clamp(340.0, 660.0).min(screen.height() - 30.0);
    let (pos, dragging) = crate::ui::overlays::float_pos(app, ctx, "settings", sheet_w, sheet_h);
    let page = effective_page(app);
    let area = egui::Area::new(egui::Id::new("settings-sheet")).order(egui::Order::Middle).fixed_pos(pos).show(ctx, |ui| {
        egui::Frame::new()
            .fill(pal.surface)
            .stroke(Stroke::new(1.0_f32, pal.border))
            .corner_radius(CornerRadius::same(crate::ui::R_XXL))
            .inner_margin(Margin::same(0))
            .shadow(egui::Shadow { offset: [0, 12], blur: 40, spread: 0, color: pal.shadow_color() })
            .show(ui, |ui| {
                ui.set_width(sheet_w);
                ui.set_min_height(sheet_h);
                ui.set_max_height(sheet_h);
                let origin = ui.cursor().min;
                let total = Rect::from_min_size(origin, vec2(sheet_w, sheet_h));
                draw_sheet(app, ui, ctx, page, total, true);
            });
    });
    crate::ui::overlays::commit_window(app, "settings", pos, dragging, area.response.rect);
}

/// Desktop path: the settings panel is its own top-level OS window (eframe immediate
/// viewport). Everything is laid out in the window's own local coordinates, so the window
/// can be dragged anywhere on the desktop (outside the main Tea window, across monitors)
/// and the OS window manager handles focus/z-order: clicking the main Tea window brings
/// main to the front; clicking settings brings settings to the front.
fn draw_window(app: &mut NativeApp, ctx: &egui::Context, first_frame: bool) {
    // Track OS focus: clicking inside the settings window makes it the front-most window.
    if ctx.input(|i| i.pointer.any_pressed()) {
        app.settings_window_front = true;
    } else if let Some(focused) = ctx.input(|i| i.viewport().focused) {
        app.settings_window_front = focused;
    }
    // OS close request (Alt+F4 / taskbar close / native close button on macOS).
    if ctx.input(|i| i.viewport().close_requested()) {
        close_settings(app, ctx);
    }
    let pal = app.theme.palette();
    let page = effective_page(app);
    egui::CentralPanel::default().frame(egui::Frame::new().fill(pal.surface).inner_margin(Margin::same(0))).show(ctx, |ui| {
        let total = ui.max_rect();
        draw_sheet(app, ui, ctx, page, total, false);
    });
    crate::selection::finish_frame(ctx);
    // The settings window is fixed-size: no `window_edges` resize bands or BeginResize
    // commands are active here, so dragging its edges can never resize it (or push it
    // off-screen).
    // Esc (or Ctrl+, / Ctrl+Alt+S) inside the settings window closes it, unless an egui
    // popup (e.g. the language ComboBox) is open and owns the key first.
    if app.settings_open && !ctx.is_popup_open() {
        let close_key = ctx.input_mut(|i| {
            i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)
                || i.consume_key(egui::Modifiers::COMMAND, egui::Key::Comma)
                || i.consume_key(egui::Modifiers::COMMAND.plus(egui::Modifiers::ALT), egui::Key::S)
        });
        if close_key {
            close_settings(app, ctx);
        }
    }
    let rect = ctx.input(|i| i.viewport().outer_rect).unwrap_or_else(|| ctx.content_rect());
    app.window_rects.insert("settings".to_string(), rect);
    // A freshly created window is created active, but focus it explicitly as well so it
    // reliably comes to the front above the main Tea window on first open.
    if first_frame && app.settings_open {
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }
}

/// Window-mode header drag strip: pressing and dragging it moves the OS window (custom
/// borderless chrome on Windows/Linux; macOS uses the native title bar). The settings
/// window is fixed-size, so double-clicking the header does not maximize it.
fn drag_window_header(ui: &mut Ui, ctx: &egui::Context, rect: Rect) {
    #[cfg(not(target_os = "macos"))]
    {
        let resp = ui.interact(rect, egui::Id::new("tea-settings-window-drag"), Sense::click_and_drag());
        if resp.drag_started() {
            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
        if resp.dragged() {
            ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
        } else if resp.hovered() {
            ctx.set_cursor_icon(egui::CursorIcon::Grab);
        }
    }
    #[cfg(target_os = "macos")]
    {
        let _ = (ui, ctx, rect);
    }
}

/// Shared settings layout: left category nav + right page header + scrollable page body.
/// `total` is the full sheet rect in the current viewport's coordinates; `floating` is true
/// for the embedded in-main rounded card and false for the full-bleed OS window.
fn draw_sheet(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context, page: SettingsPage, total: Rect, floating: bool) {
    let pal = app.theme.palette();
    // Entering another page drops the cached Agents detection: switching back to Agents
    // recomputes once, matching the pre-cache per-frame result for freshly installed CLIs.
    if page != SettingsPage::Agents {
        crate::ui::catalog::invalidate_agent_detection(ctx);
    }
    // Left nav column (settings categories, like a sidebar).
    let nav_w = 224.0_f32.min(total.width() * 0.38);
    let nav_rect = Rect::from_min_max(total.min, pos2(total.left() + nav_w, total.bottom()));
    let content_rect = Rect::from_min_max(pos2(nav_rect.right(), total.top()), total.max);
    let nav_cr = if floating { CornerRadius { nw: crate::ui::R_XXL, ne: 0, sw: crate::ui::R_XXL, se: 0 } } else { CornerRadius::same(0) };
    ui.painter().rect_filled(nav_rect, nav_cr, pal.surface_2);
    let sep_inset = if floating { 16.0 } else { 0.0 };
    ui.painter().rect_filled(
        Rect::from_min_max(pos2(nav_rect.right() - 1.0, nav_rect.top() + sep_inset), pos2(nav_rect.right(), nav_rect.bottom() - sep_inset)),
        0.0,
        pal.border,
    );
    ui.scope_builder(UiBuilder::new().max_rect(nav_rect.shrink2(vec2(10.0, 14.0))), |ui| {
        draw_nav(app, ui, page, ctx);
    });
    // Right content: page header + scrollable body.
    let cr = content_rect.shrink2(vec2(22.0, 16.0));
    ui.scope_builder(UiBuilder::new().max_rect(cr).layout(Layout::top_down(Align::Min)), |ui| {
        ui.set_width(cr.width());
        ui.set_max_height(cr.height());
        ui.horizontal(|ui| {
            // Drag handle: the whole top strip of the content column, from the sheet's very
            // top edge (including the 16 px margin above the header) down past the title
            // row. The close/refresh buttons are registered afterwards and win clicks on
            // their own rects. In the OS window this drags the native window; in the
            // embedded fallback it drags the in-main sheet.
            let cursor_min = ui.cursor().min;
            let strip = Rect::from_min_max(pos2(total.left() + nav_w, total.top()), pos2(total.right(), cursor_min.y + 40.0));
            if floating {
                let _ = crate::ui::overlays::drag_region(ui, "settings", strip);
            } else {
                drag_window_header(ui, ctx, strip);
            }
            ui.vertical(|ui| {
                // Keep the title/subtitle clear of the right-aligned Refresh/Close buttons:
                // cap the text column so long localized subtitles wrap instead of overlapping.
                let gap = ui.spacing().item_spacing.x;
                let buttons_w = 26.0 * 2.0 + gap;
                let text_max = (ui.available_width() - buttons_w - gap - 4.0).max(120.0);
                ui.set_max_width(text_max);
                let title = crate::ui::truncate_width(ui.painter(), &t(page_title(page)), FontId::proportional(16.5), text_max);
                ui.add(egui::Label::new(RichText::new(title).size(16.5).color(pal.text).strong()).selectable(false));
                if !page_sub(page).is_empty() {
                    ui.add(egui::Label::new(RichText::new(t(page_sub(page))).size(11.5).color(pal.muted)).selectable(false).wrap());
                }
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if crate::ui::icon_button(ui, pal, Icon::Close, 26.0, false, t("Close")).clicked() {
                    close_settings(app, ctx);
                }
                if crate::ui::icon_button(ui, pal, Icon::Refresh, 26.0, false, t("Refresh")).clicked() {
                    // Refresh re-validates external state: let chat file links re-resolve.
                    crate::ui::markdown::invalidate_link_cache(ctx);
                    match page {
                        SettingsPage::Skills => app.load_skills(ctx),
                        SettingsPage::Plugins => {
                            if app.plugins_tab == crate::app::PluginsTab::Ide {
                                app.ide_ext.loaded = false;
                                app.load_ide_extensions();
                            } else {
                                app.load_plugins(ctx);
                            }
                        }
                        SettingsPage::Mcp => app.refresh_mcp(ctx),
                        SettingsPage::AgentTrace => app.reload_trace_sessions(),
                        SettingsPage::Agents => {
                            crate::ui::catalog::invalidate_agent_detection(ctx);
                            app.refresh_profiles();
                            app.refresh_trust();
                            app.refresh_persisted_approvals();
                        }
                        _ => {
                            app.refresh_profiles();
                            app.refresh_trust();
                            app.refresh_persisted_approvals();
                        }
                    }
                }
            });
        });
        ui.add_space(10.0);
        let h = ui.available_height().max(40.0);
        // Solid (space-allocating) scrollbar: the floating default overlays the content and
        // collided with right-aligned controls such as the Repositories button.
        crate::ui::solid_scroll_style(ui);
        ScrollArea::vertical()
            .scroll_source(crate::ui::wheel_scroll())
            .id_salt(("settings-scroll", page_title(page)))
            .max_height(h)
            .auto_shrink([false, false])
            .show(ui, |ui| match page {
                SettingsPage::Appearance => appearance(app, ui, ctx),
                SettingsPage::Providers => providers(app, ui, ctx),
                SettingsPage::Prompts => prompts(app, ui, ctx),
                SettingsPage::Skills => {
                    if !app.skills.loaded && !app.skills.loading {
                        app.load_skills(ctx);
                    }
                    repositories_entry(app, ui, ctx, "skills");
                    crate::ui::sidebar::draw_skills_embedded(app, ui, ctx);
                }
                SettingsPage::Plugins => {
                    crate::ui::sidebar::draw_plugins_tabs(app, ui, ctx);
                    match app.plugins_tab {
                        crate::app::PluginsTab::Agent => {
                            if !app.plugins.loaded && !app.plugins.loading {
                                app.load_plugins(ctx);
                            }
                            audit_plugin_card(app, ui, ctx);
                            repositories_entry(app, ui, ctx, "plugins");
                            crate::ui::sidebar::draw_plugins_embedded(app, ui, ctx);
                        }
                        crate::app::PluginsTab::Ide => {
                            if !app.ide_ext.loaded {
                                app.load_ide_extensions();
                            }
                            crate::ui::sidebar::draw_ide_extensions_embedded(app, ui, ctx);
                        }
                    }
                }
                SettingsPage::Mcp => {
                    if !app.mcp.installed_loaded || app.mcp.installed_workspace != app.root_path {
                        app.reload_mcp_installed();
                    }
                    crate::ui::mcp::draw_page(app, ui, ctx);
                }
                SettingsPage::ComputerUse => crate::ui::computer_use::draw_computer_use_page(app, ui, ctx),
                SettingsPage::AgentSession => session_defaults(app, ui),
                SettingsPage::Trust => trust(app, ui),
                SettingsPage::Host => usage_runtime(app, ui, ctx),
                SettingsPage::Agents => crate::ui::catalog::agents_page(app, ui, ctx),
                SettingsPage::AgentTrace => agent_trace_page(app, ui, ctx),
                SettingsPage::About => about_page(app, ui, ctx),
                SettingsPage::Home => appearance(app, ui, ctx),
            });
    });
}

/// Left-hand category list inside the settings sheet: back row + grouped pages
/// (General / Tools / Data / Tea). Skills and Plugins live under Tools; usage/balance and
/// workspace trust under Data; app info under Tea.
fn draw_nav(app: &mut NativeApp, ui: &mut Ui, page: SettingsPage, ctx: &egui::Context) {
    let pal = app.theme.palette();
    app.settings_nav_rects.clear();
    app.settings_nav_back_rect = None;
    ui.set_width(ui.available_width());
    ui.with_layout(Layout::top_down(Align::Min), |ui| {
        let w = ui.available_width();
        // Back row (returns to the app).
        let (rect, resp) = ui.allocate_exact_size(vec2(w, 34.0), Sense::click());
        app.settings_nav_back_rect = Some(rect);
        crate::ui::accessible_button(&resp, t("Back"));
        let pressed = resp.is_pointer_button_down_on();
        let hovered = resp.hovered();
        let fill = if pressed {
            pal.primary_soft_2
        } else if hovered {
            pal.surface_3
        } else {
            Color32::TRANSPARENT
        };
        if fill != Color32::TRANSPARENT {
            ui.painter().rect_filled(rect, CornerRadius::same(crate::ui::R_MD), fill);
        }
        hand_cursor(ui, &resp);
        icons::draw(
            ui.painter(),
            Rect::from_center_size(pos2(rect.left() + 16.0, rect.center().y), vec2(15.0, 15.0)),
            Icon::Back,
            if hovered || pressed { pal.text } else { pal.text_2 },
        );
        ui.painter().text(
            pos2(rect.left() + 36.0, rect.center().y),
            Align2::LEFT_CENTER,
            crate::ui::truncate_width(ui.painter(), &t("Back"), FontId::proportional(13.0), (rect.width() - 36.0 - 8.0).max(20.0)),
            FontId::proportional(13.0),
            if hovered || pressed { pal.text } else { pal.text_2 },
        );
        if resp.clicked() {
            close_settings(app, ctx);
        }
        ui.add_space(8.0);
        // Grouped nav (small muted group captions like a preferences sidebar).
        let groups: [(&str, &[(SettingsPage, Icon, &str)]); 4] = [
            (
                "General",
                &[
                    (SettingsPage::Appearance, Icon::Sparkle, "Appearance & language"),
                    (SettingsPage::Providers, Icon::Settings, "Models & API"),
                    (SettingsPage::AgentSession, Icon::Sliders, "Agent & session"),
                    (SettingsPage::Prompts, Icon::Prompts, "Prompts"),
                ],
            ),
            (
                "Tools",
                &[
                    (SettingsPage::Skills, Icon::Skills, "Skills"),
                    (SettingsPage::Plugins, Icon::Plugins, "Plugins"),
                    (SettingsPage::Mcp, Icon::Code, "MCP services"),
                    (SettingsPage::ComputerUse, Icon::Sliders, "Computer Use"),
                    (SettingsPage::Agents, Icon::Agents, "Agents"),
                ],
            ),
            (
                "Data",
                &[
                    (SettingsPage::Host, Icon::Info, "Usage & runtime"),
                    (SettingsPage::Trust, Icon::Shield, "Workspace trust"),
                    (SettingsPage::AgentTrace, Icon::Clock, "Agent Trace"),
                ],
            ),
            ("Tea", &[(SettingsPage::About, Icon::Info, "About Tea")]),
        ];
        let avail_h = ui.available_height().max(40.0);
        egui::ScrollArea::vertical()
            .scroll_source(crate::ui::wheel_scroll())
            .id_salt("settings-nav-scroll")
            .max_height(avail_h)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                // Compact preferences-sidebar rhythm: explicit spacing only (no 8 px automatic gaps
                // between rows), so all four groups fit without scrolling in the fixed window.
                ui.spacing_mut().item_spacing.y = 0.0;
                for (group_index, (group_key, items)) in groups.iter().enumerate() {
                    if group_index > 0 {
                        ui.add_space(10.0);
                    } else {
                        ui.add_space(2.0);
                    }
                    let group_label = if *group_key == "Tea" { "Tea".to_string() } else { t(group_key) };
                    let (head_rect, _) = ui.allocate_exact_size(vec2(w, 22.0), Sense::hover());
                    ui.painter().text(
                        pos2(head_rect.left() + 12.0, head_rect.center().y),
                        Align2::LEFT_CENTER,
                        crate::ui::truncate_width(ui.painter(), &group_label, FontId::proportional(11.0), (w - 20.0).max(20.0)),
                        FontId::proportional(11.0),
                        pal.muted,
                    );
                    ui.add_space(2.0);
                    for &(p, icon, label) in *items {
                        let active = page == p;
                        // 33 px rows keep all four nav groups (13 entries) visible without
                        // scrolling in the fixed 940×660 settings window.
                        let (rect, resp) = ui.allocate_exact_size(vec2(w, 33.0), Sense::click());
                        app.settings_nav_rects.push((p, rect));
                        crate::ui::accessible_button(&resp, t(label));
                        let pressed = resp.is_pointer_button_down_on();
                        let hovered = resp.hovered();
                        let fill = if pressed && !active {
                            pal.primary_soft_2
                        } else if active {
                            pal.selected
                        } else if hovered {
                            pal.surface_3
                        } else {
                            Color32::TRANSPARENT
                        };
                        if fill != Color32::TRANSPARENT {
                            ui.painter().rect_filled(rect, CornerRadius::same(crate::ui::R_MD), fill);
                        }
                        if hovered || pressed {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        let fg = if active {
                            pal.primary_ink
                        } else if hovered || pressed {
                            pal.text
                        } else {
                            pal.text_2
                        };
                        icons::draw(ui.painter(), Rect::from_center_size(pos2(rect.left() + 16.0, rect.center().y), vec2(16.0, 16.0)), icon, fg);
                        ui.painter().text(
                            pos2(rect.left() + 36.0, rect.center().y),
                            Align2::LEFT_CENTER,
                            crate::ui::truncate_width(ui.painter(), &t(label), FontId::proportional(13.0), (rect.width() - 36.0 - 8.0).max(20.0)),
                            FontId::proportional(13.0),
                            if active { pal.primary_ink } else { pal.text },
                        );
                        if resp.clicked() && !active {
                            app.settings_page = p;
                            match p {
                                SettingsPage::Providers => {
                                    app.refresh_profiles();
                                    app.profile_draft = None;
                                }
                                SettingsPage::Skills => {
                                    if !app.skills.loaded {
                                        app.load_skills(ctx);
                                    }
                                }
                                SettingsPage::Plugins => {
                                    if !app.plugins.loaded {
                                        app.load_plugins(ctx);
                                    }
                                }
                                SettingsPage::Mcp => app.open_mcp_page(ctx),
                                SettingsPage::Trust => {
                                    app.refresh_trust();
                                    app.refresh_persisted_approvals();
                                }
                                _ => {}
                            }
                        }
                        ui.add_space(2.0);
                    }
                }
            });
    });
}

/// A settings card with a clickable header that collapses/expands the section.
/// Returns `true` when the header was clicked (the caller flips the persisted
/// `collapsed_sections` entry), so the collapse state survives restarts.
/// Single-line form field with one consistent height (28px, like buttons / combo boxes)
/// and font across all Settings pages.
fn text_field(ui: &mut Ui, pal: &Palette, value: &mut String, hint: &str, width: f32, mono: bool) -> egui::Response {
    crate::ui::text_field(ui, pal, value, hint, width, mono)
}

/// One notification-sound setting row: label + built-in tone dropdown + Play preview.
fn sound_row(ui: &mut Ui, pal: &Palette, salt: &str, label: &str, value: &mut String, default: &'static str) {
    let cur = crate::sound::normalize_sound(value, default);
    // Wrapping row: at the minimum window width the label + 140 px combo + Play button do
    // not fit on one line, so the controls wrap below the label instead of overflowing.
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(t(label)).size(12.0).color(pal.text_2));
        let mut pick: Option<&'static str> = None;
        // No `.height(28.0)`: `ComboBox::height` is the popup menu's max height (not the
        // button height), and 28 px clipped the four-tone list to roughly one row.
        egui::ComboBox::from_id_salt(salt)
            .selected_text(RichText::new(t(crate::sound::sound_display_key(&cur))).size(12.5).color(pal.text))
            .width(140.0)
            .show_ui(ui, |ui| {
                for &id in crate::sound::SOUND_IDS {
                    if ui.selectable_label(cur == id, t(crate::sound::sound_display_key(id))).clicked() && cur != id {
                        pick = Some(id);
                    }
                }
            });
        if let Some(id) = pick {
            *value = id.to_string();
        }
        if crate::ui::text_button(ui, pal, &t("Play"), Btn::Ghost, cur != "none").clicked() {
            crate::sound::play(&cur);
        }
    });
}

pub(crate) fn section(pal: &Palette, ui: &mut Ui, title: &str, collapsed: bool, add: impl FnOnce(&mut Ui)) -> bool {
    let mut toggled = false;
    egui::Frame::new()
        .fill(pal.surface)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(CornerRadius::same(crate::ui::R_XL))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                ui.horizontal(|ui| {
                    let icon = if collapsed { Icon::ChevronRight } else { Icon::ChevronDown };
                    let (r, ir) = ui.allocate_exact_size(vec2(16.0, 18.0), Sense::click());
                    crate::ui::accessible_button(&ir, format!("{} {}", t(if collapsed { "Expand" } else { "Collapse" }), t(title)));
                    let ipress = ir.is_pointer_button_down_on();
                    // Predict the title label's rect so hovering either the chevron or the
                    // title highlights the whole header row like one clickable control.
                    let title_text = t(title);
                    let title_w = ui.painter().layout_no_wrap(title_text.clone(), FontId::proportional(12.5), Color32::PLACEHOLDER).size().x;
                    let row_rect = Rect::from_min_max(
                        pos2(r.left() - 3.0, r.top() - 2.0),
                        pos2(r.right() + ui.spacing().item_spacing.x + title_w + 5.0, r.bottom() + 2.0),
                    );
                    let row_hot = ir.hovered() || ipress || ui.rect_contains_pointer(row_rect);
                    if row_hot {
                        let bg = if ipress || ui.input(|i| i.pointer.primary_down()) { pal.primary_soft_2 } else { pal.surface_3 };
                        ui.painter().rect_filled(row_rect, CornerRadius::same(6), bg);
                    }
                    icons::draw(ui.painter(), Rect::from_center_size(r.center(), vec2(13.0, 13.0)), icon, if row_hot { pal.text } else { pal.text_2 });
                    let lr = ui.add(egui::Label::new(RichText::new(title_text).size(12.5).color(pal.text).strong()).sense(Sense::click()));
                    crate::ui::accessible_button(&lr, format!("{} {}", t(if collapsed { "Expand" } else { "Collapse" }), t(title)));
                    if row_hot || lr.is_pointer_button_down_on() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if ir.clicked() || lr.clicked() {
                        toggled = true;
                    }
                });
                if !collapsed {
                    ui.add_space(6.0);
                    add(ui);
                }
            });
        });
    ui.add_space(8.0);
    toggled
}
/// Selectable option card used by the "File opening" setting: radio indicator, title and a
/// wrapped description. The selected card uses the theme's selection colours.
fn option_card(ui: &mut Ui, pal: &Palette, title: &str, desc: &str, selected: bool, accessible: &str) -> egui::Response {
    let width = ui.available_width().max(120.0);
    let pad = 11.0;
    let radio_w = 24.0;
    let text_w = (width - pad * 2.0 - radio_w).max(80.0);
    let title_font = FontId::proportional(12.5);
    let desc_font = FontId::proportional(11.0);
    let title_col = if selected { pal.primary_ink } else { pal.text };
    let desc_col = if selected { pal.text_2 } else { pal.muted };
    let title_galley = ui.painter().layout_no_wrap(title.to_string(), title_font.clone(), title_col);
    let desc_galley = ui.painter().layout(desc.to_string(), desc_font.clone(), desc_col, text_w);
    let title_h = title_galley.size().y;
    let h = (pad + title_h + 3.0 + desc_galley.size().y + pad).max(46.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(width, h), Sense::click());
    crate::ui::accessible_button(&resp, format!("{accessible}{}", if selected { " ✓" } else { "" }));
    let pressed = resp.is_pointer_button_down_on();
    let hovered = resp.hovered();
    let fill = if pressed {
        pal.primary_soft_2
    } else if selected {
        pal.selected
    } else if hovered {
        pal.surface_3
    } else {
        pal.surface_2
    };
    ui.painter().rect_filled(rect, CornerRadius::same(crate::ui::R_MD), fill);
    let stroke = if selected || pressed {
        Stroke::new(1.0_f32, pal.primary_ink)
    } else if hovered {
        Stroke::new(1.0_f32, pal.border_strong)
    } else {
        Stroke::new(1.0_f32, pal.border)
    };
    ui.painter().rect_stroke(rect, CornerRadius::same(crate::ui::R_MD), stroke, egui::StrokeKind::Inside);
    // Radio indicator centred on the title row.
    let rc = pos2(rect.left() + pad + 6.5, rect.top() + pad + title_h * 0.5);
    ui.painter().circle_stroke(rc, 6.0, Stroke::new(1.5_f32, if selected { pal.primary_ink } else { pal.muted }));
    if selected {
        ui.painter().circle_filled(rc, 3.0, pal.primary_ink);
    }
    let tx = rect.left() + pad + radio_w;
    let ty = rect.top() + pad;
    ui.painter().galley(pos2(tx, ty), title_galley, pal.text);
    ui.painter().galley(pos2(tx, ty + title_h + 3.0), desc_galley, desc_col);
    if hovered || pressed {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

fn appearance(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let current = app.theme;
    let mut pick: Option<ThemeId> = None;
    app.theme_item_rects.clear();
    let collapsed_0 = app.settings.collapsed_sections.iter().any(|s| s == "Theme");
    if section(pal, ui, "Theme", collapsed_0, |ui| {
        // Round 31 R5: one quiet row of borderless solid colour dots (each filled with
        // that theme's own canvas colour) followed by the theme name. The selected theme
        // is tinted with the primary ink and gets a small vector check mark — no large
        // filled cards, no outlines around the dots.
        egui::Frame::new().fill(pal.surface_2).corner_radius(CornerRadius::same(10)).inner_margin(Margin::symmetric(10, 0)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(4.0, 2.0);
                for th in ThemeId::ALL {
                    let p = th.palette();
                    let active = current == th;
                    let text = t(th.label_key());
                    let font = FontId::proportional(12.5);
                    let text_w = ui.painter().layout_no_wrap(text.clone(), font.clone(), Color32::PLACEHOLDER).size().x;
                    // left pad 4 + dot 14 + gap 6 + name + [gap 2 + check 11] + right pad 10
                    let w = 4.0 + 14.0 + 6.0 + text_w + if active { 2.0 + 11.0 } else { 0.0 } + 10.0;
                    let (rect, resp) = ui.allocate_exact_size(vec2(w, 28.0), Sense::click());
                    app.theme_item_rects.push((th, rect));
                    crate::ui::accessible_button(&resp, format!("{} {}{}", t("Theme"), text, if active { " ✓" } else { "" }));
                    let pressed = resp.is_pointer_button_down_on();
                    let hovered = resp.hovered();
                    if hovered || pressed {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if !active {
                        if pressed {
                            ui.painter().rect_filled(rect, CornerRadius::same(8), pal.primary_soft_2);
                        } else if hovered {
                            ui.painter().rect_filled(rect, CornerRadius::same(8), pal.surface_3);
                        }
                    }
                    // Borderless solid dot in the theme's own canvas colour.
                    ui.painter().circle_filled(pos2(rect.left() + 4.0 + 7.0, rect.center().y), 7.0, p.canvas);
                    let fg = if active {
                        pal.primary_ink
                    } else if hovered || pressed {
                        pal.text
                    } else {
                        pal.text_2
                    };
                    ui.painter().text(pos2(rect.left() + 24.0, rect.center().y), Align2::LEFT_CENTER, &text, font, fg);
                    if active {
                        // Tiny check mark centred in the trailing 11px slot.
                        let c = pos2(rect.right() - 10.0 - 5.5, rect.center().y);
                        let pts = vec![pos2(c.x - 4.0, c.y), pos2(c.x - 1.0, c.y + 3.0), pos2(c.x + 4.5, c.y - 3.5)];
                        ui.painter().add(egui::Shape::line(pts, Stroke::new(1.8_f32, pal.primary_ink)));
                    }
                    if resp.clicked() && !active {
                        pick = Some(th);
                    }
                }
            });
        });
        ui.add_space(6.0);
        ui.label(RichText::new(t("Color themes apply instantly and are remembered on this device.")).size(11.0).color(pal.muted));
    }) {
        app.toggle_section("Theme");
    };
    if let Some(th) = pick {
        app.set_theme(th, ctx);
    }
    let pal = app.theme.palette();
    let cur_lang = i18n::lang();
    let collapsed_1 = app.settings.collapsed_sections.iter().any(|s| s == "Language");
    if section(pal, ui, "Language", collapsed_1, |ui| {
        let mut selected = cur_lang;
        egui::ComboBox::from_id_salt("settings-lang").selected_text(RichText::new(cur_lang.label()).size(12.5).color(pal.text)).width(200.0).show_ui(
            ui,
            |ui| {
                for l in Lang::ALL {
                    if ui.selectable_label(l == cur_lang, l.label()).clicked() {
                        selected = l;
                    }
                }
            },
        );
        ui.add(egui::Label::new(RichText::new("简体中文 / English / 日本語 / 한국어 / Русский / Français / Deutsch").size(11.0).color(pal.muted)).wrap());
        if selected != cur_lang {
            app.set_lang(selected, ctx);
        }
    }) {
        app.toggle_section("Language");
    };
    // "File opening": split view (default, file pane beside the chat) or tabs (file tabs in
    // the main column, like a browser). Applying a choice switches the live layout and is
    // persisted immediately, exactly like the theme/language pickers above.
    let pal = app.theme.palette();
    let collapsed_2 = app.settings.collapsed_sections.iter().any(|s| s == "File opening");
    app.file_mode_item_rects.clear();
    let mut pick_mode: Option<&'static str> = None;
    if section(pal, ui, "File opening", collapsed_2, |ui| {
        let cur_tabs = !app.file_mode_split();
        let options: [(&'static str, &'static str, &'static str); 2] = [
            ("split", "Split view", "Files open in a pane beside the chat; the conversation stays visible."),
            ("tabs", "Tabs", "Files open in a tab in the same pane, like browser tabs."),
        ];
        for (i, (mode, title, desc)) in options.into_iter().enumerate() {
            if i > 0 {
                ui.add_space(6.0);
            }
            let selected = if mode == "tabs" { cur_tabs } else { !cur_tabs };
            let title = t(title);
            let desc = t(desc);
            let resp = option_card(ui, pal, &title, &desc, selected, &title);
            app.file_mode_item_rects.push((mode.to_string(), resp.rect));
            if resp.clicked() && !selected {
                pick_mode = Some(mode);
            }
        }
    }) {
        app.toggle_section("File opening");
    }
    if let Some(mode) = pick_mode {
        app.set_file_open_mode(mode);
        // The settings sheet can live in its own OS viewport; repaint the main window too
        // so the layout change shows immediately.
        ctx.request_repaint();
        ctx.request_repaint_of(egui::ViewportId::ROOT);
    }
    // "Activity bar": entry point to the sidebar-icon customizer (show / hide icons, reorder
    // them, reset). The same dialog opens from the rail's customize button and right-click
    // menu; the icon order can also be changed by dragging icons directly on the rail.
    let pal = app.theme.palette();
    let collapsed_rail = app.settings.collapsed_sections.iter().any(|s| s == "Activity bar");
    if section(pal, ui, "Activity bar", collapsed_rail, |ui| {
        ui.add(
            egui::Label::new(
                RichText::new(t("Choose which icons appear on the left activity bar, hide the ones you do not use, and drag icons to reorder them."))
                    .size(11.5)
                    .color(pal.muted),
            )
            .wrap(),
        );
        ui.add_space(4.0);
        let label = t("Customize sidebar icons");
        if crate::ui::text_button(ui, pal, &label, Btn::Soft, true).clicked() {
            app.open_dialog(ctx, Dialog::SidebarIcons, ActivityTab::Problems);
            ctx.request_repaint_of(egui::ViewportId::ROOT);
        }
    }) {
        app.toggle_section("Activity bar");
    }
    let _ = icons::Icon::Info;
}

/// A built-in provider preset offered by the Models & API quick setup: picking one
/// and entering an API key creates (or updates) a ready-to-use provider profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProviderPreset {
    /// Stable identifier (also remembered as the selected chip in egui temp memory).
    pub id: &'static str,
    /// Brand name shown on the chip and saved as the profile name (not translated).
    pub name: &'static str,
    /// Wire format understood by the host: `openai` or `anthropic`.
    pub kind: &'static str,
    /// Request base URL (no trailing slash).
    pub base_url: &'static str,
    /// Auth style: `bearer` or `x-api-key`.
    pub auth: &'static str,
    /// Default model id saved with a new profile.
    pub default_model: &'static str,
    /// Selectable model ids offered in the chat model picker.
    pub models: &'static [&'static str],
}

/// Common providers for the "Choose provider" quick setup. Endpoints and model ids
/// mirror the built-in defaults used elsewhere in the app (`ui/chat.rs` and the
/// `tea-cli` config): DeepSeek `deepseek-flash` / `deepseek-v4-pro`, Anthropic
/// `claude-sonnet-5-6`, plus the open relays the project itself talks to. Any other
/// endpoint goes through the full custom provider editor.
pub const PROVIDER_PRESETS: &[ProviderPreset] = &[
    ProviderPreset {
        id: "deepseek",
        name: "DeepSeek",
        kind: "openai",
        base_url: "https://api.deepseek.com",
        auth: "bearer",
        default_model: "deepseek-flash",
        models: &["deepseek-flash", "deepseek-v4-pro"],
    },
    ProviderPreset {
        id: "anthropic",
        name: "Anthropic (Claude)",
        kind: "anthropic",
        base_url: "https://api.anthropic.com",
        auth: "x-api-key",
        default_model: "claude-sonnet-5-6",
        models: &["claude-sonnet-5-6", "claude-opus-5-6", "claude-haiku-5-5"],
    },
    ProviderPreset {
        id: "openai",
        name: "OpenAI",
        kind: "openai",
        base_url: "https://api.openai.com/v1",
        auth: "bearer",
        default_model: "gpt-6.3-astra",
        models: &["gpt-6.3-astra"],
    },
    ProviderPreset {
        id: "openrouter",
        name: "OpenRouter",
        kind: "openai",
        base_url: "https://openrouter.ai/api/v1",
        auth: "bearer",
        default_model: "deepseek/deepseek-v4.1-flash",
        models: &["deepseek/deepseek-v4.1-flash"],
    },
    ProviderPreset {
        id: "commandcode",
        name: "Command Code",
        kind: "anthropic",
        base_url: "https://api.commandcode.ai/provider",
        auth: "bearer",
        default_model: "deepseek/deepseek-v4.1-flash",
        models: &["deepseek/deepseek-v4.1-flash"],
    },
];

fn normalize_preset_url(url: &str) -> String {
    url.trim().trim_end_matches('/').to_ascii_lowercase()
}

/// The saved profile a preset maps to: same normalized wire kind (`openai` /
/// `anthropic`) and same request URL (trailing slash / case ignored). Re-entering a
/// key for a preset updates that profile instead of creating a duplicate.
pub fn preset_matching_profile<'a>(preset: &ProviderPreset, profiles: &'a [ProfileView]) -> Option<&'a ProfileView> {
    let want_kind = if preset.kind == "anthropic" { "anthropic" } else { "openai" };
    let want_url = normalize_preset_url(preset.base_url);
    profiles.iter().find(|p| {
        let kind = if p.kind == "anthropic" { "anthropic" } else { "openai" };
        kind == want_kind && normalize_preset_url(&p.base_url) == want_url
    })
}

/// Draft sent to `tea_host::providers::upsert` when saving a preset.
///
/// A new profile uses the preset's name, endpoint, auth, default model and model
/// list (empty note/website). When a matching profile already exists, its id and
/// any user-edited fields are kept and missing defaults are filled in; an empty
/// `api_key` keeps the stored key on the host side (`providers::upsert` semantics).
pub fn preset_profile_payload(preset: &ProviderPreset, api_key: &str, existing: Option<&ProfileView>) -> Value {
    let key = api_key.trim();
    let preset_models: Vec<String> = if preset.models.is_empty() {
        if preset.default_model.is_empty() {
            Vec::new()
        } else {
            vec![preset.default_model.to_string()]
        }
    } else {
        preset.models.iter().map(|m| m.to_string()).collect()
    };
    match existing {
        Some(p) => {
            let model = if p.model.trim().is_empty() { preset.default_model.to_string() } else { p.model.trim().to_string() };
            let models = if p.models.is_empty() { preset_models } else { p.models.clone() };
            let name = if p.name.trim().is_empty() { preset.name.to_string() } else { p.name.clone() };
            json!({
                "id": p.id.clone(),
                "name": name,
                "note": p.note.clone(),
                "website": p.website.clone(),
                "kind": preset.kind,
                "base_url": preset.base_url,
                "api_key": key,
                "auth": preset.auth,
                "model": model,
                "models": models,
            })
        }
        None => json!({
            "id": "",
            "name": preset.name,
            "note": "",
            "website": "",
            "kind": preset.kind,
            "base_url": preset.base_url,
            "api_key": key,
            "auth": preset.auth,
            "model": preset.default_model,
            "models": preset_models,
        }),
    }
}

/// Selectable provider chip in the quick-setup row: rounded card with the brand
/// name, a selected outline, and a green dot when a profile with a saved key exists.
fn preset_chip(ui: &mut Ui, pal: &Palette, label: &str, selected: bool, configured: bool, accessible: &str) -> egui::Response {
    let font = FontId::proportional(12.5);
    let text_w = ui.painter().layout_no_wrap(label.to_string(), font.clone(), Color32::PLACEHOLDER).size().x;
    let w = 12.0 + text_w + if configured { 8.0 + 7.0 } else { 0.0 } + 12.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 28.0), Sense::click());
    crate::ui::accessible_button(&resp, format!("{accessible}{}", if selected { " ✓" } else { "" }));
    let pressed = resp.is_pointer_button_down_on();
    let hovered = resp.hovered();
    let fill = if pressed {
        pal.primary_soft_2
    } else if selected {
        pal.selected
    } else if hovered {
        pal.surface_3
    } else {
        pal.surface_2
    };
    ui.painter().rect_filled(rect, CornerRadius::same(crate::ui::R_MD), fill);
    let stroke = if selected || pressed {
        Stroke::new(1.0_f32, pal.primary_ink)
    } else if hovered {
        Stroke::new(1.0_f32, pal.border_strong)
    } else {
        Stroke::new(1.0_f32, pal.border)
    };
    ui.painter().rect_stroke(rect, CornerRadius::same(crate::ui::R_MD), stroke, egui::StrokeKind::Inside);
    let fg = if selected || pressed { pal.primary_ink } else { pal.text };
    ui.painter().text(pos2(rect.left() + 12.0, rect.center().y), Align2::LEFT_CENTER, label, font, fg);
    if configured {
        ui.painter().circle_filled(pos2(rect.right() - 12.0 - 3.0, rect.center().y), 3.0, pal.success);
    }
    if hovered || pressed {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

/// Quick-setup UI state kept in egui temp memory (never persisted): which preset
/// is selected and the API key being typed. The key only leaves this struct when
/// it is saved through `providers::upsert`.
#[derive(Clone, Default)]
struct QuickSetupState {
    selected: Option<String>,
    api_key: String,
    show_key: bool,
    error: Option<String>,
}

fn providers(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    if app.profile_draft.is_some() {
        profile_editor(app, ui, ctx);
        return;
    }
    // ---- local CLI subscriptions: reuse the Claude Code / Codex CLI login ----
    let collapsed_cli = app.settings.collapsed_sections.iter().any(|s| s == "Local CLI subscriptions");
    let mut start_cli: Option<String> = None;
    if section(pal, ui, "Local CLI subscriptions", collapsed_cli, |ui| {
        ui.add(
            egui::Label::new(
                RichText::new(t("Tea can reuse the Claude Code or Codex CLI login already on this machine - no API key needed.")).size(11.5).color(pal.muted),
            )
            .wrap(),
        );
        ui.add_space(6.0);
        match app.cli_subs.clone() {
            None => {
                ui.label(RichText::new(t("Detecting local CLIs…")).size(12.0).color(pal.muted));
            }
            Some(list) => {
                if list.is_empty() {
                    ui.label(RichText::new(t("Detecting local CLIs…")).size(12.0).color(pal.muted));
                }
                for sub in &list {
                    egui::Frame::new()
                        .fill(pal.surface_2)
                        .stroke(Stroke::new(1.0_f32, pal.border))
                        .corner_radius(CornerRadius::same(crate::ui::R_MD))
                        .inner_margin(Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.add(egui::Label::new(RichText::new(&sub.display_name).size(12.5).color(pal.text).strong()).selectable(false));
                                    if !sub.note.trim().is_empty() {
                                        ui.add(egui::Label::new(RichText::new(&sub.note).size(11.0).color(pal.muted)).selectable(false));
                                    }
                                });
                                ui.add_space(4.0);
                                ui.horizontal_wrapped(|ui| {
                                    let (status, fg, bg) = if sub.installed && sub.logged_in {
                                        (t("Ready · reuses your subscription"), pal.success, pal.success_soft)
                                    } else if sub.installed {
                                        (t("Installed, not logged in"), pal.warning, pal.warning_soft)
                                    } else {
                                        (t("Not installed"), pal.text_2, pal.surface_3)
                                    };
                                    crate::ui::pill(ui, pal, &status, fg, bg, pal.border);
                                    let ready = sub.installed && sub.logged_in;
                                    let label = tv("New session with {name}", &[("name", &sub.display_name)]);
                                    if crate::ui::text_button(ui, pal, &label, Btn::Primary, ready).clicked() && ready {
                                        start_cli = Some(sub.provider.clone());
                                    }
                                });
                            });
                        });
                    ui.add_space(6.0);
                }
            }
        }
    }) {
        app.toggle_section("Local CLI subscriptions");
    };
    if let Some(provider) = start_cli {
        app.start_subscription_agent(&provider);
        close_settings(app, ctx);
    }
    let mut profiles = app.profiles.clone();
    // ---- quick setup: choose a provider preset and enter its API key ----
    let quick_id = egui::Id::new("provider-quick-setup");
    let mut quick = ctx.data(|d| d.get_temp::<QuickSetupState>(quick_id)).unwrap_or_default();
    if quick.selected.is_none() {
        // First open: start on a configured preset when one exists, else the first preset.
        quick.selected = PROVIDER_PRESETS
            .iter()
            .find(|p| preset_matching_profile(p, &profiles).map(|m| m.has_key).unwrap_or(false))
            .or_else(|| PROVIDER_PRESETS.first())
            .map(|p| p.id.to_string());
    }
    let mut open_custom = false;
    let mut save_preset_id: Option<&'static str> = None;
    let collapsed_quick = app.settings.collapsed_sections.iter().any(|s| s == "Choose provider");
    if section(pal, ui, "Choose provider", collapsed_quick, |ui| {
        ui.add(
            egui::Label::new(
                RichText::new(t(
                    "Pick a provider and enter its API key — the endpoint and default model are filled in automatically. For other endpoints, choose Custom provider.",
                ))
                .size(11.5)
                .color(pal.muted),
            )
            .wrap(),
        );
        ui.add_space(6.0);
        let chip_accessible = t("Choose provider");
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            for preset in PROVIDER_PRESETS {
                let configured = preset_matching_profile(preset, &profiles).map(|p| p.has_key).unwrap_or(false);
                let selected = quick.selected.as_deref() == Some(preset.id);
                if preset_chip(ui, pal, preset.name, selected, configured, &format!("{chip_accessible} {}", preset.name)).clicked() && !selected {
                    quick.selected = Some(preset.id.to_string());
                    quick.api_key.clear();
                    quick.show_key = false;
                    quick.error = None;
                }
            }
            let custom_label = format!("+ {}", t("Custom provider"));
            if preset_chip(ui, pal, &custom_label, false, false, &t("Custom provider")).clicked() {
                open_custom = true;
            }
        });
        let selected_preset = quick.selected.as_deref().and_then(|id| PROVIDER_PRESETS.iter().find(|p| p.id == id));
        if let Some(preset) = selected_preset {
            let existing = preset_matching_profile(preset, &profiles).cloned();
            ui.add_space(8.0);
            egui::Frame::new()
                .fill(pal.surface_2)
                .stroke(Stroke::new(1.0_f32, pal.border))
                .corner_radius(CornerRadius::same(crate::ui::R_LG))
                .inner_margin(Margin::same(12))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.with_layout(Layout::top_down(Align::Min), |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.add(egui::Label::new(RichText::new(preset.name).size(13.0).color(pal.text).strong()).selectable(false));
                            crate::ui::pill(
                                ui,
                                pal,
                                if preset.kind == "anthropic" { "Anthropic Messages" } else { "OpenAI-compatible" },
                                pal.primary_ink,
                                pal.primary_soft,
                                pal.primary_soft_2,
                            );
                            if existing.as_ref().map(|p| p.has_key).unwrap_or(false) {
                                crate::ui::pill(ui, pal, &t("saved"), pal.success, pal.success_soft, pal.border);
                            }
                        });
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(format!("{}: {}", t("Request URL"), preset.base_url)).font(FontId::monospace(10.5)).color(pal.text_2),
                                )
                                .selectable(false),
                            );
                            ui.add(
                                egui::Label::new(RichText::new(format!("· {}: {}", t("Default model"), preset.default_model)).size(11.0).color(pal.muted))
                                    .selectable(false),
                            );
                        });
                        ui.add_space(8.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(t("API Key")).size(12.0).color(pal.text_2));
                            let hint = match &existing {
                                Some(p) if p.has_key => {
                                    let masked = if p.key_hint.is_empty() { "••••".to_string() } else { p.key_hint.clone() };
                                    t("Saved ({hint}) — leave blank to keep").replace("{hint}", &masked)
                                }
                                _ => t("sk-…"),
                            };
                            let te = egui::TextEdit::singleline(&mut quick.api_key)
                                .password(!quick.show_key)
                                .hint_text(RichText::new(hint).size(12.0).color(pal.placeholder))
                                .desired_width(240.0)
                                .font(FontId::monospace(12.0))
                                .text_color(pal.text)
                                .margin(Margin::symmetric(8, 5))
                                // Same 28 px height as the Show key / Save provider buttons.
                                .min_size(egui::vec2(0.0, 28.0))
                                .vertical_align(Align::Center);
                            let te_resp = ui.add(te);
                            if te_resp.changed() {
                                quick.error = None;
                            }
                            let enter = te_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                            if crate::ui::text_button(ui, pal, &t(if quick.show_key { "Hide key" } else { "Show key" }), Btn::Ghost, true).clicked() {
                                quick.show_key = !quick.show_key;
                            }
                            let can_save = !quick.api_key.trim().is_empty() || existing.as_ref().map(|p| p.has_key).unwrap_or(false);
                            let save_clicked = crate::ui::text_button(ui, pal, &t("Save provider"), Btn::Primary, can_save).clicked();
                            if can_save && (save_clicked || enter) {
                                save_preset_id = Some(preset.id);
                            }
                        });
                        if let Some(err) = &quick.error {
                            ui.add_space(2.0);
                            ui.add(egui::Label::new(RichText::new(err).size(11.5).color(pal.danger)).wrap());
                        }
                    });
                });
        }
    }) {
        app.toggle_section("Choose provider");
    };
    if open_custom {
        // Leaving quick setup for the full editor: drop the typed key from memory.
        quick.api_key.clear();
        quick.show_key = false;
        quick.error = None;
    }
    ctx.data_mut(|d| d.insert_temp(quick_id, quick.clone()));
    if open_custom {
        app.profile_draft = Some(ProfileDraft::blank());
        return;
    }
    if let Some(pid) = save_preset_id {
        if let Some(preset) = PROVIDER_PRESETS.iter().find(|p| p.id == pid) {
            let existing = preset_matching_profile(preset, &app.profiles).cloned();
            let payload = preset_profile_payload(preset, &quick.api_key, existing.as_ref());
            match app.save_preset_profile(&payload, ctx) {
                Ok(_) => {
                    quick.api_key.clear();
                    quick.show_key = false;
                    quick.error = None;
                    profiles = app.profiles.clone();
                }
                Err(e) => quick.error = Some(e),
            }
        }
        ctx.data_mut(|d| d.insert_temp(quick_id, quick.clone()));
    }
    // Provider library with brand icons (official APIs, coding plans, relays, local).
    crate::ui::catalog::provider_library_section(app, ui, ctx);
    let collapsed_2 = app.settings.collapsed_sections.iter().any(|s| s == "Saved providers");
    if section(pal, ui, "Saved providers", collapsed_2, |ui| {
        if profiles.is_empty() {
            ui.label(RichText::new(t("No providers yet. Add one to use OpenAI / Anthropic endpoints with your own API key.")).size(12.0).color(pal.muted));
        }
        let mut edit: Option<ProfileDraft> = None;
        let mut del: Option<String> = None;
        for p in &profiles {
            let kind = if p.kind == "anthropic" { "Anthropic Messages" } else { "OpenAI-compatible" };
            egui::Frame::new()
                .fill(pal.surface_2)
                .stroke(Stroke::new(1.0_f32, pal.border))
                .corner_radius(CornerRadius::same(crate::ui::R_LG))
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.with_layout(Layout::top_down(Align::Min), |ui| {
                        // Row 1: profile name (truncated beside the measured icon buttons) + Edit/Delete.
                        ui.horizontal(|ui| {
                            let spacing = ui.spacing().item_spacing.x;
                            let btn_w = 22.0 * 2.0 + spacing; // Edit + Delete icon buttons
                            let name_max = (ui.available_width() - btn_w - spacing - 4.0).max(48.0);
                            let name_show = crate::ui::truncate_width(ui.painter(), &p.name, FontId::proportional(13.0), name_max);
                            let name_resp = ui.add(egui::Label::new(RichText::new(name_show.clone()).size(13.0).color(pal.text).strong()).selectable(false));
                            if name_show != p.name {
                                name_resp.on_hover_text(&p.name);
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if crate::ui::icon_button(ui, pal, Icon::Trash, 22.0, false, t("Delete")).clicked() {
                                    del = Some(p.id.clone());
                                }
                                if crate::ui::icon_button(ui, pal, Icon::Edit, 22.0, false, t("Edit")).clicked() {
                                    edit = Some(ProfileDraft::from_view(p));
                                }
                            });
                        });
                        // Row 2: wire format pill + API key hint. `horizontal_wrapped` lets the
                        // key hint wrap below the pill at the minimum window width instead of
                        // colliding with the icon buttons or overflowing the card.
                        ui.horizontal_wrapped(|ui| {
                            crate::ui::pill(ui, pal, kind, pal.primary_ink, pal.primary_soft, pal.primary_soft_2);
                            let key_text = format!("{}: {}", t("API Key"), if p.has_key { p.key_hint.clone() } else { t("No API key saved").to_string() });
                            let key_max = (ui.available_width() - 4.0).max(40.0);
                            let key_show = crate::ui::truncate_width(ui.painter(), &key_text, FontId::proportional(11.0), key_max);
                            let key_resp = ui.label(RichText::new(key_show.clone()).size(11.0).color(pal.muted));
                            if key_show != key_text {
                                key_resp.on_hover_text(&key_text);
                            }
                        });
                        ui.label(RichText::new(crate::ui::truncate(&p.base_url, 70)).font(FontId::monospace(10.5)).color(pal.text_2));
                        if !p.model.is_empty() {
                            ui.label(RichText::new(format!("{}: {}", t("Default model"), p.model)).size(11.0).color(pal.muted));
                        }
                    });
                });
            ui.add_space(5.0);
        }
        if let Some(d) = edit {
            app.profile_draft = Some(d);
        }
        if let Some(id) = del {
            app.delete_profile(&id);
        }
        ui.add_space(4.0);
        if crate::ui::text_button(ui, pal, &format!("+ {}", t("Add provider")), Btn::Primary, true).clicked() {
            app.profile_draft = Some(ProfileDraft::blank());
        }
    }) {
        app.toggle_section("Saved providers");
    };
}

fn profile_editor(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let Some(draft) = app.profile_draft.as_mut() else { return };
    let mut save = false;
    let mut cancel = false;
    let mut fetch = false;
    let mut preset: Option<&'static str> = None;
    let mut select_all = false;
    let mut clear_models = false;
    ui.label(RichText::new(t(if draft.editing_id.is_some() { "Edit provider" } else { "Add provider" })).size(13.0).color(pal.text).strong());
    ui.add_space(6.0);
    let mut copy_key = String::new();
    let mut copy_requested = false;
    // Column-responsive field widths: at the normal window size these clamp to the original
    // 360 / 250 / 240 px boxes, while at the minimum window size they shrink so the grid
    // never overflows the settings sheet. Rows with extra buttons wrap via horizontal_wrapped.
    // Measure the widest localized label in column 1 so the field column reserves its real width.
    let label_col_w = [t("Name"), t("Note"), t("Website"), t("Upstream format"), t("Request URL"), t("Default model"), "API Key".to_string()]
        .iter()
        .map(|l| ui.painter().layout_no_wrap(l.clone(), FontId::proportional(12.0), Color32::WHITE).size().x)
        .fold(0.0_f32, f32::max);
    let spacing = ui.spacing().item_spacing.x;
    let field_w = (ui.available_width() - label_col_w - 16.0).clamp(120.0, 360.0);
    egui::Grid::new("prov-grid").num_columns(2).spacing([10.0, 8.0]).show(ui, |ui| {
        ui.label(RichText::new(t("Name")).size(12.0).color(pal.text_2));
        text_field(ui, pal, &mut draft.name, &t("e.g. company account"), field_w, false);
        ui.end_row();
        ui.label(RichText::new(t("Note")).size(12.0).color(pal.text_2));
        text_field(ui, pal, &mut draft.note, "", field_w, false);
        ui.end_row();
        ui.label(RichText::new(t("Website")).size(12.0).color(pal.text_2));
        text_field(ui, pal, &mut draft.website, "https://…", field_w, false);
        ui.end_row();
        ui.label(RichText::new(t("Upstream format")).size(12.0).color(pal.text_2));
        ui.horizontal_wrapped(|ui| {
            let is_oai = draft.kind == "openai";
            if ui.selectable_label(!is_oai, t("Anthropic Messages")).clicked() {
                draft.kind = "anthropic".into();
            }
            if ui.selectable_label(is_oai, t("OpenAI-compatible (/chat/completions)")).clicked() {
                draft.kind = "openai".into();
                draft.auth = "bearer".into();
            }
        });
        ui.end_row();
        if draft.kind == "anthropic" {
            ui.label(RichText::new("Auth").size(12.0).color(pal.text_2));
            ui.horizontal_wrapped(|ui| {
                let xkey = draft.auth != "bearer";
                if ui.selectable_label(xkey, "x-api-key").clicked() {
                    draft.auth = "x-api-key".into();
                }
                if ui.selectable_label(!xkey, "Authorization: Bearer").clicked() {
                    draft.auth = "bearer".into();
                }
            });
            ui.end_row();
        }
        ui.label(RichText::new(t("Request URL")).size(12.0).color(pal.text_2));
        text_field(ui, pal, &mut draft.base_url, "https://api.example.com/v1", field_w, true);
        ui.end_row();
        ui.label(RichText::new("API Key").size(12.0).color(pal.text_2));
        let show_label = t(if draft.show_key { "Hide key" } else { "Show key" });
        let copy_label = t("Copy");
        let key_btns_w = crate::ui::button_width(ui, &show_label) + crate::ui::button_width(ui, &copy_label) + 2.0 * spacing;
        let key_w = (field_w - key_btns_w - 2.0 * spacing).clamp(100.0, 250.0);
        ui.horizontal_wrapped(|ui| {
            let hint = if draft.editing_id.is_some() {
                let masked = if draft.key_hint.is_empty() { "••••".to_string() } else { draft.key_hint.clone() };
                t("Saved ({hint}) — leave blank to keep").replace("{hint}", &masked)
            } else {
                t("sk-…")
            };
            let te = egui::TextEdit::singleline(&mut draft.api_key)
                .password(!draft.show_key)
                .hint_text(RichText::new(hint).size(12.0).color(pal.placeholder))
                .desired_width(key_w)
                .font(FontId::monospace(12.0))
                .text_color(pal.text)
                .margin(Margin::symmetric(8, 5))
                .min_size(egui::vec2(0.0, 28.0))
                .vertical_align(Align::Center);
            ui.add(te);
            if crate::ui::text_button(ui, pal, &show_label, Btn::Ghost, true).clicked() {
                draft.show_key = !draft.show_key;
            }
            copy_key = draft.api_key.clone();
            let copy_enabled = !copy_key.trim().is_empty();
            let _ = &copy_key;
            if crate::ui::text_button(ui, pal, &copy_label, Btn::Ghost, copy_enabled).clicked() {
                copy_requested = true;
            }
        });
        ui.end_row();
        ui.label(RichText::new(t("Default model")).size(12.0).color(pal.text_2));
        let fetch_label = t("Fetch model list");
        let fetch_w = crate::ui::button_width(ui, &fetch_label);
        let model_w = (field_w - fetch_w - spacing).clamp(100.0, 240.0);
        ui.horizontal_wrapped(|ui| {
            text_field(ui, pal, &mut draft.model, "", model_w, true);
            if crate::ui::text_button(ui, pal, &fetch_label, Btn::Soft, !draft.models_loading).clicked() {
                fetch = true;
            }
        });
        ui.end_row();
    });
    // The fetch progress sits below the grid: inside the "Default model" row the spinner and
    // the localized label overflowed the settings sheet in de / fr / ru.
    if draft.models_loading {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(RichText::new(t("Fetching models…")).size(11.0).color(pal.muted));
        });
    }
    if copy_requested && !copy_key.trim().is_empty() {
        ctx.copy_text(copy_key.trim().to_string());
    }
    let _ = &copy_requested;
    if let Some(err) = &draft.error {
        ui.label(RichText::new(err).size(11.5).color(pal.danger));
    }
    if !draft.models.is_empty() {
        ui.add_space(4.0);
        let picked_n = draft.models.iter().filter(|m| draft.picked.contains(m)).count();
        ui.horizontal(|ui| {
            // Truncate the title + counter to the room left beside the measured Clear /
            // Select all buttons so long localized labels never collide with them.
            let spacing = ui.spacing().item_spacing.x;
            let clear_label = t("Clear");
            let select_label = t("Select all");
            let btns_w = crate::ui::button_width(ui, &clear_label) + crate::ui::button_width(ui, &select_label) + 2.0 * spacing + 4.0;
            let left_max = (ui.available_width() - btns_w).max(70.0);
            let title_text = t("Available models");
            let title_show = crate::ui::truncate_width(ui.painter(), &title_text, FontId::proportional(11.0), left_max);
            let title_w = ui.painter().layout_no_wrap(title_show.clone(), FontId::proportional(11.0), pal.muted).size().x;
            ui.label(RichText::new(title_show).size(11.0).color(pal.muted).strong());
            let count_text = tv("{picked} / {total} models selected", &[("picked", &picked_n.to_string()), ("total", &draft.models.len().to_string())]);
            let count_max = (left_max - title_w - spacing - 4.0).max(0.0);
            if count_max >= 24.0 {
                let count_show = crate::ui::truncate_width(ui.painter(), &count_text, FontId::proportional(11.0), count_max);
                let count_resp = ui.label(RichText::new(count_show.clone()).size(11.0).color(pal.success));
                if count_show != count_text {
                    count_resp.on_hover_text(&count_text);
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if crate::ui::text_button(ui, pal, &clear_label, Btn::Subtle, picked_n > 0).clicked() {
                    clear_models = true;
                }
                if crate::ui::text_button(ui, pal, &select_label, Btn::Subtle, picked_n < draft.models.len()).clicked() {
                    select_all = true;
                }
            });
        });
        ScrollArea::vertical().scroll_source(crate::ui::wheel_scroll()).id_salt("fetched-models").max_height(110.0).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                for m in draft.models.clone() {
                    let picked = draft.picked.contains(&m);
                    let is_default = draft.model.trim() == m;
                    // ✓ = offered in the chat model picker, ★ = default model for new sessions.
                    // Click a chip to toggle it in/out of the provider's model list.
                    let label = match (picked, is_default) {
                        (true, true) => format!("✓★ {m}"),
                        (true, false) => format!("✓ {m}"),
                        (false, true) => format!("★ {m}"),
                        (false, false) => m.clone(),
                    };
                    if crate::ui::text_button(ui, pal, &label, if picked { Btn::Soft } else { Btn::Subtle }, true).clicked() {
                        if let Some(pos) = draft.picked.iter().position(|x| x == &m) {
                            draft.picked.remove(pos);
                        } else {
                            draft.picked.push(m.clone());
                            if draft.model.trim().is_empty() {
                                draft.model = m.clone();
                            }
                        }
                    }
                }
            });
        });
    }
    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(t("Quick fill")).size(11.0).color(pal.muted));
        for (label, id) in [("Anthropic", "anthropic"), ("OpenAI", "openai"), ("DeepSeek", "deepseek")] {
            if crate::ui::text_button(ui, pal, label, Btn::Ghost, true).clicked() {
                preset = Some(id);
            }
        }
    });
    ui.add_space(10.0);
    ui.horizontal(|ui| {
        if crate::ui::text_button(ui, pal, &t("Save provider"), Btn::Primary, true).clicked() {
            save = true;
        }
        if crate::ui::text_button(ui, pal, &t("Cancel"), Btn::Ghost, true).clicked() {
            cancel = true;
        }
    });
    // Apply deferred actions (avoid holding the &mut draft borrow).
    if let Some(p) = preset {
        if let Some(d) = app.profile_draft.as_mut() {
            match p {
                "anthropic" => {
                    d.kind = "anthropic".into();
                    d.auth = "x-api-key".into();
                    d.base_url = "https://api.anthropic.com".into();
                    if d.model.is_empty() {
                        d.model = "claude-sonnet-5-6".into();
                    }
                }
                "openai" => {
                    d.kind = "openai".into();
                    d.auth = "bearer".into();
                    d.base_url = "https://api.openai.com/v1".into();
                }
                _ => {
                    d.kind = "openai".into();
                    d.auth = "bearer".into();
                    d.base_url = "https://api.deepseek.com".into();
                    if d.model.is_empty() {
                        d.model = "deepseek-flash".into();
                    }
                }
            }
        }
    }
    if select_all {
        if let Some(d) = app.profile_draft.as_mut() {
            d.picked = d.models.clone();
            if d.model.trim().is_empty() {
                d.model = d.models.first().cloned().unwrap_or_default();
            }
        }
    }
    if clear_models {
        if let Some(d) = app.profile_draft.as_mut() {
            d.picked.clear();
        }
    }
    if fetch {
        app.fetch_models_for_draft(ctx);
        // keep the just-set loading flag visible even though the draft was borrowed above
        ctx.request_repaint();
    }
    if cancel {
        app.profile_draft = None;
    }
    if save {
        app.save_profile_draft(ctx);
    }
}

/// Prompt templates (moved here from the left sidebar): create / edit / delete reusable
/// prompts and insert one into the composer with a click.
fn prompts(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    ui.horizontal(|ui| {
        if crate::ui::text_button(ui, pal, &format!("+ {}", t("New prompt")), Btn::Primary, true).clicked() {
            app.prompt_draft = Some(PromptDraft { index: None, title: String::new(), text: String::new() });
            crate::ui::overlays::raise_window(ctx, "prompt");
        }
    });
    ui.add_space(8.0);
    if app.settings.prompts.is_empty() {
        ui.label(RichText::new(t("No prompts yet. Save reusable prompts and click one to insert it into the composer.")).size(12.0).color(pal.muted));
    }
    let mut use_idx: Option<usize> = None;
    let mut edit_idx: Option<usize> = None;
    let mut del_idx: Option<usize> = None;
    for (i, p) in app.settings.prompts.iter().enumerate() {
        egui::Frame::new()
            .fill(pal.surface_2)
            .stroke(Stroke::new(1.0_f32, pal.border))
            .corner_radius(CornerRadius::same(crate::ui::R_LG))
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    ui.horizontal(|ui| {
                        // Truncate a long prompt title before the trailing Edit / Delete icon
                        // buttons so it never runs underneath them.
                        let spacing = ui.spacing().item_spacing.x;
                        let btn_w = 22.0 * 2.0 + spacing;
                        let title_full = if p.title.is_empty() { t("(untitled)") } else { p.title.clone() };
                        let title_max = (ui.available_width() - btn_w - spacing - 4.0).max(48.0);
                        let title_show = crate::ui::truncate_width(ui.painter(), &title_full, FontId::proportional(13.0), title_max);
                        let title_resp = ui.add(egui::Label::new(RichText::new(title_show.clone()).size(13.0).color(pal.text).strong()).selectable(false));
                        if title_show != title_full {
                            title_resp.on_hover_text(&title_full);
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if crate::ui::icon_button(ui, pal, Icon::Trash, 22.0, false, t("Delete")).clicked() {
                                del_idx = Some(i);
                            }
                            if crate::ui::icon_button(ui, pal, Icon::Edit, 22.0, false, t("Edit prompt")).clicked() {
                                edit_idx = Some(i);
                            }
                        });
                    });
                    ui.add(egui::Label::new(RichText::new(crate::ui::truncate(&p.text, 220)).size(11.5).color(pal.muted)).wrap());
                    ui.add_space(4.0);
                    if crate::ui::text_button(ui, pal, &t("Use prompt"), Btn::Soft, true).clicked() {
                        use_idx = Some(i);
                    }
                });
            });
        ui.add_space(6.0);
    }
    if let Some(i) = use_idx {
        if let Some(p) = app.settings.prompts.get(i).cloned() {
            app.composer_mode = ComposerMode::Chat;
            app.composer_text = p.text;
            app.composer_focus = true;
            // Split mode already shows the chat in the left pane; keep `active_tab` tracking
            // the right-pane file so File-menu Save / Close stay enabled for it.
            if !(app.file_mode_split() && app.split_file.is_some()) {
                app.active_tab = "agent".into();
            }
            close_settings(app, ctx);
        }
    }
    if let Some(i) = edit_idx {
        if let Some(p) = app.settings.prompts.get(i).cloned() {
            app.prompt_draft = Some(PromptDraft { index: Some(i), title: p.title, text: p.text });
            crate::ui::overlays::raise_window(ctx, "prompt");
        }
    }
    if let Some(i) = del_idx {
        app.settings.prompts.remove(i);
        let _ = app.settings.save(&app.cfg_dir);
    }
}

// ------------------------------------------------------------------ step timeout control

/// Preset stops of the step-timeout track, in seconds. Every segment between consecutive
/// stops gets the same width on the track, so short useful values (30 s, 1 min, 2 min) are
/// as easy to hit as the long ones while every whole second in 0..=3600 stays reachable.
const STEP_TIMEOUT_STOPS: [u32; 8] = [0, 30, 60, 120, 300, 600, 1800, 3600];
/// Upper bound of the step timeout (seconds), matching `app::clamp_step_timeout_secs`.
const STEP_TIMEOUT_MAX: u32 = 3600;
/// Height of the custom slider widget: tick-label row + track/thumb row.
const STEP_TIMEOUT_SLIDER_H: f32 = 48.0;
const STEP_TIMEOUT_LABEL_ROW_H: f32 = 16.0;
const STEP_TIMEOUT_TRACK_BAND_H: f32 = 26.0;
/// Horizontal inset of the track inside the widget, so the thumb never clips at 0 / max.
const STEP_TIMEOUT_TRACK_INSET: f32 = 11.0;
const STEP_TIMEOUT_TRACK_THICKNESS: f32 = 4.0;

/// Preset stops along the step-timeout track (seconds).
fn step_timeout_stops() -> &'static [u32] {
    &STEP_TIMEOUT_STOPS
}

/// Track fraction (0..=1) for `secs` (clamped to 0..=3600). The track is piecewise-linear
/// with equal-width segments between consecutive stops: stop `i` sits at `i / (n - 1)`.
fn step_timeout_fraction_for_value(secs: u32) -> f32 {
    let stops = step_timeout_stops();
    let segs = (stops.len() - 1) as f32;
    let v = secs.min(STEP_TIMEOUT_MAX) as f32;
    for i in 0..stops.len() - 1 {
        let (a, b) = (stops[i], stops[i + 1]);
        if v <= b as f32 {
            let t = (v - a as f32) / (b - a) as f32;
            return (i as f32 + t) / segs;
        }
    }
    1.0
}

/// Inverse of [`step_timeout_fraction_for_value`]: whole seconds (0..=3600) at track
/// fraction `f` (clamped to 0..=1 and rounded to the nearest second).
fn step_timeout_value_at_fraction(f: f32) -> u32 {
    let stops = step_timeout_stops();
    let f = if f.is_nan() { 0.0 } else { f.clamp(0.0, 1.0) };
    let segs = (stops.len() - 1) as f32;
    let pos = f * segs;
    let i = (pos.floor() as usize).min(stops.len() - 2);
    let t = (pos - i as f32).clamp(0.0, 1.0);
    let a = stops[i] as f32;
    let b = stops[i + 1] as f32;
    (a + t * (b - a)).round().clamp(0.0, STEP_TIMEOUT_MAX as f32) as u32
}

/// Whole seconds under pointer `x` on a track spanning `track_left..=track_right`.
fn step_timeout_value_at_x(x: f32, track_left: f32, track_right: f32) -> u32 {
    let w = track_right - track_left;
    if w <= 0.0 {
        return 0;
    }
    step_timeout_value_at_fraction((x - track_left) / w)
}

/// Human-readable label for a timeout value: the i18n key `"No limit"` for 0, compact
/// units otherwise (`30s`, `1m`, `2m`, `1m 30s`, `1h`).
fn format_step_timeout_label(secs: u32) -> String {
    let secs = secs.min(STEP_TIMEOUT_MAX);
    if secs == 0 {
        return "No limit".to_string();
    }
    if secs >= 3600 {
        return "1h".to_string();
    }
    if secs >= 60 {
        let (m, s) = (secs / 60, secs % 60);
        return if s == 0 { format!("{m}m") } else { format!("{m}m {s}s") };
    }
    format!("{secs}s")
}

/// Parse the step-timeout text box: trimmed ASCII digits only, clamped to 0..=3600.
/// `None` for empty or non-numeric input (the caller restores the current value).
fn parse_step_timeout_input(input: &str) -> Option<u32> {
    let s = input.trim();
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n = s.bytes().fold(0_u32, |acc, b| acc.saturating_mul(10).saturating_add(u32::from(b - b'0')));
    Some(n.min(STEP_TIMEOUT_MAX))
}

/// egui temp-data id: text currently in the step-timeout input box (never persisted).
fn step_timeout_input_id() -> egui::Id {
    egui::Id::new("tea-step-timeout-input")
}

/// egui temp-data id: live drag preview of the step-timeout track while the pointer is held.
fn step_timeout_drag_id() -> egui::Id {
    egui::Id::new("tea-step-timeout-drag")
}

/// Step-timeout control: a plain digits-only text box for exact seconds plus a dedicated
/// draggable track below it (labeling the preset stops above each tick). Typing commits on
/// Enter or focus loss; dragging the track previews live and commits once on release. The
/// text box and the track always show the same value.
fn step_timeout_control(app: &mut NativeApp, ui: &mut Ui, pal: &Palette) {
    let ctx = ui.ctx().clone();
    let current = app.settings.step_timeout_secs.min(STEP_TIMEOUT_MAX);
    let input_id = step_timeout_input_id();
    let drag_id = step_timeout_drag_id();
    // While the track is being dragged its preview value drives both the track and the box.
    let preview = ctx.data(|d| d.get_temp::<u32>(drag_id));
    let shown = preview.unwrap_or(current);
    let focused = ctx.memory(|m| m.has_focus(input_id));
    let mut text = ctx.data(|d| d.get_temp::<String>(input_id)).unwrap_or_else(|| shown.to_string());
    if !focused && text != shown.to_string() {
        text = shown.to_string();
    }
    let mut typed_commit = None;
    ui.horizontal(|ui| {
        ui.label(RichText::new(t("Step timeout (seconds)")).size(12.0).color(pal.text_2));
        let resp = ui.add(
            egui::TextEdit::singleline(&mut text)
                .id(input_id)
                .hint_text(RichText::new("0").size(12.0).color(pal.placeholder))
                .desired_width(84.0)
                .font(FontId::monospace(12.0))
                .text_color(pal.text)
                .margin(Margin::symmetric(8, 5))
                .min_size(vec2(0.0, 28.0))
                .vertical_align(Align::Center)
                .horizontal_align(Align::RIGHT)
                .char_limit(4),
        );
        // Digits only: non-digit characters (typed or pasted) are dropped immediately.
        if text.bytes().any(|b| !b.is_ascii_digit()) {
            text.retain(|c| c.is_ascii_digit());
        }
        ui.label(RichText::new(t("s")).size(11.5).color(pal.muted));
        // Enter (which surrenders focus in a single-line TextEdit) or clicking away commits.
        if resp.lost_focus() {
            match parse_step_timeout_input(&text) {
                Some(v) => {
                    text = v.to_string();
                    if v != current {
                        typed_commit = Some(v);
                    }
                }
                None => text = shown.to_string(),
            }
        }
    });
    ctx.data_mut(|d| d.insert_temp(input_id, text));
    if let Some(v) = typed_commit {
        app.set_step_timeout(v);
    }

    ui.label(RichText::new(t("Type exact seconds or drag the bar below to adjust.")).size(11.0).color(pal.muted));
    let (_, track_commit) = step_timeout_slider(ui, pal, app.settings.step_timeout_secs.min(STEP_TIMEOUT_MAX));
    if let Some(v) = track_commit {
        app.set_step_timeout(v);
    }
}

/// Dedicated draggable track for the step timeout: preset stop labels above the track,
/// equal-width segments between stops, a filled portion up to the thumb and tick marks.
/// Returns the value to display this frame plus `Some(secs)` on the frame the pointer is
/// released (or clicks) so the caller commits it once through `set_step_timeout`.
fn step_timeout_slider(ui: &mut Ui, pal: &Palette, current: u32) -> (u32, Option<u32>) {
    let ctx = ui.ctx().clone();
    let width = ui.available_width().max(120.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(width, STEP_TIMEOUT_SLIDER_H), Sense::click_and_drag());
    let drag_id = step_timeout_drag_id();
    let track_left = rect.left() + STEP_TIMEOUT_TRACK_INSET;
    let track_right = rect.right() - STEP_TIMEOUT_TRACK_INSET;
    let track_cy = rect.bottom() - STEP_TIMEOUT_TRACK_BAND_H / 2.0;
    let label_cy = rect.top() + STEP_TIMEOUT_LABEL_ROW_H / 2.0;

    let mut preview = ctx.data(|d| d.get_temp::<u32>(drag_id));
    let mut committed = None;
    let pointer_x = resp.interact_pointer_pos().map(|p| p.x);
    if resp.is_pointer_button_down_on() {
        if let Some(x) = pointer_x {
            let v = step_timeout_value_at_x(x, track_left, track_right);
            preview = Some(v);
            ctx.data_mut(|d| d.insert_temp(drag_id, v));
            ctx.request_repaint(); // let the text box mirror the preview on the next frame
        }
    } else if let Some(v) = preview {
        // Released (the temp preview only exists while the pointer is held on the track):
        // commit the previewed value once.
        preview = None;
        committed = Some(v);
        ctx.data_mut(|d| d.remove::<u32>(drag_id));
    } else if resp.clicked() {
        // Synthetic press+release in the same frame: commit the clicked position directly.
        if let Some(x) = pointer_x {
            committed = Some(step_timeout_value_at_x(x, track_left, track_right));
        }
    }
    // On the release frame the preview has been taken as `committed`: keep painting the
    // committed value so the thumb never flashes back to the old value for one frame.
    let value = committed.or(preview).unwrap_or(current.min(STEP_TIMEOUT_MAX));
    let active = resp.is_pointer_button_down_on() || resp.dragged();
    let hovered = resp.hovered();
    let painter = ui.painter().clone();

    let stops = step_timeout_stops();
    let segs = (stops.len() - 1) as f32;
    let track_w = track_right - track_left;
    let tick_x = |i: usize| track_left + track_w * (i as f32 / segs);
    let label_color = |stop: u32| if stop == value { pal.primary_ink } else { pal.muted };

    // ---- stop labels above the track: first/last pinned to the edges so they never
    // clip; inner labels are skipped when the available width cannot fit them all ----
    let font = FontId::proportional(10.5);
    let galleys: Vec<_> = stops.iter().map(|&stop| painter.layout_no_wrap(t(format_step_timeout_label(stop)), font.clone(), label_color(stop))).collect();
    let last = stops.len() - 1;
    let mut rects: Vec<Rect> = Vec::with_capacity(stops.len());
    for (i, galley) in galleys.iter().enumerate() {
        let size = galley.size();
        let left = if i == 0 {
            rect.left()
        } else if i == last {
            rect.right() - size.x
        } else {
            tick_x(i) - size.x / 2.0
        };
        rects.push(Rect::from_min_size(pos2(left, label_cy - size.y / 2.0), size));
    }
    let mut shown = vec![false; stops.len()];
    shown[0] = true;
    shown[last] = true;
    for i in 1..last {
        let r = rects[i].expand(3.0);
        if !(0..stops.len()).any(|j| shown[j] && r.intersects(rects[j])) {
            shown[i] = true;
        }
    }
    for (i, (galley, r)) in galleys.into_iter().zip(rects).enumerate() {
        if shown[i] {
            painter.galley(r.min, galley, label_color(stops[i]));
        }
    }

    // ---- track, filled portion up to the thumb, and a tick mark at every stop ----
    let half = STEP_TIMEOUT_TRACK_THICKNESS / 2.0;
    let track_rect = Rect::from_min_max(pos2(track_left, track_cy - half), pos2(track_right, track_cy + half));
    painter.rect_filled(track_rect, CornerRadius::same(2), pal.surface_3);
    let thumb_x = track_left + track_w * step_timeout_fraction_for_value(value);
    if thumb_x > track_left + 0.5 {
        let filled = Rect::from_min_max(track_rect.min, pos2(thumb_x, track_rect.max.y));
        painter.rect_filled(filled, CornerRadius::same(2), pal.primary);
    }
    for i in 0..stops.len() {
        let x = tick_x(i);
        let col = if x <= thumb_x + 0.5 { crate::ui::mix(pal.primary, pal.surface, 0.55) } else { pal.border_strong };
        painter.line_segment([pos2(x, track_cy - 5.0), pos2(x, track_cy + 5.0)], Stroke::new(1.5_f32, col));
    }

    // ---- thumb: a surface halo cleanly masks the track and ticks under it ----
    let (halo_r, dot_r, inner_r) = if active {
        (11.0, 8.0, Some(2.2_f32))
    } else if hovered {
        (10.0, 7.5, None)
    } else {
        (9.5, 7.0, None)
    };
    let thumb = pos2(thumb_x, track_cy);
    painter.circle_filled(thumb, halo_r, pal.surface);
    painter.circle_filled(thumb, dot_r, pal.primary);
    if let Some(r) = inner_r {
        painter.circle_filled(thumb, r, pal.surface);
    }

    let label = format!("{}: {}", t("Step timeout (seconds)"), t(format_step_timeout_label(value)));
    resp.widget_info(|| egui::WidgetInfo::slider(true, value as f64, label.clone()));
    if active || hovered {
        ctx.set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
    }
    (value, committed)
}

pub(crate) fn session_defaults(app: &mut NativeApp, ui: &mut Ui) {
    let pal = app.theme.palette();
    let collapsed_4 = app.settings.collapsed_sections.iter().any(|s| s == "Policy");
    if section(pal, ui, "Policy", collapsed_4, |ui| {
        // Wrapping row: long localized mode names wrap onto a second line at narrow widths
        // instead of overflowing the section card.
        ui.horizontal_wrapped(|ui| {
            for (mode, label) in [("workspace-write", "Smart authorization"), ("read-only", "Read only"), ("full-access", "Full access")] {
                // Highlight what the running sidecar actually enforces (server state),
                // falling back to the saved setting when disconnected.
                let active = app.active_policy_mode() == mode;
                if crate::ui::text_button(ui, pal, &t(label), if active { Btn::Soft } else { Btn::Ghost }, true).clicked() && !active {
                    app.set_policy_mode(mode);
                }
            }
        });
    }) {
        app.toggle_section("Policy");
    };
    let collapsed_5 = app.settings.collapsed_sections.iter().any(|s| s == "Plan");
    if section(pal, ui, "Plan", collapsed_5, |ui| {
        ui.checkbox(&mut app.settings.plan_first, RichText::new(t("Plan before acting (plan_first)")).size(12.0).color(pal.text));
        ui.checkbox(&mut app.settings.verify_gate, RichText::new(t("Verify on stop (verify_gate)")).size(12.0).color(pal.text));
        let mut ptc = app.settings.ptc;
        if ui.checkbox(&mut ptc, RichText::new(t("PTC mode — call tools only through run_code programs")).size(12.0).color(pal.text)).changed() {
            app.set_ptc_mode(ptc);
        }
        ui.label(
            RichText::new(t(
                "The model writes short JavaScript/TypeScript programs that call the other tools through a generated SDK. Tool calls inside programs still follow permissions and approvals.",
            ))
            .size(11.0)
            .color(pal.muted),
        );
    }) {
        app.toggle_section("Plan");
    };
    let collapsed_layout = app.settings.collapsed_sections.iter().any(|s| s == "Layout");
    if section(pal, ui, "Layout", collapsed_layout, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(t("Layout convention")).size(12.0).color(pal.text_2));
            let cur = app.settings.layout_mode.clone();
            let label = match cur.as_str() {
                "off" => t("Off"),
                "warn" => t("Warn"),
                "enforce" => t("Enforce"),
                "fix" => t("Fix automatically"),
                _ => t("Follow config (default)"),
            };
            egui::ComboBox::from_id_salt("sd-layout-mode").selected_text(RichText::new(label).size(12.5).color(pal.text)).width(180.0).show_ui(ui, |ui| {
                for (val, key) in [("", "Follow config (default)"), ("enforce", "Enforce"), ("warn", "Warn"), ("fix", "Fix automatically"), ("off", "Off")] {
                    if ui.selectable_label(cur == val, t(key)).clicked() && cur != val {
                        app.set_layout_mode(val);
                    }
                }
            });
        });
        ui.label(
            RichText::new(t(
                "New files must follow the workspace layout convention (src/ tests/ docs/ scripts/ layout and naming); scratch files belong under .tea/scratch/. Mode changes apply to subsequent turns.",
            ))
            .size(11.0)
            .color(pal.muted),
        );
    }) {
        app.toggle_section("Layout");
    };
    let collapsed_reasoning = app.settings.collapsed_sections.iter().any(|s| s == "Reasoning");
    if section(pal, ui, "Reasoning", collapsed_reasoning, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(t("Reasoning effort")).size(12.0).color(pal.text_2));
            let cur = app.settings.reasoning_effort.clone();
            let choices = crate::reasoning::effort_choices(&cur, &crate::reasoning::current_model(app));
            let mut pick: Option<String> = None;
            // `ComboBox::height` limits the popup menu height, not the button: leave it at the
            // default so every reasoning-effort choice is visible in the open menu.
            egui::ComboBox::from_id_salt("sd-reasoning-effort")
                .selected_text(RichText::new(crate::reasoning::effort_label(&cur)).size(12.5).color(pal.text))
                .width(180.0)
                .show_ui(ui, |ui| {
                    for value in &choices {
                        let label = crate::reasoning::effort_label(value);
                        if ui.selectable_label(cur == *value, label).clicked() && cur != *value {
                            pick = Some(value.clone());
                        }
                    }
                });
            if let Some(v) = pick {
                app.set_reasoning_effort(&v);
            }
        });
    }) {
        app.toggle_section("Reasoning");
    };
    let collapsed_step_timeout = app.settings.collapsed_sections.iter().any(|s| s == "Step timeout");
    if section(pal, ui, "Step timeout", collapsed_step_timeout, |ui| {
        step_timeout_control(app, ui, pal);
        ui.label(
            RichText::new(t(
                "Each tool step times out after this many seconds; the partial output is returned so the model can decide to keep waiting, read more output or skip. 0 = no limit.",
            ))
            .size(11.0)
            .color(pal.muted),
        );
    }) {
        app.toggle_section("Step timeout");
    };
    let collapsed_6 = app.settings.collapsed_sections.iter().any(|s| s == "Context window");
    if section(pal, ui, "Context window", collapsed_6, |ui| {
        text_field(ui, pal, &mut app.settings.context_window, &t("auto"), 160.0, true);
        ui.label(
            RichText::new(t("Optional — override the model's context window in tokens. Leave empty to use the model default.")).size(11.0).color(pal.muted),
        );
    }) {
        app.toggle_section("Context window");
    };
    let collapsed_7 = app.settings.collapsed_sections.iter().any(|s| s == "Provider");
    if section(pal, ui, "Provider", collapsed_7, |ui| {
        // Only providers with an API key configured (saved profiles with a key, or
        // built-ins whose env API key is set), plus the active one so it stays visible.
        let (options, any_configured) =
            crate::ui::chat::provider_picker_options(&app.profiles, &app.settings.base_url, &app.settings.provider, |k| std::env::var(k).ok());
        let cur = app.settings.provider.clone();
        let mut next: Option<String> = None;
        egui::ComboBox::from_id_salt("sd-provider")
            .selected_text(
                RichText::new(options.iter().find(|(v, _)| *v == cur).map(|(_, l)| l.clone()).unwrap_or_else(|| {
                    if cur.trim().is_empty() {
                        t("Configure provider…")
                    } else {
                        cur.clone()
                    }
                }))
                .size(12.5)
                .color(pal.text),
            )
            // 300 px at normal size, shrinking with the section at narrow window widths.
            // (No `.height(28.0)`: that sets the popup menu's max height and clipped the list.)
            .width((ui.available_width() - 4.0).clamp(160.0, 300.0))
            .show_ui(ui, |ui| {
                if !any_configured {
                    ui.label(
                        RichText::new(t("No providers yet. Add one to use OpenAI / Anthropic endpoints with your own API key.")).size(11.5).color(pal.muted),
                    );
                    ui.separator();
                }
                for (v, l) in &options {
                    if ui.selectable_label(*v == cur, l).clicked() && *v != cur {
                        next = Some(v.clone());
                    }
                }
            });
        if let Some(v) = next {
            crate::settings::set_provider(&mut app.settings, &v);
        }
        ui.horizontal(|ui| {
            ui.label(RichText::new(t("Model")).size(12.0).color(pal.text_2));
            text_field(ui, pal, &mut app.settings.model, "", 220.0, true);
        });
        let _ = (pal.surface, Btn::Primary);
    }) {
        app.toggle_section("Provider");
    };
    let collapsed_sounds = app.settings.collapsed_sections.iter().any(|s| s == "Sounds");
    if section(pal, ui, "Sounds", collapsed_sounds, |ui| {
        sound_row(ui, pal, "sd-sound-done", "Task complete sound", &mut app.settings.sound_done, crate::sound::DEFAULT_DONE_SOUND);
        sound_row(ui, pal, "sd-sound-exit", "Early exit sound", &mut app.settings.sound_exit, crate::sound::DEFAULT_EXIT_SOUND);
    }) {
        app.toggle_section("Sounds");
    };
    // "Team view": where the shared Team board lives — its own Activity bar view (default)
    // or a Team tab inside the Agents view. Applied immediately and persisted.
    let collapsed_team = app.settings.collapsed_sections.iter().any(|s| s == "Team view");
    if section(pal, ui, "Team view", collapsed_team, |ui| {
        ui.label(RichText::new(t("Team view placement")).size(12.0).color(pal.text_2));
        ui.add_space(4.0);
        let current = crate::settings::normalize_team_view_placement(&app.settings.team_view_placement);
        let mut pick: Option<&'static str> = None;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
            for (value, label_key) in
                [(crate::settings::TEAM_PLACEMENT_ACTIVITY_BAR, "Activity bar"), (crate::settings::TEAM_PLACEMENT_AGENTS_TAB, "Agents tab")]
            {
                let active = current == value;
                let label = t(label_key);
                let resp = crate::ui::text_button(ui, pal, &label, if active { Btn::Soft } else { Btn::Ghost }, true);
                crate::ui::accessible_button(&resp, format!("{} {}{}", t("Team view placement"), label, if active { " ✓" } else { "" }));
                if resp.clicked() && !active {
                    pick = Some(value);
                }
            }
        });
        ui.add_space(4.0);
        ui.label(
            RichText::new(t("Choose where the Team board lives: its own Activity bar icon, or a Team tab inside the Agents view.")).size(11.0).color(pal.muted),
        );
        if let Some(value) = pick {
            app.set_team_placement(value);
        }
    }) {
        app.toggle_section("Team view");
    };
    let _ = app.settings.save(&app.cfg_dir);
    let _ = i18n::lang();
}

pub(crate) fn trust(app: &mut NativeApp, ui: &mut Ui) {
    let pal = app.theme.palette();
    match app.trust.clone() {
        None => {
            ui.label(RichText::new(t("Open a workspace folder first.")).size(12.0).color(pal.muted));
        }
        Some(tr) => {
            let trusted = tr.get("trusted").and_then(|v| v.as_bool()).unwrap_or(false);
            let root = tr.get("root").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let collapsed_8 = app.settings.collapsed_sections.iter().any(|s| s == "Workspace");
            if section(pal, ui, "Workspace", collapsed_8, |ui| {
                // Long root paths truncate inside the card (hover shows the full path).
                let root_show = crate::ui::truncate_width(ui.painter(), &root, FontId::monospace(11.5), (ui.available_width() - 4.0).max(40.0));
                let root_resp = ui.add(egui::Label::new(RichText::new(root_show.clone()).font(FontId::monospace(11.5)).color(pal.text)).selectable(false));
                if root_show != root {
                    root_resp.on_hover_text(&root);
                }
                ui.horizontal_wrapped(|ui| {
                    crate::ui::pill(
                        ui,
                        pal,
                        &t(if trusted { "trusted" } else { "not trusted" }),
                        if trusted { pal.success } else { pal.warning },
                        if trusted { pal.success_soft } else { pal.warning_soft },
                        pal.border,
                    );
                    if crate::ui::text_button(ui, pal, &t("Trust workspace"), Btn::Primary, !trusted).clicked() {
                        app.set_trust(true);
                    }
                    if crate::ui::text_button(ui, pal, &t("Revoke trust"), Btn::Ghost, trusted).clicked() {
                        app.set_trust(false);
                    }
                });
                if let Some(warn) = tr.get("warnings").and_then(|v| v.as_array()) {
                    for w in warn {
                        if let Some(s) = w.as_str() {
                            ui.label(RichText::new(format!("⚠ {s}")).size(11.5).color(pal.warning));
                        }
                    }
                }
            }) {
                app.toggle_section("Workspace");
            };
            let collapsed_security = app.settings.collapsed_sections.iter().any(|name| name == "Session safety");
            if section(pal, ui, "Session safety", collapsed_security, |ui| {
                ui.horizontal_wrapped(|ui| {
                    crate::ui::pill(
                        ui,
                        pal,
                        &t(if app.state.tainted { "Untrusted content in context" } else { "Context clean" }),
                        if app.state.tainted { pal.warning } else { pal.success },
                        if app.state.tainted { pal.warning_soft } else { pal.success_soft },
                        pal.border,
                    );
                    if app.state.tainted && crate::ui::text_button(ui, pal, &t("Clear taint"), Btn::Ghost, !app.state.is_busy() && !app.connecting).clicked() {
                        app.clear_taint();
                    }
                });
                if let Some(reason) = app.state.taint_reason.as_deref() {
                    ui.add(egui::Label::new(RichText::new(format!("{}: {reason}", t("Source"))).size(11.5).color(pal.muted)).wrap());
                } else {
                    ui.label(RichText::new(t("Untrusted tool output is quarantined until its source is reviewed.")).size(11.5).color(pal.muted));
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    // Reserve the measured Refresh button (+ spinner while loading) so the
                    // long localized heading truncates instead of colliding with it.
                    let spacing = ui.spacing().item_spacing.x;
                    let refresh_label = t("Refresh");
                    let mut reserve = crate::ui::button_width(ui, &refresh_label) + spacing + 4.0;
                    if app.persisted_approvals_loading {
                        reserve += 24.0 + spacing;
                    }
                    let head_text = format!("{} ({})", t("Persisted approvals"), app.persisted_approvals.len());
                    let head_max = (ui.available_width() - reserve).max(60.0);
                    let head_show = crate::ui::truncate_width(ui.painter(), &head_text, FontId::proportional(12.0), head_max);
                    ui.label(RichText::new(head_show).size(12.0).color(pal.text).strong());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if crate::ui::text_button(ui, pal, &refresh_label, Btn::Ghost, !app.persisted_approvals_loading).clicked() {
                            app.refresh_persisted_approvals();
                        }
                        if app.persisted_approvals_loading {
                            ui.spinner();
                        }
                    });
                });
                if let Some(error) = &app.persisted_approvals_error {
                    ui.add(
                        egui::Label::new(RichText::new(tv("Could not read persisted approvals: {error}", &[("error", error)])).size(11.5).color(pal.warning))
                            .wrap(),
                    );
                }
                let approvals = app.persisted_approvals.clone();
                if approvals.is_empty() {
                    ui.label(RichText::new(t("No always-allow approvals are saved for this workspace.")).size(11.5).color(pal.muted));
                } else {
                    for (position, grant) in approvals.iter().enumerate() {
                        let action = grant.get("action").and_then(|value| value.as_str()).unwrap_or("action");
                        let resource = grant.get("resource").and_then(|value| value.as_str()).unwrap_or("?");
                        let tool = grant.get("tool").and_then(|value| value.as_str()).unwrap_or("");
                        let created = grant.get("created_at").and_then(|value| value.as_str()).unwrap_or("");
                        egui::Frame::new().fill(pal.surface_2).corner_radius(CornerRadius::same(crate::ui::R_MD)).inner_margin(Margin::symmetric(10, 8)).show(
                            ui,
                            |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    let spacing = ui.spacing().item_spacing.x;
                                    let revoke_label = t("Revoke");
                                    let revoke_w = crate::ui::button_width(ui, &revoke_label);
                                    let text_max = (ui.available_width() - revoke_w - spacing - 6.0).max(60.0);
                                    ui.vertical(|ui| {
                                        ui.set_max_width(text_max);
                                        let line = format!("{action} · {}", crate::ui::truncate(resource, 72));
                                        let line_show = crate::ui::truncate_width(ui.painter(), &line, FontId::proportional(11.5), text_max);
                                        let line_resp = ui.add(egui::Label::new(RichText::new(line_show.clone()).size(11.5).color(pal.text)).selectable(false));
                                        if line_show != line {
                                            line_resp.on_hover_text(&line);
                                        }
                                        let detail = [tool, created].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" · ");
                                        if !detail.is_empty() {
                                            let detail_show = crate::ui::truncate_width(ui.painter(), &detail, FontId::proportional(11.0), text_max);
                                            ui.add(egui::Label::new(RichText::new(detail_show).size(11.0).color(pal.muted)).selectable(false));
                                        }
                                    });
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if crate::ui::text_button(ui, pal, &revoke_label, Btn::Ghost, true).clicked() {
                                            app.revoke_persisted_approval(Some(position + 1));
                                        }
                                    });
                                });
                            },
                        );
                        ui.add_space(5.0);
                    }
                    ui.horizontal(|ui| {
                        if app.approval_clear_confirm {
                            if crate::ui::text_button(ui, pal, &t("Confirm clear all"), Btn::Danger, true).clicked() {
                                app.approval_clear_confirm = false;
                                app.revoke_persisted_approval(None);
                            }
                            if crate::ui::text_button(ui, pal, &t("Cancel"), Btn::Ghost, true).clicked() {
                                app.approval_clear_confirm = false;
                            }
                        } else if crate::ui::text_button(ui, pal, &t("Clear all approvals"), Btn::Ghost, true).clicked() {
                            app.approval_clear_confirm = true;
                        }
                    });
                }
            }) {
                app.toggle_section("Session safety");
            };
            if let Some(eff) = tr.get("effective") {
                let collapsed_9 = app.settings.collapsed_sections.iter().any(|s| s == "Effective settings");
                if section(pal, ui, "Effective settings", collapsed_9, |ui| {
                    let ei = eff.as_object().cloned().unwrap_or_default();
                    // Truncate long values to the space beside the key column so rows never
                    // overflow the card.
                    let value_max = (ui.available_width() - 170.0).max(80.0);
                    egui::Grid::new("trust-grid").num_columns(2).spacing([12.0, 4.0]).show(ui, |ui| {
                        for (k, v) in ei.iter() {
                            let txt = match v {
                                Value::String(s) => s.clone(),
                                Value::Array(a) => a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", "),
                                other => other.to_string(),
                            };
                            let txt = if txt.is_empty() { "—".to_string() } else { txt };
                            ui.label(RichText::new(k).size(11.5).color(pal.muted));
                            let show = crate::ui::truncate_width(ui.painter(), &txt, FontId::monospace(11.0), value_max);
                            let vresp = ui.label(RichText::new(show.clone()).font(FontId::monospace(11.0)).color(pal.text_2));
                            if show != txt {
                                vresp.on_hover_text(&txt);
                            }
                            ui.end_row();
                        }
                    });
                }) {
                    app.toggle_section("Effective settings");
                };
            }
        }
    }
}

fn host_info_section(app: &mut NativeApp, ui: &mut Ui, title: &str) {
    let pal = app.theme.palette();
    let collapsed = app.settings.collapsed_sections.iter().any(|s| s == title);
    if section(pal, ui, title, collapsed, |ui| {
        ui.label(
            RichText::new(format!("Tea {} · native Rust UI (egui) · {} {}", env!("CARGO_PKG_VERSION"), std::env::consts::OS, std::env::consts::ARCH))
                .size(12.0)
                .color(pal.text),
        );
        let cfg_line = format!("{}: {}", t("Config dir"), app.cfg_dir.display());
        let cfg_show = crate::ui::truncate_width(ui.painter(), &cfg_line, FontId::monospace(11.0), (ui.available_width() - 4.0).max(40.0));
        let cfg_resp = ui.label(RichText::new(cfg_show.clone()).font(FontId::monospace(11.0)).color(pal.text_2));
        if cfg_show != cfg_line {
            cfg_resp.on_hover_text(&cfg_line);
        }
        let bin = tea_host::sidecar::resolve_tea_bin();
        match &bin {
            Ok(p) => {
                let line = format!("sidecar: {}", p.display());
                let show = crate::ui::truncate_width(ui.painter(), &line, FontId::monospace(11.0), (ui.available_width() - 4.0).max(40.0));
                let resp = ui.label(RichText::new(show.clone()).font(FontId::monospace(11.0)).color(pal.text_2));
                if show != line {
                    resp.on_hover_text(&line);
                }
            }
            Err(e) => {
                let line = format!("sidecar: {e}");
                let show = crate::ui::truncate_width(ui.painter(), &line, FontId::proportional(11.0), (ui.available_width() - 4.0).max(40.0));
                let resp = ui.label(RichText::new(show.clone()).size(11.0).color(pal.danger));
                if show != line {
                    resp.on_hover_text(&line);
                }
            }
        };
    }) {
        app.toggle_section(title);
    };
}

fn session_balance_sections(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let collapsed_11 = app.settings.collapsed_sections.iter().any(|s| s == "Session");
    if section(pal, ui, "Session", collapsed_11, |ui| {
        let st = &app.state;
        ui.label(RichText::new(format!("{}: {:?}", t("Connection"), st.connection)).size(12.0).color(pal.text));
        if let Some(sid) = &st.session_id {
            let line = format!("session: {sid}");
            let show = crate::ui::truncate_width(ui.painter(), &line, FontId::monospace(11.0), (ui.available_width() - 4.0).max(40.0));
            let resp = ui.label(RichText::new(show.clone()).font(FontId::monospace(11.0)).color(pal.text_2));
            if show != line {
                resp.on_hover_text(&line);
            }
        }
        if !st.provider_name.is_empty() || !st.model_name.is_empty() {
            ui.add(egui::Label::new(RichText::new(format!("{} · {}", st.provider_name, st.model_name)).size(12.0).color(pal.text_2)).wrap());
        }
        if !st.is_busy() && st.connection == crate::state::Connection::Connected {
            if crate::ui::text_button(ui, pal, &t("Stop session"), Btn::Danger, true).clicked() {
                app.stop_session();
                ctx.request_repaint();
            }
        } else if st.is_busy() {
            ui.label(RichText::new(t("Tea is working")).size(11.5).color(pal.muted));
        } else {
            ui.label(RichText::new(t("No session running.")).size(11.5).color(pal.muted));
        }
    }) {
        app.toggle_section("Session");
    };
    let collapsed_12 = app.settings.collapsed_sections.iter().any(|s| s == "Balance");
    if section(pal, ui, "Balance", collapsed_12, |ui| {
        ui.horizontal(|ui| {
            if crate::ui::text_button(ui, pal, &t("Refresh"), Btn::Ghost, !app.balance_loading).clicked() {
                app.refresh_balance(ctx);
            }
            if app.balance_loading {
                ui.spinner();
            }
        });
        if let Some(b) = &app.balance {
            let supported = b.get("supported").and_then(|v| v.as_bool()).unwrap_or(true);
            if let Some(err) = b.get("error").and_then(|v| v.as_str()) {
                if !err.is_empty() {
                    ui.label(RichText::new(err).size(11.5).color(pal.warning));
                }
            }
            if supported {
                let text = serde_json::to_string(b).unwrap_or_default();
                ui.label(RichText::new(crate::ui::truncate(&text, 220)).font(FontId::monospace(10.5)).color(pal.text_2));
            }
        } else {
            ui.label(RichText::new(t("Balance not loaded yet.")).size(11.5).color(pal.muted));
        }
    }) {
        app.toggle_section("Balance");
    };
}

/// "Host, balance & session" dialog (Help menu): host info + live session + provider balance.
pub(crate) fn about(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    host_info_section(app, ui, "Host");
    session_balance_sections(app, ui, ctx);
}

/// Settings → Data → Usage & runtime: provider balance/usage plus the live session.
fn usage_runtime(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    session_balance_sections(app, ui, ctx);
}

/// Settings → Tea → About Tea: version, `~/.tea` config directory and sidecar binary.
fn about_page(app: &mut NativeApp, ui: &mut Ui, _ctx: &egui::Context) {
    host_info_section(app, ui, "About Tea");
}

/// Pill-shaped toggle switch used by the Agent Trace capture setting.
fn trace_toggle_switch(ui: &mut Ui, pal: &Palette, on: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(38.0, 22.0), Sense::click());
    crate::ui::accessible_button(&resp, t(if on { "Enabled" } else { "Disabled" }));
    let hovered = resp.hovered() || resp.is_pointer_button_down_on();
    let track = if on {
        if hovered {
            crate::ui::mix(pal.primary, Color32::BLACK, 0.12)
        } else {
            pal.primary
        }
    } else if hovered {
        pal.border_strong
    } else {
        pal.surface_3
    };
    ui.painter().rect_filled(rect, CornerRadius::same(255), track);
    ui.painter().rect_stroke(rect, CornerRadius::same(255), Stroke::new(1.0_f32, if on { track } else { pal.border }), egui::StrokeKind::Inside);
    let knob_r = 8.0_f32;
    let cx = if on { rect.right() - 3.0 - knob_r } else { rect.left() + 3.0 + knob_r };
    ui.painter().circle_filled(pos2(cx, rect.center().y), knob_r, Color32::WHITE);
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

/// Settings → Data → Agent Trace: local capture proxy toggle/status and the entry button
/// that opens the independent Agent Trace viewer window.
fn agent_trace_page(app: &mut NativeApp, ui: &mut Ui, _ctx: &egui::Context) {
    let pal = app.theme.palette();
    app.trace_open_button_rect = None;
    app.trace_capture_toggle_rect = None;
    let collapsed = app.settings.collapsed_sections.iter().any(|s| s == "Capture proxy");
    if section(pal, ui, "Capture proxy", collapsed, |ui| {
        let mut enabled = app.settings.agent_trace_capture;
        ui.horizontal_wrapped(|ui| {
            ui.add(egui::Label::new(RichText::new(t("Capture proxy")).size(12.5).color(pal.text).strong()).selectable(false));
            let resp = trace_toggle_switch(ui, pal, enabled);
            app.trace_capture_toggle_rect = Some(resp.rect);
            if resp.clicked() {
                enabled = !enabled;
                app.set_agent_trace_capture(enabled);
            }
            let (state_label, state_color) = if enabled { (t("Enabled"), pal.success) } else { (t("Disabled"), pal.muted) };
            ui.add(egui::Label::new(RichText::new(state_label).size(11.5).color(state_color)).selectable(false));
        });
        ui.add_space(4.0);
        ui.add(
            egui::Label::new(
                RichText::new(t(
                    "While enabled, Claude Code and Codex launched by Tea send their model traffic through a local capture proxy, and each captured exchange appears in the Agent Trace window.",
                ))
                .size(11.5)
                .color(pal.muted),
            )
            .wrap(),
        );
        ui.add_space(8.0);
        let status = app.trace_capture.status();
        if let Some(error) = &status.error {
            ui.add(egui::Label::new(RichText::new(tv("Capture proxy error: {error}", &[("error", error)])).size(11.5).color(pal.danger)).wrap());
        } else if status.running {
            ui.horizontal_wrapped(|ui| {
                crate::ui::pill(ui, pal, &t("Running"), pal.success, pal.success_soft, pal.border);
                let addr = status.addr.map(|addr| addr.to_string()).unwrap_or_else(|| "127.0.0.1".to_string());
                ui.add(egui::Label::new(RichText::new(tv("Running on {addr}", &[("addr", &addr)])).size(11.5).color(pal.text)).selectable(true).wrap());
            });
            if let Some(url) = &status.claude_url {
                ui.add(egui::Label::new(RichText::new(tv("Claude Code route: {url}", &[("url", url)])).size(11.5).color(pal.text_2)).selectable(true).wrap());
            }
            if let Some(url) = &status.codex_url {
                ui.add(egui::Label::new(RichText::new(tv("Codex route: {url}", &[("url", url)])).size(11.5).color(pal.text_2)).selectable(true).wrap());
            }
        } else {
            ui.horizontal_wrapped(|ui| {
                crate::ui::pill(ui, pal, &t("Stopped"), pal.muted, pal.surface_3, pal.border);
                ui.add(egui::Label::new(RichText::new(t("Capture proxy is stopped.")).size(11.5).color(pal.text_2)).selectable(false));
            });
        }
        let dir = status.capture_dir.display().to_string();
        ui.add(egui::Label::new(RichText::new(tv("Capture files: {dir}", &[("dir", &dir)])).size(11.0).color(pal.muted)).wrap());
        ui.add_space(8.0);
        ui.add(
            egui::Label::new(
                RichText::new(t(
                    "Trace data is read-only: Tea sessions, Claude Code transcripts, Codex rollouts and captured proxy records are shown exactly as recorded.",
                ))
                .size(11.0)
                .color(pal.muted),
            )
            .wrap(),
        );
        ui.add_space(8.0);
        let open_label = t("Open Agent Trace window");
        let open_resp = crate::ui::text_button(ui, pal, &open_label, Btn::Primary, true);
        app.trace_open_button_rect = Some(open_resp.rect);
        if open_resp.clicked() {
            app.open_trace_window();
        }
    }) {
        app.toggle_section("Capture proxy");
    }
}

#[cfg(test)]
mod quick_setup_tests {
    use super::*;

    fn profile(id: &str, name: &str, kind: &str, base_url: &str, has_key: bool) -> ProfileView {
        ProfileView {
            id: id.into(),
            name: name.into(),
            note: String::new(),
            website: String::new(),
            kind: kind.into(),
            base_url: base_url.into(),
            auth: if kind == "anthropic" { "x-api-key".into() } else { "bearer".into() },
            model: String::new(),
            models: Vec::new(),
            has_key,
            key_hint: if has_key { "sk-…1234".into() } else { String::new() },
        }
    }

    #[test]
    fn presets_are_well_formed_and_unique() {
        let mut ids: Vec<&str> = Vec::new();
        for preset in PROVIDER_PRESETS {
            assert!(!preset.id.is_empty() && !preset.name.is_empty(), "preset needs an id and a name");
            assert!(!ids.contains(&preset.id), "duplicate preset id {}", preset.id);
            ids.push(preset.id);
            assert!(tea_host::providers::normalize_kind(preset.kind).is_ok(), "{} has an invalid kind", preset.id);
            assert!(tea_host::providers::validate_base_url(preset.base_url).is_ok(), "{} has an invalid base URL", preset.id);
            assert_eq!(tea_host::providers::normalize_auth(preset.kind, preset.auth), preset.auth, "{} auth is normalized", preset.id);
            assert!(!preset.default_model.is_empty(), "{} needs a default model", preset.id);
            assert!(preset.models.contains(&preset.default_model), "{} default model is offered in the picker", preset.id);
        }
    }

    #[test]
    fn preset_matching_uses_normalized_kind_and_url() {
        let deepseek = PROVIDER_PRESETS.iter().find(|p| p.id == "deepseek").unwrap();
        let anthropic = PROVIDER_PRESETS.iter().find(|p| p.id == "anthropic").unwrap();
        let profiles = vec![
            profile("prv_a", "Claude", "anthropic", "https://api.anthropic.com/", true),
            profile("prv_b", "DeepSeek", "openai", "https://api.deepseek.com/", true),
            profile("prv_c", "DeepSeek relay", "anthropic", "https://api.deepseek.com", false),
        ];
        assert_eq!(preset_matching_profile(deepseek, &profiles).map(|p| p.id.as_str()), Some("prv_b"), "kind + URL, trailing slash ignored");
        assert_eq!(preset_matching_profile(anthropic, &profiles).map(|p| p.id.as_str()), Some("prv_a"));
        let openai = PROVIDER_PRESETS.iter().find(|p| p.id == "openai").unwrap();
        assert!(preset_matching_profile(openai, &profiles).is_none(), "no OpenAI profile saved yet");
        assert!(preset_matching_profile(deepseek, &[]).is_none());
    }

    #[test]
    fn preset_payload_creates_profile_and_updates_matching_one() {
        let deepseek = PROVIDER_PRESETS.iter().find(|p| p.id == "deepseek").unwrap();
        let created = preset_profile_payload(deepseek, "  sk-test-12345678  ", None);
        assert_eq!(created["id"], "");
        assert_eq!(created["name"], "DeepSeek");
        assert_eq!(created["note"], "");
        assert_eq!(created["website"], "");
        assert_eq!(created["kind"], "openai");
        assert_eq!(created["base_url"], "https://api.deepseek.com");
        assert_eq!(created["auth"], "bearer");
        assert_eq!(created["api_key"], "sk-test-12345678", "key is trimmed");
        assert_eq!(created["model"], "deepseek-flash");
        assert_eq!(created["models"], json!(["deepseek-flash", "deepseek-v4-pro"]));

        let existing = profile("prv_1", "My DeepSeek", "openai", "https://api.deepseek.com/", true);
        let updated = preset_profile_payload(deepseek, "", Some(&existing));
        assert_eq!(updated["id"], "prv_1", "reuses the matching profile id");
        assert_eq!(updated["name"], "My DeepSeek", "keeps the user's profile name");
        assert_eq!(updated["api_key"], "", "blank key keeps the stored key inside providers::upsert");
        assert_eq!(updated["model"], "deepseek-flash", "missing default model falls back to the preset");
        assert_eq!(updated["models"], json!(["deepseek-flash", "deepseek-v4-pro"]), "missing model list falls back to the preset");

        let new_key = preset_profile_payload(deepseek, "sk-new-key-0000", Some(&existing));
        assert_eq!(new_key["api_key"], "sk-new-key-0000");
        assert_eq!(new_key["id"], "prv_1");
    }
}

#[cfg(test)]
mod window_tests {
    use super::*;
    use eframe::egui::{pos2, vec2, Rect};

    #[test]
    fn settings_window_opens_near_main_and_clamps_to_primary_monitor() {
        let main = Rect::from_min_size(pos2(100.0, 50.0), vec2(1280.0, 860.0));
        let p = initial_window_pos(main, Some(vec2(1920.0, 1080.0)));
        assert_eq!(p, pos2(main.center().x - WINDOW_W / 2.0, main.center().y - WINDOW_H / 2.0).round());
        // Main window near the bottom edge of the primary monitor: the new window is
        // clamped so it opens fully on-screen.
        let edge = Rect::from_min_size(pos2(1000.0, 500.0), vec2(800.0, 560.0));
        let p = initial_window_pos(edge, Some(vec2(1920.0, 1080.0)));
        assert!(p.x >= 0.0 && p.x + WINDOW_W <= 1920.0 && p.y >= 0.0 && p.y + WINDOW_H <= 1080.0, "clamped into the monitor: {p:?}");
        assert_eq!(p, pos2(930.0, 420.0), "bottom edge clamped to monitor height - window height");
        // Secondary monitor (negative / beyond-primary origin): centre on the main window
        // without clamping to the primary monitor's coordinates.
        let secondary = Rect::from_min_size(pos2(-1600.0, 80.0), vec2(1280.0, 860.0));
        let p = initial_window_pos(secondary, Some(vec2(1920.0, 1080.0)));
        assert_eq!(p, pos2(secondary.center().x - WINDOW_W / 2.0, secondary.center().y - WINDOW_H / 2.0).round());
    }

    #[test]
    fn settings_window_builder_is_independent_fixed_size_window() {
        let b = viewport_builder("Tea — Settings".into(), Some(pos2(42.0, 24.0)));
        assert_eq!(b.title.as_deref(), Some("Tea — Settings"));
        assert_eq!(b.inner_size, Some(vec2(WINDOW_W, WINDOW_H)));
        assert_eq!(b.min_inner_size, Some(vec2(WINDOW_W, WINDOW_H)), "fixed size: min == inner");
        assert_eq!(b.max_inner_size, Some(vec2(WINDOW_W, WINDOW_H)), "fixed size: max == inner");
        assert_eq!(b.resizable, Some(false), "the settings window cannot be resized by dragging its edges");
        assert_eq!(b.maximized, Some(false), "fixed-size window never opens maximized");
        assert_eq!(b.maximize_button, Some(false), "no native maximize button");
        assert_eq!(b.window_level, None, "never always-on-top: the OS window manager orders main and settings");
        assert_eq!(b.position, Some(pos2(42.0, 24.0)));
        #[cfg(target_os = "macos")]
        assert_eq!(b.decorations, Some(true), "macOS keeps its native title bar + traffic lights");
        #[cfg(not(target_os = "macos"))]
        assert_eq!(b.decorations, Some(false), "Windows/Linux use Tea's custom borderless chrome");
        // Without a known main-window rect no position is forced (the OS places the window).
        let b = viewport_builder("Tea — Settings".into(), None);
        assert_eq!(b.position, None);
    }
}

#[cfg(test)]
mod step_timeout_tests {
    use super::*;

    #[test]
    fn stops_are_the_documented_presets() {
        assert_eq!(step_timeout_stops(), &[0, 30, 60, 120, 300, 600, 1800, 3600]);
    }

    #[test]
    fn fraction_and_value_round_trip_for_every_second() {
        for secs in 0..=STEP_TIMEOUT_MAX {
            let f = step_timeout_fraction_for_value(secs);
            assert!((0.0..=1.0).contains(&f), "fraction in range for {secs}: {f}");
            assert_eq!(step_timeout_value_at_fraction(f), secs, "round trip at {secs}s (fraction {f})");
        }
    }

    #[test]
    fn presets_sit_at_equal_tick_centers() {
        let stops = step_timeout_stops();
        let segs = (stops.len() - 1) as f32;
        for (i, &stop) in stops.iter().enumerate() {
            let tick = i as f32 / segs;
            assert!((step_timeout_fraction_for_value(stop) - tick).abs() < 1e-6, "stop {stop} at tick {i}");
            assert_eq!(step_timeout_value_at_fraction(tick), stop, "tick {i} reads back {stop}");
        }
        // Equal-width segments: each segment spans exactly 1/7 of the track.
        assert!((step_timeout_fraction_for_value(45) - 1.5 / 7.0).abs() < 1e-6, "45 s lies midway between 30 s and 1 min");
        assert!((step_timeout_fraction_for_value(900) - 5.25 / 7.0).abs() < 1e-6, "900 s lies a quarter into the 10 min -> 30 min segment");
    }

    #[test]
    fn piecewise_mapping_is_monotonic_and_clamps_endpoints() {
        let mut prev = 0.0_f32;
        for secs in 0..=STEP_TIMEOUT_MAX {
            let f = step_timeout_fraction_for_value(secs);
            assert!(f >= prev, "monotonic at {secs}s");
            prev = f;
        }
        assert_eq!(step_timeout_fraction_for_value(0), 0.0);
        assert_eq!(step_timeout_fraction_for_value(3600), 1.0);
        assert_eq!(step_timeout_fraction_for_value(99_999), 1.0, "out of range clamps to the end");
        assert_eq!(step_timeout_value_at_fraction(-1.0), 0, "left of the track clamps to 0");
        assert_eq!(step_timeout_value_at_fraction(2.0), 3600, "right of the track clamps to 3600");
        assert_eq!(step_timeout_value_at_fraction(f32::NAN), 0);
        assert_eq!(step_timeout_value_at_fraction(0.0), 0);
        assert_eq!(step_timeout_value_at_fraction(1.0), 3600);
    }

    #[test]
    fn pointer_x_maps_through_track_geometry() {
        // Track spans 100..=800 px; endpoints and centre land where expected.
        assert_eq!(step_timeout_value_at_x(100.0, 100.0, 800.0), 0);
        assert_eq!(step_timeout_value_at_x(800.0, 100.0, 800.0), 3600);
        assert_eq!(step_timeout_value_at_x(50.0, 100.0, 800.0), 0, "pointer past the left end clamps");
        assert_eq!(step_timeout_value_at_x(900.0, 100.0, 800.0), 3600, "pointer past the right end clamps");
        // Tick 3 (2m) sits at 3/7 across the 700 px track.
        assert_eq!(step_timeout_value_at_x(100.0 + 700.0 * 3.0 / 7.0, 100.0, 800.0), 120);
        // Degenerate track never panics or overflows.
        assert_eq!(step_timeout_value_at_x(50.0, 100.0, 100.0), 0);
    }

    #[test]
    fn labels_format_presets_and_arbitrary_values() {
        assert_eq!(format_step_timeout_label(0), "No limit");
        assert_eq!(format_step_timeout_label(30), "30s");
        assert_eq!(format_step_timeout_label(45), "45s");
        assert_eq!(format_step_timeout_label(60), "1m");
        assert_eq!(format_step_timeout_label(90), "1m 30s");
        assert_eq!(format_step_timeout_label(120), "2m");
        assert_eq!(format_step_timeout_label(125), "2m 5s");
        assert_eq!(format_step_timeout_label(300), "5m");
        assert_eq!(format_step_timeout_label(600), "10m");
        assert_eq!(format_step_timeout_label(900), "15m");
        assert_eq!(format_step_timeout_label(1800), "30m");
        assert_eq!(format_step_timeout_label(3600), "1h");
        assert_eq!(format_step_timeout_label(99_999), "1h", "out of range clamps before formatting");
    }

    #[test]
    fn input_parser_accepts_digits_only_and_clamps() {
        assert_eq!(parse_step_timeout_input("0"), Some(0));
        assert_eq!(parse_step_timeout_input("120"), Some(120));
        assert_eq!(parse_step_timeout_input(" 45 "), Some(45), "surrounding whitespace is trimmed");
        assert_eq!(parse_step_timeout_input("3600"), Some(3600));
        assert_eq!(parse_step_timeout_input("3601"), Some(3600), "above the cap clamps to 3600");
        assert_eq!(parse_step_timeout_input("99999999999999999999"), Some(3600), "huge input saturates and clamps");
        assert_eq!(parse_step_timeout_input(""), None, "empty restores the current value");
        assert_eq!(parse_step_timeout_input("   "), None);
        assert_eq!(parse_step_timeout_input("abc"), None);
        assert_eq!(parse_step_timeout_input("12s"), None);
        assert_eq!(parse_step_timeout_input("-5"), None);
        assert_eq!(parse_step_timeout_input("1.5"), None);
        assert_eq!(parse_step_timeout_input("１２０"), None, "full-width digits are rejected");
    }
}
