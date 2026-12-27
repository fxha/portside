//! Portside, a desktop app that backports commits from one Git branch to another.

#![forbid(unsafe_code)]
// Without it, Windows opens a console window next to the app. Debug builds keep it for messages.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod assets;
mod branch_name;
mod branches;
mod commits;
mod completion;
mod home;
mod progress;
mod settings;
mod state;
#[cfg(test)]
mod tests;
mod theme;
mod ui;

use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::{
    App, AppContext as _, Bounds, Entity, TaskExt as _, TitlebarOptions, Window, WindowBounds, WindowDecorations,
    WindowOptions, px, size,
};
use portside_core::Settings;

use crate::app::Portside;
use crate::state::AppState;

fn main() {
    // `portside /path/to/repository` opens that repository.
    let open = std::env::args_os().nth(1).map(PathBuf::from);
    gpui_kit::application().with_assets(assets::AppAssets).run(move |cx| {
        init(
            AppState::load(Settings::default_path(), Settings::default_worktree_root()),
            cx,
        );
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        gpui_kit::open_window(window_options(cx), cx, move |window, cx| build(open, window, cx)).detach_and_log_err(cx);
        cx.activate(true);
    });
}

fn init(state: AppState, cx: &mut App) {
    gpui_kit::init(cx);
    if let Err(error) = assets::load_fonts(cx) {
        eprintln!("The bundled fonts could not be loaded: {error}");
    }
    theme::install(cx);
    app::bind_keys(cx);
    cx.set_global(state);
}

fn build(open: Option<PathBuf>, window: &mut Window, cx: &mut App) -> Entity<Portside> {
    cx.new(|cx| Portside::new(open, window, cx))
}

fn window_options(cx: &App) -> WindowOptions {
    let bounds = Bounds::centered(None, size(px(820.), px(700.)), cx);
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(620.), px(520.))),
        titlebar: Some(TitlebarOptions {
            title: Some("Portside".into()),
            ..Default::default()
        }),
        // The desktop's own, square window frame.
        window_decorations: Some(WindowDecorations::Server),
        app_id: Some("portside".into()),
        // Only X11 uses it.
        icon: assets::window_icon().map(Arc::new),
        ..Default::default()
    }
}
