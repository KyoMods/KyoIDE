use std::sync::Arc;

use gpui::{
    App, BoxShadow, Font, FontFeatures, FontStyle, FontWeight, Hsla, Pixels, Rgba, SharedString,
    hsla, point, px, rgb, rgba,
};

use crate::app::fonts::{FontChoice, detect_mono_family};

/// Design tokens matched 1:1 to Scarlet's cold-graphite palette.
/// Every surface is opaque graphite separated by two lightness steps and 1px
/// hairline rules. Chrome stays monochrome with one restrained indigo accent.
#[derive(Debug, Clone, Copy)]
pub struct Theme {
    pub bg_window: Rgba,
    pub bg_canvas: Rgba,
    pub bg_sidebar: Rgba,
    pub bg_overlay: Rgba,
    pub bg_scrim: Rgba,
    pub bg_hover: Rgba,
    pub bg_selected: Rgba,
    pub bg_badge: Rgba,
    pub bg_inset: Rgba,
    pub border_hairline: Rgba,
    pub border_strong: Rgba,
    pub border_inset: Rgba,
    pub text_primary: Rgba,
    pub text_secondary: Rgba,
    pub text_muted: Rgba,
    pub accent: Rgba,
    pub on_accent: Rgba,
    /// Desaturated semantic tones reserved strictly for real warnings/errors in logs & forms.
    pub caution: Rgba,
    pub danger: Rgba,
    pub header_height: f32,
    pub sidebar_width: f32,
    pub statusbar_height: f32,
    pub padding: f32,
}

impl Default for Theme {
    fn default() -> Self {
        Self::dark()
    }
}

impl Theme {
    pub fn dark() -> Self {
        Self {
            bg_window: rgb(0x141417),
            bg_canvas: rgb(0x0F0F11),
            bg_sidebar: rgb(0x131316),
            bg_overlay: rgb(0x16161A),
            bg_scrim: rgba(0x07070AB8),
            bg_hover: rgba(0xFFFFFF0A),
            bg_selected: rgba(0xFFFFFF0F),
            bg_badge: rgba(0xFFFFFF0F),
            bg_inset: rgb(0x1C1C22),
            border_hairline: rgb(0x1E1E24),
            border_strong: rgb(0x222228),
            border_inset: rgb(0x2C2C36),
            text_primary: rgb(0xE3E4E6),
            text_secondary: rgb(0xA4A6B0),
            text_muted: rgb(0x767884),
            accent: rgb(0x606ACC),
            on_accent: rgb(0xF5F6FA),
            caution: rgb(0xBFA065),
            danger: rgb(0xC96A6A),
            header_height: 38.0,
            sidebar_width: 220.0,
            statusbar_height: 24.0,
            padding: 12.0,
        }
    }

    pub fn radius_sm(&self) -> Pixels {
        px(6.0)
    }

    pub fn radius_lg(&self) -> Pixels {
        px(14.0)
    }

    pub fn focus_ring(&self) -> Rgba {
        rgba(0x606ACC80)
    }

    pub fn accent_hover(&self) -> Hsla {
        Hsla::from(self.accent).opacity(0.9)
    }

    pub fn shadow_overlay(&self) -> Vec<BoxShadow> {
        vec![
            BoxShadow {
                color: hsla(0.0, 0.0, 0.0, 0.42),
                offset: point(px(0.0), px(6.0)),
                blur_radius: px(16.0),
                spread_radius: px(0.0),
                inset: false,
            },
            BoxShadow {
                color: hsla(0.0, 0.0, 0.0, 0.52),
                offset: point(px(0.0), px(28.0)),
                blur_radius: px(64.0),
                spread_radius: px(0.0),
                inset: false,
            },
        ]
    }
}

#[derive(Debug, Clone)]
pub struct Fonts {
    pub choice: FontChoice,
    pub sans: SharedString,
    pub mono: SharedString,
}

impl Fonts {
    pub fn detect(cx: &App, preferred_ui: &str, preferred_mono: &str) -> Self {
        let wanted = FontChoice::from_name(preferred_ui);
        let available = FontChoice::available(cx);
        let choice = if available.contains(&wanted) {
            wanted
        } else {
            *available.first().unwrap_or(&FontChoice::Onest)
        };
        Self {
            choice,
            sans: choice.into(),
            mono: detect_mono_family(cx, preferred_mono),
        }
    }

    pub fn set_ui_choice(&mut self, choice: FontChoice) {
        self.choice = choice;
        self.sans = choice.into();
    }

    pub fn ui(&self, weight: FontWeight) -> Font {
        Font {
            family: self.sans.clone(),
            features: FontFeatures::default(),
            fallbacks: None,
            weight,
            style: FontStyle::Normal,
        }
    }

    pub fn tabular(&self, weight: FontWeight) -> Font {
        let mut font = self.ui(weight);
        font.features = FontFeatures(Arc::new(vec![("tnum".to_owned(), 1)]));
        font
    }

    pub fn mono(&self, weight: FontWeight) -> Font {
        Font {
            family: self.mono.clone(),
            features: FontFeatures::default(),
            fallbacks: None,
            weight,
            style: FontStyle::Normal,
        }
    }
}
