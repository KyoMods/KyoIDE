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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub schema_version: u32,
    pub theme: String,
    pub editor_font_family: String,
    pub editor_font_size: f32,
    pub tab_size: u8,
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
            theme: "kyo-dark".to_owned(),
            editor_font_family: "monospace".to_owned(),
            editor_font_size: 13.5,
            tab_size: 4,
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
    pub active_profile: BuildProfile,
    pub selected_cert_id: Option<CertId>,
    pub selected_profile_id: Option<ProfileId>,
    pub bundle_id_override: Option<String>,
    pub display_name_override: Option<String>,
    #[serde(default)]
    pub bazel_remote_in_vm: bool,
    #[serde(default)]
    pub bazel_target: Option<String>,
    pub extra_build_args: Vec<String>,
}
