#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(windows)]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

mod about_dialog;
mod completion_provider;
mod connection_dialog;
mod data_grid;
mod explain_view;
mod export_dialog;
mod generated_sql_dialog;
mod navigator;
mod object_viewer;
mod pipeline;
mod shell;
mod sql_editor;
mod sql_preview_dialog;
mod state;
mod table_designer;
mod tokio_bridge;
mod ui;
mod value_inspector;
mod workspace_panels;

use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::*;

use crate::shell::RBeaverShell;
use crate::tokio_bridge::TokioBridge;

actions!(rbeaver, [Quit]);

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    // Start dedicated background Tokio runtime before launching GPUI main loop
    TokioBridge::init();
    tracing::info!("RBeaver Tokio runtime initialized");

    gpui_kit::application()
        .with_assets(ui::assets::RBeaverAssets)
        .run(|cx| {
            gpui_kit::init(cx);
            sql_editor::register_keybindings(cx);
            data_grid::register_keybindings(cx);
            Theme::change(ThemeMode::Dark, None, cx);
            ui::theme::apply_rbeaver_dark_theme(cx);

            cx.on_action(|_: &Quit, cx| cx.quit());

            let bounds = Bounds::centered(None, size(px(1360.0), px(840.0)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("RBeaver — Native Database IDE".into()),
                    ..Default::default()
                }),
                ..Default::default()
            };

            gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| RBeaverShell::new(window, cx))
            })
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}
