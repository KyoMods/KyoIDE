use std::borrow::Cow;

use gpui::{App, SharedString};

const FACES: &[&[u8]] = &[
    include_bytes!("../../assets/fonts/Onest-Regular.ttf"),
    include_bytes!("../../assets/fonts/Onest-Medium.ttf"),
    include_bytes!("../../assets/fonts/Onest-SemiBold.ttf"),
    include_bytes!("../../assets/fonts/AdwaitaSans-Regular.ttf"),
    include_bytes!("../../assets/fonts/AdwaitaSans-Medium.ttf"),
    include_bytes!("../../assets/fonts/AdwaitaSans-SemiBold.ttf"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum FontChoice {
    #[default]
    Onest,
    AdwaitaSans,
}

impl FontChoice {
    pub const ALL: [FontChoice; 2] = [FontChoice::Onest, FontChoice::AdwaitaSans];

    pub fn family(self) -> &'static str {
        match self {
            FontChoice::Onest => "Onest",
            FontChoice::AdwaitaSans => "Adwaita Sans",
        }
    }

    pub fn from_name(name: &str) -> Self {
        match name {
            "Adwaita Sans" => FontChoice::AdwaitaSans,
            _ => FontChoice::Onest,
        }
    }

    pub fn available(cx: &App) -> Vec<FontChoice> {
        let installed = cx.text_system().all_font_names();
        Self::ALL
            .into_iter()
            .filter(|choice| installed.iter().any(|name| name == choice.family()))
            .collect()
    }
}

impl From<FontChoice> for SharedString {
    fn from(choice: FontChoice) -> Self {
        SharedString::from(choice.family())
    }
}

/// Registers bundled UI fonts with GPUI's text system before the first render.
pub fn install(cx: &mut App) {
    let fonts: Vec<Cow<'static, [u8]>> = FACES.iter().map(|bytes| Cow::Borrowed(*bytes)).collect();
    if let Err(err) = cx.text_system().add_fonts(fonts) {
        tracing::warn!(%err, "failed to register bundled fonts");
    }
}

/// Picks the best available monospace family on the host OS.
pub fn detect_mono_family(cx: &App, preferred: &str) -> SharedString {
    let installed = cx.text_system().all_font_names();
    for candidate in [
        preferred,
        "Adwaita Mono",
        "JetBrains Mono",
        "Cascadia Mono",
        "Fira Code",
        "DejaVu Sans Mono",
        "Liberation Mono",
        "Consolas",
        "monospace",
    ] {
        if !candidate.is_empty() && installed.iter().any(|name| name == candidate) {
            return SharedString::from(candidate.to_owned());
        }
    }
    FontChoice::Onest.into()
}
