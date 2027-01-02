use std::borrow::Cow;

use gpui_kit::assets::{Assets, icon_assets};
use gpui_kit::{App, AssetSource, Result, SharedString};
use image::RgbaImage;

// Icons the component library does not bundle by default.
icon_assets!(ExtraIcons, [CircleDashed, FolderX, GitBranch]);

pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match ExtraIcons.load(path)? {
            Some(bytes) => Ok(Some(bytes)),
            None => Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = Assets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}

/// Embedded, so Portside looks the same on every machine.
pub fn load_fonts(cx: &App) -> Result<()> {
    macro_rules! font {
        ($name:literal) => {
            Cow::Borrowed(include_bytes!(concat!("../assets/fonts/", $name)).as_slice())
        };
    }
    cx.text_system().add_fonts(vec![
        font!("Inter-Regular.ttf"),
        font!("Inter-Medium.ttf"),
        font!("Inter-SemiBold.ttf"),
        font!("JetBrainsMono-Regular.ttf"),
        font!("JetBrainsMono-Medium.ttf"),
    ])
}

/// For the window frame, taskbar and window switcher.
pub fn window_icon() -> Option<RgbaImage> {
    let png = include_bytes!("../assets/icon/portside.png");
    let icon = image::load_from_memory_with_format(png, image::ImageFormat::Png).ok()?;
    Some(icon.into_rgba8())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_icon_is_complete() {
        let icon = window_icon().unwrap();
        assert_eq!(icon.dimensions(), (128, 128));
        for corner in [(0, 0), (127, 0), (0, 127), (127, 127)] {
            assert_eq!(icon.get_pixel(corner.0, corner.1).0[3], 0);
        }
        assert_eq!(icon.get_pixel(64, 8).0, [0x1F, 0x22, 0x26, 0xFF]);
        assert_eq!(icon.get_pixel(42, 95).0, [0xEC, 0xEE, 0xF0, 0xFF]);
        assert_eq!(icon.get_pixel(64, 52).0, [0xF0, 0x50, 0x32, 0xFF]);
    }
}
