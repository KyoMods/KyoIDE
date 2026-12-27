use std::borrow::Cow;

use gpui::{App, SharedString};

pub const BUNDLED_MONO_FAMILIES: [&str; 2] = ["Lilex", "Adwaita Mono"];

const FACES: &[&[u8]] = &[
    // Zed default UI font (.ZedSans -> IBM Plex Sans, SIL OFL 1.1, Latin + Cyrillic)
    include_bytes!("../../assets/fonts/IBMPlexSans-Regular.ttf"),
    include_bytes!("../../assets/fonts/IBMPlexSans-Medium.ttf"),
    include_bytes!("../../assets/fonts/IBMPlexSans-SemiBold.ttf"),
    include_bytes!("../../assets/fonts/IBMPlexSans-Bold.ttf"),
    // Onest UI font (SIL OFL 1.1, Latin + Cyrillic)
    include_bytes!("../../assets/fonts/Onest-Regular.ttf"),
    include_bytes!("../../assets/fonts/Onest-Medium.ttf"),
    include_bytes!("../../assets/fonts/Onest-SemiBold.ttf"),
    include_bytes!("../../assets/fonts/Onest-Bold.ttf"),
    // Adwaita Sans UI font (SIL OFL 1.1, Latin + Cyrillic)
    include_bytes!("../../assets/fonts/AdwaitaSans-Regular.ttf"),
    include_bytes!("../../assets/fonts/AdwaitaSans-Medium.ttf"),
    include_bytes!("../../assets/fonts/AdwaitaSans-SemiBold.ttf"),
    include_bytes!("../../assets/fonts/AdwaitaSans-Bold.ttf"),
    // Zed default monospace font (.ZedMono -> Lilex, SIL OFL 1.1, Latin + Cyrillic + ligatures)
    include_bytes!("../../assets/fonts/Lilex-Regular.ttf"),
    include_bytes!("../../assets/fonts/Lilex-Bold.ttf"),
    include_bytes!("../../assets/fonts/Lilex-Italic.ttf"),
    include_bytes!("../../assets/fonts/Lilex-BoldItalic.ttf"),
    // Adwaita Mono (SIL OFL 1.1, Latin + Cyrillic + box/powerline symbols)
    include_bytes!("../../assets/fonts/AdwaitaMono-Regular.ttf"),
    include_bytes!("../../assets/fonts/AdwaitaMono-Bold.ttf"),
    include_bytes!("../../assets/fonts/AdwaitaMono-Italic.ttf"),
    include_bytes!("../../assets/fonts/AdwaitaMono-BoldItalic.ttf"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum FontChoice {
    #[default]
    IbmPlexSans,
    Onest,
    AdwaitaSans,
}

impl FontChoice {
    pub const ALL: [FontChoice; 3] = [
        FontChoice::IbmPlexSans,
        FontChoice::Onest,
        FontChoice::AdwaitaSans,
    ];

    pub fn family(self) -> &'static str {
        match self {
            FontChoice::IbmPlexSans => "IBM Plex Sans",
            FontChoice::Onest => "Onest",
            FontChoice::AdwaitaSans => "Adwaita Sans",
        }
    }

    pub fn note(self) -> &'static str {
        match self {
            FontChoice::IbmPlexSans => "Zed default",
            FontChoice::Onest => "Bundled",
            FontChoice::AdwaitaSans => "Bundled",
        }
    }

    pub fn from_name(name: &str) -> Self {
        match name.trim() {
            "Onest" => FontChoice::Onest,
            "Adwaita Sans" => FontChoice::AdwaitaSans,
            "IBM Plex Sans" | ".ZedSans" => FontChoice::IbmPlexSans,
            _ => FontChoice::IbmPlexSans,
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

pub fn is_bundled_mono(family: &str) -> bool {
    BUNDLED_MONO_FAMILIES.contains(&family)
}

/// Registers bundled UI and monospace fonts with GPUI's text system before the first render.
pub fn install(cx: &mut App) {
    let fonts: Vec<Cow<'static, [u8]>> = FACES.iter().map(|bytes| Cow::Borrowed(*bytes)).collect();
    if let Err(err) = cx.text_system().add_fonts(fonts) {
        tracing::warn!(%err, "failed to register bundled fonts");
    }
}

const MONO_CANDIDATES: &[&str] = &[
    "Lilex",
    "Adwaita Mono",
    "Zed Mono",
    "JetBrains Mono",
    "JetBrainsMono Nerd Font Mono",
    "Cascadia Mono",
    "Fira Code",
    "Iosevka",
    "MesloLGS Nerd Font Mono",
    "MesloLGM Nerd Font Mono",
    "FantasqueSansM Nerd Font Mono",
    "Hack",
    "Source Code Pro",
    "DejaVu Sans Mono",
    "Liberation Mono",
    "Consolas",
    "monospace",
];

/// Returns bundled and installed monospace font families curated for crisp code rendering.
pub fn available_mono_families(cx: &App) -> Vec<SharedString> {
    let installed = cx.text_system().all_font_names();
    let mut found: Vec<SharedString> = Vec::new();
    for candidate in MONO_CANDIDATES {
        if (is_bundled_mono(candidate) || installed.iter().any(|n| n == candidate))
            && !found.iter().any(|f| f.as_ref() == *candidate)
        {
            found.push(SharedString::from((*candidate).to_owned()));
        }
    }
    if found.is_empty() {
        found.push(SharedString::from("Lilex"));
    }
    found
}

/// Picks the requested monospace family (resolving Zed's `.ZedMono` alias to `Lilex`),
/// falling back to the bundled `Lilex` typeface.
pub fn detect_mono_family(cx: &App, preferred: &str) -> SharedString {
    let normalized = match preferred.trim() {
        ".ZedMono" => "Lilex",
        other => other,
    };
    let installed = cx.text_system().all_font_names();
    if !normalized.is_empty()
        && normalized != "monospace"
        && (is_bundled_mono(normalized) || installed.iter().any(|n| n == normalized))
    {
        return SharedString::from(normalized.to_owned());
    }
    for candidate in MONO_CANDIDATES {
        if is_bundled_mono(candidate) || installed.iter().any(|name| name == candidate) {
            return SharedString::from((*candidate).to_owned());
        }
    }
    SharedString::from("Lilex")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_font_faces_are_valid_truetype() {
        assert_eq!(FACES.len(), 20);
        for bytes in FACES {
            assert!(bytes.len() > 50_000, "unexpectedly small font payload: {}", bytes.len());
            assert_eq!(&bytes[0..4], &[0x00, 0x01, 0x00, 0x00]);
        }
    }

    #[test]
    fn font_choice_resolves_zed_alias_and_bundled_names() {
        assert_eq!(FontChoice::from_name("IBM Plex Sans"), FontChoice::IbmPlexSans);
        assert_eq!(FontChoice::from_name(".ZedSans"), FontChoice::IbmPlexSans);
        assert_eq!(FontChoice::from_name("Onest"), FontChoice::Onest);
        assert_eq!(FontChoice::from_name("Adwaita Sans"), FontChoice::AdwaitaSans);
        assert_eq!(FontChoice::from_name("Unknown"), FontChoice::IbmPlexSans);
        assert!(is_bundled_mono("Lilex"));
        assert!(is_bundled_mono("Adwaita Mono"));
        assert!(!is_bundled_mono("Consolas"));
    }
}
