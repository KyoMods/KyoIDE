use async_trait::async_trait;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

pub use crate::config::models::{ProvisioningProfileInfo, SigningIdentity};
use crate::error::KyoResult;
use crate::types::HostPath;

#[derive(Debug, Clone)]
pub struct DylibInjection {
    pub dylib_path: HostPath,
    /// `true` injects `LC_LOAD_WEAK_DYLIB` (`zsign -w`).
    pub weak_load: bool,
    pub target_name: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PatchOptions {
    pub bundle_id: Option<String>,
    pub display_name: Option<String>,
    pub bundle_version: Option<String>,
    pub custom_entitlements: Option<HostPath>,
    pub inject_dylibs: Vec<DylibInjection>,
    pub zip_level: u8,
    pub force_resign: bool,
}

impl Default for PatchOptions {
    fn default() -> Self {
        Self {
            bundle_id: None,
            display_name: None,
            bundle_version: None,
            custom_entitlements: None,
            inject_dylibs: Vec::new(),
            zip_level: 1,
            force_resign: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SignedArtifact {
    pub ipa_path: HostPath,
    pub effective_bundle_id: String,
    pub effective_display_name: String,
    pub injected_dylibs: Vec<String>,
}

/// Code-signing, Info.plist patching, and tweak `.dylib` injection contract.
/// On Windows this ALWAYS runs natively on the host (`zsign.exe`).
#[async_trait]
pub trait SigningEngine: Send + Sync {
    async fn inspect_profile(&self, path: &HostPath) -> KyoResult<ProvisioningProfileInfo>;

    async fn validate_signing_pair(
        &self,
        identity: &SigningIdentity,
        p12_password: &Zeroizing<String>,
        profile: &ProvisioningProfileInfo,
        target_udid: Option<&str>,
    ) -> KyoResult<Vec<String>>;

    #[allow(clippy::too_many_arguments)]
    async fn sign_and_patch(
        &self,
        input_path: &HostPath,
        output_ipa: &HostPath,
        identity: &SigningIdentity,
        p12_password: &Zeroizing<String>,
        profile: &ProvisioningProfileInfo,
        options: &PatchOptions,
        cancel: CancellationToken,
    ) -> KyoResult<SignedArtifact>;
}
