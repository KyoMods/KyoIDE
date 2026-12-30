use std::borrow::Cow;
use std::sync::Arc;

use gpui::{AssetSource, Result, SharedString};

pub const APP_ICON_RESOURCE: &str = "app-icon/kyoide-256.png";
pub const APP_ICON_SVG: &[u8] = include_bytes!("../assets/app-icon/kyoide.svg");
pub const APP_ICON_PNG: &[u8] = include_bytes!("../assets/app-icon/kyoide-256.png");

const ICONS: &[(&str, &[u8])] = &[
    ("icons/activity.svg", include_bytes!("../assets/icons/activity.svg")),
    ("icons/alt-arrow-down.svg", include_bytes!("../assets/icons/alt-arrow-down.svg")),
    ("icons/camera.svg", include_bytes!("../assets/icons/camera.svg")),
    ("icons/check.svg", include_bytes!("../assets/icons/check.svg")),
    ("icons/chevron-left.svg", include_bytes!("../assets/icons/chevron-left.svg")),
    ("icons/chevron-right.svg", include_bytes!("../assets/icons/chevron-right.svg")),
    ("icons/close.svg", include_bytes!("../assets/icons/close.svg")),
    ("icons/code.svg", include_bytes!("../assets/icons/code.svg")),
    ("icons/cpu.svg", include_bytes!("../assets/icons/cpu.svg")),
    ("icons/file.svg", include_bytes!("../assets/icons/file.svg")),
    ("icons/folder.svg", include_bytes!("../assets/icons/folder.svg")),
    ("icons/folder-open.svg", include_bytes!("../assets/icons/folder-open.svg")),
    ("icons/home.svg", include_bytes!("../assets/icons/home.svg")),
    ("icons/layers.svg", include_bytes!("../assets/icons/layers.svg")),
    ("icons/lock.svg", include_bytes!("../assets/icons/lock.svg")),
    ("icons/magnifier.svg", include_bytes!("../assets/icons/magnifier.svg")),
    ("icons/minus.svg", include_bytes!("../assets/icons/minus.svg")),
    ("icons/panel-bottom.svg", include_bytes!("../assets/icons/panel-bottom.svg")),
    ("icons/panel-left.svg", include_bytes!("../assets/icons/panel-left.svg")),
    ("icons/play.svg", include_bytes!("../assets/icons/play.svg")),
    ("icons/plus.svg", include_bytes!("../assets/icons/plus.svg")),
    ("icons/refresh.svg", include_bytes!("../assets/icons/refresh.svg")),
    ("icons/settings.svg", include_bytes!("../assets/icons/settings.svg")),
    ("icons/smartphone.svg", include_bytes!("../assets/icons/smartphone.svg")),
    ("icons/square.svg", include_bytes!("../assets/icons/square.svg")),
    ("icons/stop.svg", include_bytes!("../assets/icons/stop.svg")),
    ("icons/terminal.svg", include_bytes!("../assets/icons/terminal.svg")),
    ("icons/trash.svg", include_bytes!("../assets/icons/trash.svg")),
    ("icons/usb.svg", include_bytes!("../assets/icons/usb.svg")),
    ("icons/volume.svg", include_bytes!("../assets/icons/volume.svg")),
    ("icons/volume-mute.svg", include_bytes!("../assets/icons/volume-mute.svg")),
    ("icons/wifi.svg", include_bytes!("../assets/icons/wifi.svg")),
];

const APP_ASSETS: &[(&str, &[u8])] = &[
    (APP_ICON_RESOURCE, APP_ICON_PNG),
    ("app-icon/kyoide.svg", APP_ICON_SVG),
];

/// Decodes the embedded Apple Core app icon into an RGBA image for X11 window icons.
pub fn load_window_icon() -> Option<Arc<image::RgbaImage>> {
    image::load_from_memory_with_format(APP_ICON_PNG, image::ImageFormat::Png)
        .ok()
        .map(|img| Arc::new(img.into_rgba8()))
}

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(ICONS
            .iter()
            .chain(APP_ASSETS.iter())
            .find(|(name, _)| *name == path)
            .map(|(_, bytes)| Cow::Borrowed(*bytes)))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(ICONS
            .iter()
            .chain(APP_ASSETS.iter())
            .filter(|(name, _)| name.starts_with(path))
            .map(|(name, _)| SharedString::from(*name))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_icons_are_current_color_and_loadable() {
        for (name, _) in ICONS {
            let data = Assets.load(name).expect("no io error").expect("icon present");
            let text = std::str::from_utf8(&data).expect("utf-8 svg");
            assert!(text.contains("currentColor"), "{name} must use currentColor");
            assert!(text.contains("viewBox=\"0 0 24 24\""), "{name} viewBox");
        }
    }

    #[test]
    fn app_icon_assets_are_valid() {
        let svg_bytes = Assets
            .load("app-icon/kyoide.svg")
            .expect("no io error")
            .expect("app icon svg present");
        let svg_text = std::str::from_utf8(&svg_bytes).expect("utf-8 svg");
        assert!(svg_text.contains("Apple Core"));
        assert!(svg_text.contains("viewBox=\"0 0 120 120\""));

        let png_bytes = Assets
            .load(APP_ICON_RESOURCE)
            .expect("no io error")
            .expect("app icon png present");
        assert!(png_bytes.starts_with(&[0x89, b'P', b'N', b'G']));

        let rgba = load_window_icon().expect("window icon decodes");
        assert_eq!(rgba.width(), 256);
        assert_eq!(rgba.height(), 256);
    }
}
