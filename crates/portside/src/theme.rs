use std::rc::Rc;

use gpui_kit::component::{Theme, ThemeMode, ThemeSet};
use gpui_kit::{App, Hsla, Window, rgb};
use portside_core::ThemePreference;

/// Replaces the component library's default themes with Portside's.
pub fn install(cx: &mut App) {
    let themes: ThemeSet =
        serde_json::from_str(include_str!("../themes/portside.json")).expect("the bundled theme is valid");
    let theme = Theme::global_mut(cx);
    for config in themes.themes {
        if config.mode.is_dark() {
            theme.dark_theme = Rc::new(config);
        } else {
            theme.light_theme = Rc::new(config);
        }
    }
}

pub fn apply(preference: ThemePreference, window: &mut Window, cx: &mut App) {
    match preference {
        ThemePreference::System => Theme::sync_system_appearance(Some(window), cx),
        ThemePreference::Light => Theme::change(ThemeMode::Light, Some(window), cx),
        ThemePreference::Dark => Theme::change(ThemeMode::Dark, Some(window), cx),
    }
}

/// Surfaces the component library's theme has no name for.
pub trait Palette {
    /// Behind messages that need attention. Text on it uses `warning`.
    fn warning_surface(&self) -> Hsla;
    fn warning_border(&self) -> Hsla;
    fn danger_surface(&self) -> Hsla;
    /// Marks the commit being applied.
    fn current_surface(&self) -> Hsla;
}

impl Palette for Theme {
    fn warning_surface(&self) -> Hsla {
        pick(self, 0xFFF3D9, 0x2E2614)
    }

    fn warning_border(&self) -> Hsla {
        pick(self, 0xECD08F, 0x5C4A1F)
    }

    fn danger_surface(&self) -> Hsla {
        pick(self, 0xFDECEA, 0x361C1A)
    }

    fn current_surface(&self) -> Hsla {
        pick(self, 0xFDEEE9, 0x38201A)
    }
}

fn pick(theme: &Theme, light: u32, dark: u32) -> Hsla {
    rgb(if theme.is_dark() { dark } else { light }).into()
}
