use std::path::PathBuf;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::notification::Notification;
use gpui_kit::{App, Global, Window};
use portside_core::Settings;

use crate::theme;

/// The settings and where they live.
pub struct AppState {
    pub settings: Settings,
    pub worktree_root: PathBuf,
    path: PathBuf,
    /// Why the settings file could not be read. It is kept as a backup.
    load_error: Option<String>,
    /// Saving failed, so only this window knows the current settings.
    unsaved: bool,
}

impl Global for AppState {}

impl AppState {
    pub fn load(path: PathBuf, worktree_root: PathBuf) -> Self {
        let (settings, load_error) = match Settings::load(&path) {
            Ok(settings) => (settings, None),
            Err(error) => (Settings::default(), Some(error.to_string())),
        };
        Self {
            settings,
            worktree_root,
            path,
            load_error,
            unsaved: false,
        }
    }

    pub fn global(cx: &App) -> &Self {
        cx.global()
    }

    pub fn load_error(&self) -> Option<&str> {
        self.load_error.as_deref()
    }

    /// Changes the settings and saves them, together with what other Portside
    /// windows have saved since.
    pub fn update(window: &mut Window, cx: &mut App, change: impl FnOnce(&mut Settings)) {
        let theme = Self::global(cx).settings.theme;
        if let Err(error) = cx.global_mut::<Self>().save_change(change) {
            window.push_notification(Notification::error(error.to_string()), cx);
        }
        let changed = Self::global(cx).settings.theme;
        if changed != theme {
            theme::apply(changed, window, cx);
        }
    }

    fn save_change(&mut self, change: impl FnOnce(&mut Settings)) -> portside_core::Result<()> {
        let _lock = Settings::lock(&self.path);
        let saved = Settings::load(&self.path);
        let is_broken = saved.is_err();
        if let Ok(saved) = saved
            && !self.unsaved
        {
            self.settings = saved;
        }
        let before = self.settings.clone();
        change(&mut self.settings);
        if self.settings == before {
            return Ok(());
        }
        if is_broken {
            let _ = std::fs::rename(&self.path, self.path.with_extension("toml.broken"));
        }
        let result = self.settings.save(&self.path);
        self.unsaved = result.is_err();
        result
    }
}
