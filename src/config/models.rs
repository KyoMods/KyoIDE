use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::types::{BuildProfile, CertId, HostPath, ProfileId};
use crate::vm::controller::AnathemaVmConfig;

/// Non-secret metadata for a `.p12` signing identity.
/// The password lives exclusively in `SecretStore` under key `cert:<id>`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SigningIdentity {
    pub id: CertId,
    pub display_name: String,
    pub p12_path: HostPath,
    pub team_id: Option<String>,
    pub expires_at: Option<DateTime<Utc>>,
}

/// Extracted metadata from a `.mobileprovision` CMS XML plist.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProvisioningProfileInfo {
    pub id: ProfileId,
    pub path: HostPath,
    pub name: String,
    pub uuid: String,
    pub team_id: String,
    pub app_id_pattern: String,
    pub is_wildcard: bool,
    pub expires_at: DateTime<Utc>,
    pub provisioned_udids: Vec<String>,
    pub has_get_task_allow: bool,
    pub entitlements_xml: String,
}

fn default_color_theme() -> String {
    "zed-one-dark".to_owned()
}

fn default_line_height() -> f32 {
    1.55
}

fn default_true() -> bool {
    true
}

fn default_wda_port() -> u16 {
    8100
}

fn default_mjpeg_port() -> u16 {
    9100
}

/// Transport used to reach WebDriverAgent on an iPhone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WdaTransport {
    #[default]
    Usb,
    Wifi,
}

impl WdaTransport {
    pub fn label(self) -> &'static str {
        match self {
            Self::Usb => "USB",
            Self::Wifi => "Wi-Fi",
        }
    }
}

/// Audio routing mode for embedded AirPlay (`uxplay`) screen mirroring.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AirPlayAudioMode {
    /// Play AirPlay audio on the PC/IDE with live A/V timestamp sync.
    #[default]
    Ide,
    /// Keep AirPlay session alive with the KyoIDE audio stream muted in-place.
    Mute,
    /// Disable AirPlay audio sink (`-as 0`) so mirroring runs video-only.
    Iphone,
}

impl AirPlayAudioMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ide => "IDE",
            Self::Mute => "Mute",
            Self::Iphone => "iPhone",
        }
    }
}

fn default_sidebar_width() -> f32 {
    244.0
}

fn default_bottom_panel_height() -> f32 {
    248.0
}

fn default_right_panel_width() -> f32 {
    348.0
}

fn default_stream_source() -> String {
    "wda".to_owned()
}

fn default_bottom_panel_tab() -> String {
    "build_log".to_owned()
}

fn default_wda_tab() -> String {
    "screen".to_owned()
}

/// Persisted IDE workspace layout and last session restored automatically on startup.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspaceSession {
    pub last_open_project: Option<HostPath>,
    pub open_tabs: Vec<HostPath>,
    pub active_tab: Option<HostPath>,
    pub split_tab: Option<HostPath>,
    pub sidebar_visible: bool,
    pub sidebar_width: f32,
    pub bottom_panel_visible: bool,
    pub bottom_panel_height: f32,
    pub bottom_panel_tab: String,
    pub right_panel_width: f32,
    pub wda_panel_open: bool,
    pub wda_tab: String,
    pub wda_stream_source: String,
    pub wda_auto_connect: bool,
    pub window_width: Option<f32>,
    pub window_height: Option<f32>,
    pub window_maximized: bool,
}

impl Default for WorkspaceSession {
    fn default() -> Self {
        Self {
            last_open_project: None,
            open_tabs: Vec::new(),
            active_tab: None,
            split_tab: None,
            sidebar_visible: true,
            sidebar_width: default_sidebar_width(),
            bottom_panel_visible: true,
            bottom_panel_height: default_bottom_panel_height(),
            bottom_panel_tab: default_bottom_panel_tab(),
            right_panel_width: default_right_panel_width(),
            wda_panel_open: false,
            wda_tab: default_wda_tab(),
            wda_stream_source: default_stream_source(),
            wda_auto_connect: false,
            window_width: None,
            window_height: None,
            window_maximized: false,
        }
    }
}

/// Selected IPA/app signing backend persisted in `config.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SigningBackend {
    #[cfg_attr(all(unix, feature = "czsign"), default)]
    Czsign,
    #[cfg_attr(not(all(unix, feature = "czsign")), default)]
    Zsign,
}

impl SigningBackend {
    pub fn label(self) -> &'static str {
        match self {
            Self::Czsign => "CZsign",
            Self::Zsign => "zsign",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub schema_version: u32,
    /// Legacy UI font family field kept for backward compatibility with older configs.
    pub theme: String,
    #[serde(default = "default_color_theme")]
    pub color_theme: String,
    pub editor_font_family: String,
    pub editor_font_size: f32,
    #[serde(default = "default_line_height")]
    pub editor_line_height: f32,
    pub tab_size: u8,
    #[serde(default = "default_true")]
    pub font_ligatures: bool,
    #[serde(default = "default_true")]
    pub show_indent_guides: bool,
    #[serde(default)]
    pub show_invisibles: bool,
    #[serde(default = "default_true")]
    pub inline_diagnostics: bool,
    #[serde(default = "default_true")]
    pub auto_close_pairs: bool,
    #[serde(default)]
    pub format_on_save: bool,
    #[serde(default = "default_true")]
    pub lsp_enabled: bool,
    #[serde(default)]
    pub lsp_overrides: BTreeMap<String, String>,
    #[serde(default)]
    pub signing_backend: SigningBackend,
    pub zsign_path: Option<HostPath>,
    pub wsl_distro_name: String,
    pub wsl_rootfs_dir: Option<HostPath>,
    pub xtool_binary: Option<String>,
    pub theos_path: Option<String>,
    pub bazel_binary: Option<String>,
    pub sourcekit_lsp_binary: Option<String>,
    pub vm: Option<AnathemaVmConfig>,
    pub default_profile: BuildProfile,
    pub identities: Vec<SigningIdentity>,
    pub profiles: Vec<ProvisioningProfileInfo>,
    #[serde(default)]
    pub selected_cert_id: Option<CertId>,
    #[serde(default)]
    pub selected_profile_id: Option<ProfileId>,
    #[serde(default)]
    pub signing_bundle_id_override: Option<String>,
    #[serde(default)]
    pub signing_display_name_override: Option<String>,
    #[serde(default)]
    pub wda_transport: WdaTransport,
    #[serde(default)]
    pub wda_wifi_host: Option<String>,
    #[serde(default = "default_wda_port")]
    pub wda_port: u16,
    #[serde(default = "default_mjpeg_port")]
    pub wda_mjpeg_port: u16,
    #[serde(default)]
    pub airplay_audio_mode: AirPlayAudioMode,
    #[serde(default)]
    pub session: WorkspaceSession,
    pub recent_projects: Vec<HostPath>,
}

impl AppConfig {
    /// Returns the currently selected signing identity, falling back to the first imported one.
    pub fn selected_identity(&self) -> Option<&SigningIdentity> {
        self.selected_cert_id
            .and_then(|id| self.identities.iter().find(|c| c.id == id))
            .or_else(|| self.identities.first())
    }

    /// Returns the currently selected provisioning profile, falling back to the first imported one.
    pub fn selected_profile(&self) -> Option<&ProvisioningProfileInfo> {
        self.selected_profile_id
            .and_then(|id| self.profiles.iter().find(|p| p.id == id))
            .or_else(|| self.profiles.first())
    }
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            schema_version: 1,
            theme: "IBM Plex Sans".to_owned(),
            color_theme: default_color_theme(),
            editor_font_family: "Lilex".to_owned(),
            editor_font_size: 14.0,
            editor_line_height: default_line_height(),
            tab_size: 4,
            font_ligatures: true,
            show_indent_guides: true,
            show_invisibles: false,
            inline_diagnostics: true,
            auto_close_pairs: true,
            format_on_save: false,
            lsp_enabled: true,
            lsp_overrides: BTreeMap::new(),
            signing_backend: SigningBackend::default(),
            zsign_path: None,
            wsl_distro_name: "KyoLinux".to_owned(),
            wsl_rootfs_dir: None,
            xtool_binary: None,
            theos_path: None,
            bazel_binary: None,
            sourcekit_lsp_binary: None,
            vm: None,
            default_profile: BuildProfile::Xtool,
            identities: Vec::new(),
            profiles: Vec::new(),
            selected_cert_id: None,
            selected_profile_id: None,
            signing_bundle_id_override: None,
            signing_display_name_override: None,
            wda_transport: WdaTransport::default(),
            wda_wifi_host: None,
            wda_port: default_wda_port(),
            wda_mjpeg_port: default_mjpeg_port(),
            airplay_audio_mode: AirPlayAudioMode::default(),
            session: WorkspaceSession::default(),
            recent_projects: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProjectConfig {
    #[serde(default)]
    pub active_profile: BuildProfile,
    pub selected_cert_id: Option<CertId>,
    pub selected_profile_id: Option<ProfileId>,
    pub bundle_id_override: Option<String>,
    pub display_name_override: Option<String>,
    #[serde(default)]
    pub bazel_remote_in_vm: bool,
    #[serde(default)]
    pub bazel_target: Option<String>,
    #[serde(default = "default_true")]
    pub theos_rootless: bool,
    #[serde(default)]
    pub theos_sideload: bool,
    #[serde(default)]
    pub theos_target_ipa: Option<String>,
    #[serde(default)]
    pub theos_weak_load: bool,
    #[serde(default)]
    pub extra_build_args: Vec<String>,
}
