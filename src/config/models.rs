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
    pub recent_projects: Vec<HostPath>,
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
    #[serde(default)]
    pub extra_build_args: Vec<String>,
}
