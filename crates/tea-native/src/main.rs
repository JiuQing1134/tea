//! Tea native desktop app — a pure-Rust UI (egui + glow) with no WebView, no
//! JavaScript and no React. It keeps the VS Code-style layout: a self-drawn, theme-aware
//! title bar (cross-platform, no OS-native caption tinting) with File / Edit / Run / Help
//! menus and the global search box, activity rail, sidebar with sessions and tool views,
//! chat + composer, file editor / Office preview, an independent debug window, small
//! dialogs, and external terminals.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod agents;
mod app;
mod debug;
mod diff;
mod folder_picker;
mod fonts;
mod i18n;
mod icons;
mod images;
#[cfg(test)]
mod inv_props;
mod perf;
#[cfg(test)]
mod perf_bench;
mod platform;
mod pricing;
#[cfg(test)]
mod props_headless;
#[cfg(test)]
mod props_tests;
#[cfg(test)]
mod props_windows;
mod reasoning;
mod rpc;
mod selection;
mod settings;
mod sound;
mod state;
mod syntax;
mod theme;
mod trace_service;
mod ui;
#[cfg(test)]
mod ui_tests;

use eframe::egui;

impl eframe::App for app::NativeApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        ui::draw(self, ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.shutdown_agents();
        self.shutdown_rpc();
        self.perf.log_summary();
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        let c = self.pal().canvas;
        egui::Rgba::from(c).to_array()
    }
}

fn main() -> eframe::Result<()> {
    perf::mark_process_start();
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Tea")
        .with_inner_size([1280.0, 860.0])
        .with_min_inner_size([1000.0, 640.0])
        .with_app_id("dev.tea.desktop")
        .with_drag_and_drop(true);

    // Window icon: the app's own icon (same PNG the web UI uses as its favicon).
    if let Ok(icon) = eframe::icon_data::from_png_bytes(include_bytes!("../icons/icon-128.png")) {
        viewport = viewport.with_icon(icon);
    }

    // First-open geometry: centred inside the monitor's usable work area (never under the
    // Windows taskbar). On platforms without a pre-window work-area query we fall back to
    // a sensible default size centred by the window backend.
    let mut centered = true;
    if let Some((x, y, w, h)) = platform::initial_geometry() {
        viewport = viewport.with_inner_size([w, h]).with_position([x, y]).with_clamp_size_to_monitor_size(true);
        centered = false;
    }

    #[cfg(target_os = "macos")]
    {
        // macOS keeps its native traffic lights; the content extends under the title bar
        // (overlay style) and our self-drawn title bar draws behind them.
        viewport = viewport.with_decorations(true).with_fullsize_content_view(true).with_title_shown(false).with_titlebar_shown(false);
    }
    #[cfg(not(target_os = "macos"))]
    {
        // Windows / Linux: undecorated window; the title bar and window controls are
        // drawn by the app itself (egui) and the window is moved / resized through
        // cross-platform egui-winit viewport commands — no OS-native title-bar colouring.
        viewport = viewport.with_decorations(false);
    }

    let options = eframe::NativeOptions { viewport, centered, ..Default::default() };
    eframe::run_native("Tea", options, Box::new(|cc| Ok(Box::new(app::NativeApp::new(cc)))))
}
