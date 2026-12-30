//! Catalog pages with brand icons:
//! - Settings → Agents: all 50+ coding agents Tea knows how to integrate, detected on
//!   this machine (CLI on PATH / config directory present), with ACP badges.
//! - Settings → Models & API → Provider library: 50+ model providers (official APIs,
//!   coding plans, relays, aggregators, local servers); clicking one opens the provider
//!   editor pre-filled with its endpoint and default model.

use std::sync::Arc;

use eframe::egui::{self, pos2, vec2, Align2, Color32, CornerRadius, FontId, Rect, Sense, Stroke, Ui};
use tea_agents::catalog::{agent_icon_png, AgentCatalogEntry, AGENT_CATALOG};
use tea_agents::cli::find_on_path;
use tea_agents::paths::home_dir;
use tea_agents::provider_catalog::{provider_icon_png, ProviderCatalogEntry, PROVIDER_CATALOG};

use crate::agents::{brand_texture, paint_brand_tile};
use crate::app::{NativeApp, ProfileDraft};
use crate::i18n::t;

enum Detected {
    Binary(String),
    Config(String),
    Missing,
}

fn detect_agent(entry: &AgentCatalogEntry) -> Detected {
    for bin in entry.binaries {
        if let Some(path) = find_on_path(bin) {
            return Detected::Binary(path.to_string_lossy().to_string());
        }
    }
    if let Some(home) = home_dir() {
        for rel in entry.dirs.iter().chain(entry.config_paths.iter()) {
            let p = home.join(rel);
            if p.exists() {
                return Detected::Config(p.to_string_lossy().to_string());
            }
        }
    }
    Detected::Missing
}

/// Cached result of detecting every catalog agent on this machine. The full detection
/// probes every PATH directory (× binary suffixes) for ~51 agents, so it must not run on
/// every repaint: it is computed on entering Settings → Agents and recomputed only after
/// the Refresh button, when the page/settings sheet is re-entered, or when the PATH/home
/// environment it was computed from changes.
struct AgentDetectionCache {
    env_fp: u64,
    detected: Vec<Detected>,
}

fn detection_cache_id() -> egui::Id {
    egui::Id::new("tea-agent-detection-cache")
}

/// Fingerprint of the inputs detection depends on (PATH and home directory). Changes when
/// a test or the process environment alters PATH/HOME.
fn detection_env_fp() -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    use std::hash::{Hash, Hasher};
    if let Some(path) = std::env::var_os("PATH") {
        path.hash(&mut h);
    }
    if let Some(home) = home_dir() {
        home.hash(&mut h);
    }
    h.finish()
}

/// Drop the cached agent detection so the next Settings → Agents frame re-runs the probes
/// (called from the settings Refresh button and when leaving/closing the page).
pub(crate) fn invalidate_agent_detection(ctx: &egui::Context) {
    ctx.data_mut(|d| d.remove::<Arc<AgentDetectionCache>>(detection_cache_id()));
}

fn cached_detection(ctx: &egui::Context) -> Arc<AgentDetectionCache> {
    let env_fp = detection_env_fp();
    if let Some(hit) = ctx.data(|d| d.get_temp::<Arc<AgentDetectionCache>>(detection_cache_id())) {
        if hit.env_fp == env_fp {
            return hit;
        }
    }
    let detected: Vec<Detected> = AGENT_CATALOG.iter().map(detect_agent).collect();
    let fresh = Arc::new(AgentDetectionCache { env_fp, detected });
    ctx.data_mut(|d| d.insert_temp(detection_cache_id(), fresh.clone()));
    fresh
}

fn config_hint(entry: &AgentCatalogEntry) -> String {
    let home = home_dir().map(|h| h.to_string_lossy().to_string()).unwrap_or_else(|| "~".into());
    let first = entry.config_paths.first().copied().or_else(|| entry.dirs.first().copied());
    match first {
        Some(rel) => format!("{home}/{rel}"),
        None => String::new(),
    }
}

fn agent_matches(entry: &AgentCatalogEntry, query: &str) -> bool {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return true;
    }
    entry.id.to_ascii_lowercase().contains(&q)
        || entry.name.to_ascii_lowercase().contains(&q)
        || entry.vendor.to_ascii_lowercase().contains(&q)
        || entry.binaries.iter().any(|b| b.to_ascii_lowercase().contains(&q))
        || entry.notes.to_ascii_lowercase().contains(&q)
}

/// Width of a small badge drawn by `paint_badge`.
fn badge_w(ui: &Ui, label: &str) -> f32 {
    ui.painter().layout_no_wrap(label.to_string(), FontId::proportional(10.2), Color32::WHITE).size().x + 12.0
}

fn paint_badge(ui: &Ui, right_x: f32, cy: f32, label: &str, fg: Color32, bg: Color32, border: Color32) -> f32 {
    let w = badge_w(ui, label);
    let rect = Rect::from_min_size(pos2(right_x - w, cy - 9.0), vec2(w, 18.0));
    ui.painter().rect_filled(rect, CornerRadius::same(9), bg);
    ui.painter().rect_stroke(rect, CornerRadius::same(9), Stroke::new(1.0_f32, border), egui::StrokeKind::Inside);
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, label, FontId::proportional(10.2), fg);
    w
}

/// Settings → Agents: supported-agent catalog with icons + local detection.
pub fn agents_page(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let search_id = egui::Id::new("agent-catalog-search");
    let mut query: String = ctx.data(|d| d.get_temp::<String>(search_id)).unwrap_or_default();

    // Pre-compute detection + textures before borrowing UI closures. Detection is cached
    // across frames (and invalidated on Refresh / page re-entry / PATH change).
    let detected_cache = cached_detection(ctx);
    let detected = &detected_cache.detected;
    let installed_n = detected.iter().filter(|d| !matches!(d, Detected::Missing)).count();
    let acp_n = AGENT_CATALOG.iter().filter(|e| e.supports_acp).count();
    let mut textures: Vec<Option<egui::TextureHandle>> = Vec::with_capacity(AGENT_CATALOG.len());
    for e in AGENT_CATALOG {
        let key = format!("agentcat:{}", e.icon);
        textures.push(brand_texture(ctx, &mut app.agents.icon_textures, &key, agent_icon_png(e.icon)));
    }

    ui.horizontal_wrapped(|ui| {
        crate::ui::pill(ui, pal, &format!("{} {}", AGENT_CATALOG.len(), t("supported agents")), pal.primary_ink, pal.primary_soft, pal.primary_soft_2);
        crate::ui::pill(ui, pal, &format!("{} ACP", acp_n), pal.success, pal.success_soft, pal.border);
        crate::ui::pill(ui, pal, &format!("{} {}", installed_n, t("detected on this machine")), pal.text_2, pal.surface_2, pal.border);
    });
    ui.add_space(4.0);
    ui.add(
        egui::Label::new(
            egui::RichText::new(t("Claude Code and Codex sessions can be taken over and steered in the Agents view. ACP-ready agents are listed with their protocol; the rest expose config paths for setup."))
                .size(11.5)
                .color(pal.muted),
        )
        .wrap(),
    );
    ui.add_space(8.0);
    let search = egui::TextEdit::singleline(&mut query)
        .id(egui::Id::new("agent-catalog-search-input"))
        .hint_text(egui::RichText::new(t("Search agents…")).size(12.0).color(pal.placeholder))
        .font(FontId::proportional(12.0))
        .text_color(pal.text)
        .desired_width(280.0)
        .margin(egui::Margin::symmetric(8, 5))
        .min_size(vec2(0.0, 28.0))
        .vertical_align(egui::Align::Center);
    ui.add(search);
    if ctx.data(|d| d.get_temp::<String>(search_id)).as_deref() != Some(query.as_str()) {
        ctx.data_mut(|d| d.insert_temp(search_id, query.clone()));
    }
    ui.add_space(8.0);

    let rows: Vec<usize> = AGENT_CATALOG.iter().enumerate().filter(|(_, e)| agent_matches(e, &query)).map(|(i, _)| i).collect();
    if rows.is_empty() {
        ui.add(egui::Label::new(egui::RichText::new(t("No matching agents")).size(12.0).color(pal.muted)).wrap());
        return;
    }
    for i in rows {
        let entry = &AGENT_CATALOG[i];
        let det = &detected[i];
        let tex = textures[i].as_ref();
        let w = ui.available_width();
        let (rect, resp) = ui.allocate_exact_size(vec2(w, 58.0), Sense::click());
        let hovered = resp.hovered();
        ui.painter().rect_filled(rect, CornerRadius::same(crate::ui::R_MD), if hovered { pal.surface_2 } else { pal.surface });
        ui.painter().rect_stroke(rect, CornerRadius::same(crate::ui::R_MD), Stroke::new(1.0_f32, pal.border), egui::StrokeKind::Inside);
        let tile = Rect::from_min_size(pos2(rect.left() + 8.0, rect.center().y - 17.0), vec2(34.0, 34.0));
        paint_brand_tile(ui, tile, pal, tex, entry.name);
        let cy = rect.center().y;
        // Right side badges: detection + ACP.
        let mut right = rect.right() - 8.0;
        let (det_label, det_fg, det_bg, det_border) = match det {
            Detected::Binary(_) => (t("Installed"), pal.success, pal.success_soft, pal.border),
            Detected::Config(_) => (t("Config found"), pal.primary_ink, pal.primary_soft, pal.primary_soft_2),
            Detected::Missing => (t("Not installed"), pal.muted, pal.surface_2, pal.border),
        };
        right -= paint_badge(ui, right, cy, &det_label, det_fg, det_bg, det_border);
        right -= 5.0;
        if entry.supports_acp {
            right -= paint_badge(ui, right, cy, "ACP", pal.primary_ink, pal.primary_soft_2, pal.primary);
            right -= 5.0;
        }
        let text_left = tile.right() + 10.0;
        let max_w = (right - text_left - 8.0).max(60.0);
        let name = crate::ui::truncate_width(ui.painter(), entry.name, FontId::proportional(12.8), max_w);
        ui.painter().text(pos2(text_left, rect.top() + 18.0), Align2::LEFT_CENTER, name, FontId::proportional(12.8), pal.text);
        let mut meta = format!("{} · {}", entry.vendor, entry.website);
        if entry.supports_acp && !entry.acp_args.is_empty() {
            meta.push_str(&format!(" · {}", entry.binaries.first().copied().unwrap_or(entry.id)));
            meta.push(' ');
            meta.push_str(&entry.acp_args.join(" "));
        }
        let meta = crate::ui::truncate_width(ui.painter(), &meta, FontId::proportional(10.8), max_w);
        ui.painter().text(pos2(text_left, rect.top() + 35.0), Align2::LEFT_CENTER, meta, FontId::proportional(10.8), pal.muted);
        let hint = config_hint(entry);
        let hint_line = if hint.is_empty() {
            format!("{} · {}", entry.category, crate::ui::truncate_width(ui.painter(), entry.notes, FontId::proportional(10.5), max_w))
        } else {
            crate::ui::truncate_width(ui.painter(), &format!("{}: {hint}", t("Config path")), FontId::proportional(10.5), max_w)
        };
        ui.painter().text(pos2(text_left, rect.top() + 50.0), Align2::LEFT_CENTER, hint_line, FontId::proportional(10.5), pal.text_2);
        let tooltip = match det {
            Detected::Binary(p) => format!("{}\n{}\n{}", entry.name, p, entry.notes),
            Detected::Config(p) => format!("{}\n{}\n{}", entry.name, p, entry.notes),
            Detected::Missing => format!("{}\n{}", entry.name, entry.notes),
        };
        let _ = resp.on_hover_text(tooltip);
        ui.add_space(4.0);
    }
}

fn provider_matches(entry: &ProviderCatalogEntry, query: &str) -> bool {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return true;
    }
    entry.id.to_ascii_lowercase().contains(&q)
        || entry.name.to_ascii_lowercase().contains(&q)
        || entry.vendor.to_ascii_lowercase().contains(&q)
        || entry.website.to_ascii_lowercase().contains(&q)
        || entry.note.to_ascii_lowercase().contains(&q)
}

fn draft_for_provider(entry: &ProviderCatalogEntry) -> ProfileDraft {
    let anthropic = entry.kind == "anthropic";
    let base_url = if anthropic {
        if entry.anthropic_base_url.trim().is_empty() {
            entry.base_url
        } else {
            entry.anthropic_base_url
        }
    } else if entry.base_url.trim().is_empty() {
        entry.anthropic_base_url
    } else {
        entry.base_url
    };
    let auth = if anthropic {
        if entry.auth == "bearer" {
            "bearer"
        } else {
            "x-api-key"
        }
    } else {
        "bearer"
    };
    let models: Vec<String> = if entry.default_model.trim().is_empty() { Vec::new() } else { vec![entry.default_model.to_string()] };
    ProfileDraft {
        editing_id: None,
        name: entry.name.to_string(),
        note: entry.note.to_string(),
        website: entry.website.to_string(),
        kind: if anthropic { "anthropic".into() } else { "openai".into() },
        base_url: base_url.to_string(),
        auth: auth.to_string(),
        model: entry.default_model.to_string(),
        models: models.clone(),
        picked: models,
        ..Default::default()
    }
}

fn group_label(group: &str) -> String {
    match group {
        "official" => t("Official API"),
        "coding-plan" => t("Coding plan"),
        "relay" => t("Relay"),
        "aggregator" => t("Aggregator"),
        "local" => t("Local"),
        other => other.to_string(),
    }
}

/// Settings → Models & API: provider library card with brand icons. Clicking a row
/// opens the existing provider editor pre-filled for that provider.
pub fn provider_library_section(app: &mut NativeApp, ui: &mut Ui, ctx: &egui::Context) {
    let pal = app.theme.palette();
    let search_id = egui::Id::new("provider-library-search");
    let mut query: String = ctx.data(|d| d.get_temp::<String>(search_id)).unwrap_or_default();
    let collapsed = app.settings.collapsed_sections.iter().any(|s| s == "Provider library");

    let mut textures: Vec<Option<egui::TextureHandle>> = Vec::with_capacity(PROVIDER_CATALOG.len());
    for e in PROVIDER_CATALOG {
        let key = format!("providercat:{}", e.icon);
        textures.push(brand_texture(ctx, &mut app.agents.icon_textures, &key, provider_icon_png(e.icon)));
    }
    let mut chosen: Option<&'static ProviderCatalogEntry> = None;
    let toggled = crate::ui::settings::section(pal, ui, "Provider library", collapsed, |ui| {
        ui.add(
            egui::Label::new(
                egui::RichText::new(format!(
                    "{} · {}",
                    t("Add provider from the library"),
                    t("Click a provider to prefill the endpoint, protocol and default model in the editor.")
                ))
                .size(11.5)
                .color(pal.muted),
            )
            .wrap(),
        );
        ui.add_space(6.0);
        let search = egui::TextEdit::singleline(&mut query)
            .id(egui::Id::new("provider-library-search-input"))
            .hint_text(egui::RichText::new(t("Search providers…")).size(12.0).color(pal.placeholder))
            .font(FontId::proportional(12.0))
            .text_color(pal.text)
            .desired_width(280.0)
            .margin(egui::Margin::symmetric(8, 5))
            .min_size(vec2(0.0, 28.0))
            .vertical_align(egui::Align::Center);
        ui.add(search);
        ui.add_space(6.0);
        let rows: Vec<usize> = PROVIDER_CATALOG.iter().enumerate().filter(|(_, e)| provider_matches(e, &query)).map(|(i, _)| i).collect();
        if rows.is_empty() {
            ui.label(egui::RichText::new(t("No matching providers")).size(12.0).color(pal.muted));
            return;
        }
        for i in rows {
            let entry = &PROVIDER_CATALOG[i];
            let tex = textures[i].as_ref();
            let w = ui.available_width();
            let (rect, resp) = ui.allocate_exact_size(vec2(w, 54.0), Sense::click());
            let hovered = resp.hovered();
            ui.painter().rect_filled(rect, CornerRadius::same(crate::ui::R_MD), if hovered { pal.surface_3 } else { pal.surface_2 });
            ui.painter().rect_stroke(
                rect,
                CornerRadius::same(crate::ui::R_MD),
                Stroke::new(1.0_f32, if hovered { pal.primary } else { pal.border }),
                egui::StrokeKind::Inside,
            );
            let tile = Rect::from_min_size(pos2(rect.left() + 8.0, rect.center().y - 17.0), vec2(34.0, 34.0));
            paint_brand_tile(ui, tile, pal, tex, entry.name);
            let cy = rect.center().y;
            let mut right = rect.right() - 8.0;
            right -= paint_badge(ui, right, cy, &group_label(entry.group), pal.primary_ink, pal.primary_soft, pal.primary_soft_2);
            right -= 5.0;
            let kind_label = match entry.kind {
                "anthropic" => "Anthropic",
                "both" => "OpenAI + Anthropic",
                _ => "OpenAI",
            };
            right -= paint_badge(ui, right, cy, kind_label, pal.text_2, pal.surface, pal.border);
            right -= 10.0;
            let text_left = tile.right() + 10.0;
            let max_w = (right - text_left).max(60.0);
            let name = crate::ui::truncate_width(ui.painter(), entry.name, FontId::proportional(12.8), max_w);
            ui.painter().text(pos2(text_left, rect.top() + 17.0), Align2::LEFT_CENTER, name, FontId::proportional(12.8), pal.text);
            let url = crate::ui::truncate_width(ui.painter(), entry.website, FontId::proportional(10.8), max_w);
            ui.painter().text(pos2(text_left, rect.top() + 34.0), Align2::LEFT_CENTER, url, FontId::proportional(10.8), pal.primary_ink);
            let note = crate::ui::truncate_width(ui.painter(), &format!("{} · {}", entry.base_url, entry.note), FontId::monospace(10.2), max_w);
            ui.painter().text(pos2(text_left, rect.top() + 47.0), Align2::LEFT_CENTER, note, FontId::monospace(10.2), pal.muted);
            let clicked = resp.clicked();
            let _ = resp.on_hover_text(format!("{}\n{}\n{}", entry.name, entry.base_url, t("Click to add this provider")));
            if clicked {
                chosen = Some(entry);
            }
            ui.add_space(4.0);
        }
    });
    if toggled {
        app.toggle_section("Provider library");
    }
    if ctx.data(|d| d.get_temp::<String>(search_id)).as_deref() != Some(query.as_str()) {
        ctx.data_mut(|d| d.insert_temp(search_id, query.clone()));
    }
    if let Some(entry) = chosen {
        app.profile_draft = Some(draft_for_provider(entry));
    }
}
