use std::sync::Arc;

use gpui::{
    App, BoxShadow, Font, FontFeatures, FontStyle, FontWeight, Hsla, Pixels, Rgba, SharedString,
    hsla, point, px, rgb, rgba,
};
use serde::{Deserialize, Serialize};

use crate::app::fonts::{FontChoice, detect_mono_family};

/// Selectable dark color themes tuned for long coding sessions.
/// Defaults to Zed's One Dark palette while preserving the Linear cold-graphite option.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ColorThemeId {
    #[default]
    ZedOneDark,
    Linear,
    AyuDark,
    TokyoNight,
    GruvboxDark,
}

impl ColorThemeId {
    pub const ALL: [Self; 5] = [
        Self::ZedOneDark,
        Self::Linear,
        Self::AyuDark,
        Self::TokyoNight,
        Self::GruvboxDark,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::ZedOneDark => "zed-one-dark",
            Self::Linear => "linear",
            Self::AyuDark => "ayu-dark",
            Self::TokyoNight => "tokyo-night",
            Self::GruvboxDark => "gruvbox-dark",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::ZedOneDark => "Zed One Dark",
            Self::Linear => "Linear",
            Self::AyuDark => "Ayu Dark",
            Self::TokyoNight => "Tokyo Night",
            Self::GruvboxDark => "Gruvbox Dark",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::ZedOneDark => "Balanced slate dark",
            Self::Linear => "Cold neutral graphite",
            Self::AyuDark => "Deep navy & amber",
            Self::TokyoNight => "Cool indigo night",
            Self::GruvboxDark => "Warm retro charcoal",
        }
    }

    pub fn from_id(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "linear" | "scarlet-graphite" | "scarlet" => Self::Linear,
            "ayu-dark" | "ayu" => Self::AyuDark,
            "tokyo-night" | "tokyonight" => Self::TokyoNight,
            "gruvbox-dark" | "gruvbox" => Self::GruvboxDark,
            _ => Self::ZedOneDark,
        }
    }
}

/// Syntax highlighting palette coupled with each UI theme so code and chrome
/// share cohesive contrast and temperature.
#[derive(Debug, Clone, Copy)]
pub struct SyntaxPalette {
    pub keyword: Rgba,
    pub ty: Rgba,
    pub function: Rgba,
    pub string: Rgba,
    pub number: Rgba,
    pub comment: Rgba,
    pub preprocessor: Rgba,
    pub attribute: Rgba,
    pub operator: Rgba,
    pub logos_directive: Rgba,
    pub logos_class: Rgba,
    pub active_line: Rgba,
    pub selection: Rgba,
    pub indent_guide: Rgba,
    pub bracket_match_bg: Rgba,
    pub bracket_match_border: Rgba,
    pub search_match: Rgba,
    pub search_match_active: Rgba,
    pub info: Rgba,
}

/// Design tokens for KyoIDE chrome and editor surfaces.
#[derive(Debug, Clone, Copy)]
pub struct Theme {
    pub id: ColorThemeId,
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
    pub border_focused: Rgba,
    pub text_primary: Rgba,
    pub text_secondary: Rgba,
    pub text_muted: Rgba,
    pub text_placeholder: Rgba,
    pub line_number: Rgba,
    pub active_line_number: Rgba,
    pub accent: Rgba,
    pub on_accent: Rgba,
    pub success: Rgba,
    pub caution: Rgba,
    pub danger: Rgba,
    pub syntax: SyntaxPalette,
    pub header_height: f32,
    pub sidebar_width: f32,
    pub statusbar_height: f32,
    pub padding: f32,
}

impl Default for Theme {
    fn default() -> Self {
        Self::from_id(ColorThemeId::ZedOneDark)
    }
}

impl Theme {
    pub fn from_id(id: ColorThemeId) -> Self {
        match id {
            ColorThemeId::ZedOneDark => Self::zed_one_dark(),
            ColorThemeId::Linear => Self::linear(),
            ColorThemeId::AyuDark => Self::ayu_dark(),
            ColorThemeId::TokyoNight => Self::tokyo_night(),
            ColorThemeId::GruvboxDark => Self::gruvbox_dark(),
        }
    }

    pub fn dark() -> Self {
        Self::zed_one_dark()
    }

    pub fn zed_one_dark() -> Self {
        // Exact surface & syntax hierarchy from zed-industries/zed `assets/themes/one/one.json`
        Self {
            id: ColorThemeId::ZedOneDark,
            bg_window: rgb(0x3B414D),
            bg_canvas: rgb(0x282C33),
            bg_sidebar: rgb(0x2F343E),
            bg_overlay: rgb(0x2F343E),
            bg_scrim: rgba(0x101318A8),
            bg_hover: rgba(0xFFFFFF12),
            bg_selected: rgba(0x454A56CC),
            bg_badge: rgba(0xFFFFFF0D),
            bg_inset: rgb(0x242830),
            border_hairline: rgb(0x363C46),
            border_strong: rgb(0x464B57),
            border_inset: rgb(0x464B57),
            border_focused: rgb(0x47679E),
            text_primary: rgb(0xDCE0E5),
            text_secondary: rgb(0xA9AFBC),
            text_muted: rgb(0x878A98),
            text_placeholder: rgb(0x878A98),
            line_number: rgb(0x4E5A5F),
            active_line_number: rgb(0xD0D4DA),
            accent: rgb(0x74ADE8),
            on_accent: rgb(0x14181F),
            success: rgb(0xA1C181),
            caution: rgb(0xDEC184),
            danger: rgb(0xD07277),
            syntax: SyntaxPalette {
                keyword: rgb(0xB477CF),
                ty: rgb(0x6EB4BF),
                function: rgb(0x73ADE9),
                string: rgb(0xA1C181),
                number: rgb(0xBF956A),
                comment: rgb(0x5D636F),
                preprocessor: rgb(0xB477CF),
                attribute: rgb(0x74ADE8),
                operator: rgb(0x6EB4BF),
                logos_directive: rgb(0xD88EB8),
                logos_class: rgb(0x6EB4BF),
                active_line: rgba(0x2F343EBF),
                selection: rgba(0x74ADE838),
                indent_guide: rgba(0xC8CCD412),
                bracket_match_bg: rgba(0x74ADE826),
                bracket_match_border: rgba(0x74ADE880),
                search_match: rgba(0x74ADE848),
                search_match_active: rgba(0xE8AF7466),
                info: rgb(0x74ADE8),
            },
            header_height: 34.0,
            sidebar_width: 244.0,
            statusbar_height: 26.0,
            padding: 8.0,
        }
    }

    pub fn linear() -> Self {
        Self {
            id: ColorThemeId::Linear,
            bg_window: rgb(0x141417),
            bg_canvas: rgb(0x0F0F11),
            bg_sidebar: rgb(0x131316),
            bg_overlay: rgb(0x18181D),
            bg_scrim: rgba(0x07070AB8),
            bg_hover: rgba(0xFFFFFF0D),
            bg_selected: rgba(0xFFFFFF14),
            bg_badge: rgba(0xFFFFFF0C),
            bg_inset: rgb(0x1A1A20),
            border_hairline: rgb(0x22222A),
            border_strong: rgb(0x2E2E38),
            border_inset: rgb(0x2C2C36),
            border_focused: rgb(0x606ACC),
            text_primary: rgb(0xE3E4E6),
            text_secondary: rgb(0xA4A6B0),
            text_muted: rgb(0x767884),
            text_placeholder: rgb(0x6E707C),
            line_number: rgb(0x4E505C),
            active_line_number: rgb(0xD8DADF),
            accent: rgb(0x606ACC),
            on_accent: rgb(0xF5F6FA),
            success: rgb(0x95C487),
            caution: rgb(0xBFA065),
            danger: rgb(0xC96A6A),
            syntax: SyntaxPalette {
                keyword: rgb(0xA0A8F0),
                ty: rgb(0x6EC0B8),
                function: rgb(0x7AAEE8),
                string: rgb(0x95C487),
                number: rgb(0xD1A06F),
                comment: rgb(0x616472),
                preprocessor: rgb(0xC492C8),
                attribute: rgb(0xC492C8),
                operator: rgb(0x88B8C8),
                logos_directive: rgb(0xD48BB4),
                logos_class: rgb(0x6EC0B8),
                active_line: rgba(0xFFFFFF09),
                selection: rgba(0x606ACC44),
                indent_guide: rgba(0xFFFFFF12),
                bracket_match_bg: rgba(0x606ACC2B),
                bracket_match_border: rgba(0x606ACC80),
                search_match: rgba(0xBFA06533),
                search_match_active: rgba(0xBFA06566),
                info: rgb(0x7AAEE8),
            },
            header_height: 34.0,
            sidebar_width: 244.0,
            statusbar_height: 26.0,
            padding: 8.0,
        }
    }

    pub fn ayu_dark() -> Self {
        Self {
            id: ColorThemeId::AyuDark,
            bg_window: rgb(0x0D1017),
            bg_canvas: rgb(0x0B0E14),
            bg_sidebar: rgb(0x0F131A),
            bg_overlay: rgb(0x131721),
            bg_scrim: rgba(0x05070AC0),
            bg_hover: rgba(0xFFFFFF0E),
            bg_selected: rgba(0xE6B45024),
            bg_badge: rgba(0xFFFFFF0C),
            bg_inset: rgb(0x131721),
            border_hairline: rgb(0x1B2029),
            border_strong: rgb(0x28303E),
            border_inset: rgb(0x28303E),
            border_focused: rgb(0xE6B450),
            text_primary: rgb(0xBFBDB6),
            text_secondary: rgb(0x9498A3),
            text_muted: rgb(0x6C7380),
            text_placeholder: rgb(0x626A78),
            line_number: rgb(0x475266),
            active_line_number: rgb(0xBFBDB6),
            accent: rgb(0xE6B450),
            on_accent: rgb(0x14171D),
            success: rgb(0xAAD94C),
            caution: rgb(0xFFB454),
            danger: rgb(0xF07178),
            syntax: SyntaxPalette {
                keyword: rgb(0xFF8F40),
                ty: rgb(0x59C2FF),
                function: rgb(0xFFB454),
                string: rgb(0xAAD94C),
                number: rgb(0xD2A6FF),
                comment: rgb(0x626A73),
                preprocessor: rgb(0xE6B450),
                attribute: rgb(0xF29668),
                operator: rgb(0xF29668),
                logos_directive: rgb(0xD2A6FF),
                logos_class: rgb(0x59C2FF),
                active_line: rgba(0x131721FF),
                selection: rgba(0x409FFF30),
                indent_guide: rgba(0x6C73802E),
                bracket_match_bg: rgba(0xE6B45024),
                bracket_match_border: rgba(0xE6B45080),
                search_match: rgba(0xE6B45033),
                search_match_active: rgba(0xE6B45066),
                info: rgb(0x59C2FF),
            },
            header_height: 34.0,
            sidebar_width: 244.0,
            statusbar_height: 26.0,
            padding: 8.0,
        }
    }

    pub fn tokyo_night() -> Self {
        Self {
            id: ColorThemeId::TokyoNight,
            bg_window: rgb(0x16161E),
            bg_canvas: rgb(0x1A1B26),
            bg_sidebar: rgb(0x16161E),
            bg_overlay: rgb(0x1F2335),
            bg_scrim: rgba(0x090A10C0),
            bg_hover: rgba(0xFFFFFF0E),
            bg_selected: rgba(0x7AA2F728),
            bg_badge: rgba(0xFFFFFF0C),
            bg_inset: rgb(0x15161E),
            border_hairline: rgb(0x292E42),
            border_strong: rgb(0x3B4261),
            border_inset: rgb(0x3B4261),
            border_focused: rgb(0x7AA2F7),
            text_primary: rgb(0xC0CAF5),
            text_secondary: rgb(0xA9B1D6),
            text_muted: rgb(0x6E78A3),
            text_placeholder: rgb(0x5F6891),
            line_number: rgb(0x495175),
            active_line_number: rgb(0xC0CAF5),
            accent: rgb(0x7AA2F7),
            on_accent: rgb(0x15161E),
            success: rgb(0x9ECE6A),
            caution: rgb(0xE0AF68),
            danger: rgb(0xF7768E),
            syntax: SyntaxPalette {
                keyword: rgb(0xBB9AF7),
                ty: rgb(0x2AC3DE),
                function: rgb(0x7AA2F7),
                string: rgb(0x9ECE6A),
                number: rgb(0xFF9E64),
                comment: rgb(0x565F89),
                preprocessor: rgb(0x7DCFFF),
                attribute: rgb(0xE0AF68),
                operator: rgb(0x89DDFF),
                logos_directive: rgb(0xF7768E),
                logos_class: rgb(0x2AC3DE),
                active_line: rgba(0x24283BFF),
                selection: rgba(0x7AA2F733),
                indent_guide: rgba(0x3B426180),
                bracket_match_bg: rgba(0x7AA2F728),
                bracket_match_border: rgba(0x7AA2F780),
                search_match: rgba(0xE0AF6833),
                search_match_active: rgba(0xE0AF6866),
                info: rgb(0x7DCFFF),
            },
            header_height: 34.0,
            sidebar_width: 244.0,
            statusbar_height: 26.0,
            padding: 8.0,
        }
    }

    pub fn gruvbox_dark() -> Self {
        Self {
            id: ColorThemeId::GruvboxDark,
            bg_window: rgb(0x1D2021),
            bg_canvas: rgb(0x282828),
            bg_sidebar: rgb(0x202020),
            bg_overlay: rgb(0x32302F),
            bg_scrim: rgba(0x0D0D0DB8),
            bg_hover: rgba(0xEBDBB212),
            bg_selected: rgba(0xD7992128),
            bg_badge: rgba(0xEBDBB212),
            bg_inset: rgb(0x1D2021),
            border_hairline: rgb(0x3C3836),
            border_strong: rgb(0x504945),
            border_inset: rgb(0x504945),
            border_focused: rgb(0x83A598),
            text_primary: rgb(0xEBDBB2),
            text_secondary: rgb(0xD5C4A1),
            text_muted: rgb(0x928374),
            text_placeholder: rgb(0x7C6F64),
            line_number: rgb(0x665C54),
            active_line_number: rgb(0xEBDBB2),
            accent: rgb(0x83A598),
            on_accent: rgb(0x1D2021),
            success: rgb(0xB8BB26),
            caution: rgb(0xFABD2F),
            danger: rgb(0xFB4934),
            syntax: SyntaxPalette {
                keyword: rgb(0xFB4934),
                ty: rgb(0xFABD2F),
                function: rgb(0xB8BB26),
                string: rgb(0xB8BB26),
                number: rgb(0xD3869B),
                comment: rgb(0x928374),
                preprocessor: rgb(0x8EC07C),
                attribute: rgb(0xFE8019),
                operator: rgb(0x8EC07C),
                logos_directive: rgb(0xD3869B),
                logos_class: rgb(0xFABD2F),
                active_line: rgba(0x32302FFF),
                selection: rgba(0x83A59836),
                indent_guide: rgba(0x50494580),
                bracket_match_bg: rgba(0xFABD2F28),
                bracket_match_border: rgba(0xFABD2F80),
                search_match: rgba(0xFABD2F33),
                search_match_active: rgba(0xFABD2F66),
                info: rgb(0x83A598),
            },
            header_height: 34.0,
            sidebar_width: 244.0,
            statusbar_height: 26.0,
            padding: 8.0,
        }
    }

    pub fn radius_sm(&self) -> Pixels {
        px(5.0)
    }

    pub fn radius_lg(&self) -> Pixels {
        px(10.0)
    }

    pub fn focus_ring(&self) -> Rgba {
        self.border_focused
    }

    pub fn accent_hover(&self) -> Hsla {
        Hsla::from(self.accent).opacity(0.88)
    }

    pub fn shadow_overlay(&self) -> Vec<BoxShadow> {
        vec![
            BoxShadow {
                color: hsla(0.0, 0.0, 0.0, 0.36),
                offset: point(px(0.0), px(6.0)),
                blur_radius: px(16.0),
                spread_radius: px(0.0),
                inset: false,
            },
            BoxShadow {
                color: hsla(0.0, 0.0, 0.0, 0.48),
                offset: point(px(0.0), px(24.0)),
                blur_radius: px(56.0),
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
    pub ligatures: bool,
}

impl Fonts {
    pub fn detect(cx: &App, preferred_ui: &str, preferred_mono: &str, ligatures: bool) -> Self {
        let wanted = FontChoice::from_name(preferred_ui);
        let available = FontChoice::available(cx);
        let choice = if available.contains(&wanted) {
            wanted
        } else {
            *available.first().unwrap_or(&FontChoice::IbmPlexSans)
        };
        Self {
            choice,
            sans: choice.into(),
            mono: detect_mono_family(cx, preferred_mono),
            ligatures,
        }
    }

    pub fn set_ui_choice(&mut self, choice: FontChoice) {
        self.choice = choice;
        self.sans = choice.into();
    }

    pub fn set_mono_family(&mut self, family: impl Into<SharedString>) {
        self.mono = family.into();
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
        self.mono_for(&self.mono, weight)
    }

    pub fn mono_for(&self, family: impl Into<SharedString>, weight: FontWeight) -> Font {
        let features = if self.ligatures {
            FontFeatures(Arc::new(vec![("calt".to_owned(), 1), ("liga".to_owned(), 1)]))
        } else {
            FontFeatures(Arc::new(vec![("calt".to_owned(), 0), ("liga".to_owned(), 0)]))
        };
        Font {
            family: family.into(),
            features,
            fallbacks: None,
            weight,
            style: FontStyle::Normal,
        }
    }

    pub fn ui_for(choice: FontChoice, weight: FontWeight) -> Font {
        Font {
            family: choice.into(),
            features: FontFeatures::default(),
            fallbacks: None,
            weight,
            style: FontStyle::Normal,
        }
    }
}
