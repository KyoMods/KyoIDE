use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use crate::config::models::{ProvisioningProfileInfo, SigningIdentity};
use crate::error::{KyoError, KyoResult};
use crate::signing::engine::{PatchOptions, SignedArtifact, SigningEngine};
use crate::signing::ipa_archive::read_info_plist_bytes;
use crate::signing::plist_patcher::parse_info_plist;
use crate::signing::provisioning::parse_mobileprovision;
use crate::types::HostPath;

/// Native subprocess wrapper around `zsign` / `zsign.exe` (v1.1.1 flags verified
/// against `reference/zsign_help.txt`). Always executes on the host OS.
pub struct ZsignEngine {
    configured_path: Option<HostPath>,
}

impl Default for ZsignEngine {
    fn default() -> Self {
        Self::new(None)
    }
}

impl ZsignEngine {
    pub fn new(configured_path: Option<HostPath>) -> Self {
        Self { configured_path }
    }

    pub fn has_configured_override(&self) -> bool {
        self.configured_path
            .as_ref()
            .is_some_and(|p| p.as_path().exists())
    }

    fn resolve_binary(&self) -> KyoResult<std::path::PathBuf> {
        if let Some(p) = &self.configured_path
            && p.as_path().exists()
        {
            return Ok(p.as_path().to_path_buf());
        }
        #[cfg(windows)]
        if let Ok(p) = which::which("zsign.exe") {
            return Ok(p);
        }
        which::which("zsign").map_err(|_| KyoError::Signing {
            code: "ZSIGN_NOT_FOUND",
            message: "zsign binary not found. Set its path in Settings or install it in PATH."
                .to_owned(),
        })
    }

    /// Builds argv for `zsign` along with secret argument indices (never logged).
    pub fn build_args(
        input_path: &HostPath,
        output_ipa: &HostPath,
        identity: &SigningIdentity,
        p12_password: &Zeroizing<String>,
        profile: &ProvisioningProfileInfo,
        options: &PatchOptions,
    ) -> (Vec<String>, Vec<usize>) {
        let mut args = Vec::new();
        let mut secret_indices = Vec::new();

        args.push("-k".to_owned());
        args.push(identity.p12_path.to_lossy_string());

        if !p12_password.is_empty() {
            args.push("-p".to_owned());
            secret_indices.push(args.len());
            args.push(p12_password.as_str().to_owned());
        }

        args.push("-m".to_owned());
        args.push(profile.path.to_lossy_string());

        args.push("-z".to_owned());
        args.push(options.zip_level.min(9).to_string());

        if options.force_resign {
            args.push("-f".to_owned());
        }
        if let Some(bid) = options.bundle_id.as_deref().filter(|s| !s.trim().is_empty()) {
            args.push("-b".to_owned());
            args.push(bid.trim().to_owned());
        }
        if let Some(name) = options
            .display_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            args.push("-n".to_owned());
            args.push(name.trim().to_owned());
        }
        if let Some(ver) = options
            .bundle_version
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            args.push("-r".to_owned());
            args.push(ver.trim().to_owned());
        }
        if let Some(ent) = &options.custom_entitlements {
            args.push("-e".to_owned());
            args.push(ent.to_lossy_string());
        }

        // zsign v1.1.1 supports repeatable `-l` flags for multiple dylib injections.
        let any_weak = options.inject_dylibs.iter().any(|d| d.weak_load);
        if any_weak {
            args.push("-w".to_owned());
        }
        for inj in &options.inject_dylibs {
            args.push("-l".to_owned());
            args.push(inj.dylib_path.to_lossy_string());
        }

        args.push("-o".to_owned());
        args.push(output_ipa.to_lossy_string());
        args.push(input_path.to_lossy_string());

        (args, secret_indices)
    }
}

#[async_trait]
impl SigningEngine for ZsignEngine {
    async fn inspect_profile(&self, path: &HostPath) -> KyoResult<ProvisioningProfileInfo> {
        let bytes = tokio::fs::read(path.as_path()).await?;
        parse_mobileprovision(path.clone(), &bytes)
    }

    async fn validate_signing_pair(
        &self,
        identity: &SigningIdentity,
        _p12_password: &Zeroizing<String>,
        profile: &ProvisioningProfileInfo,
        target_udid: Option<&str>,
    ) -> KyoResult<Vec<String>> {
        let mut warnings = Vec::new();
        if !identity.p12_path.as_path().exists() {
            return Err(KyoError::Signing {
                code: "SIGN_P12_MISSING",
                message: format!("Missing .p12 file: {}", identity.p12_path.to_lossy_string()),
            });
        }
        if !profile.path.as_path().exists() {
            return Err(KyoError::Signing {
                code: "SIGN_PROV_MISSING",
                message: format!(
                    "Missing .mobileprovision file: {}",
                    profile.path.to_lossy_string()
                ),
            });
        }
        let now = Utc::now();
        if profile.expires_at < now {
            return Err(KyoError::Signing {
                code: "SIGN_PROV_EXPIRED",
                message: format!("Provisioning profile '{}' expired on {}", profile.name, profile.expires_at),
            });
        }
        if (profile.expires_at - now).num_days() <= 7 {
            warnings.push(format!(
                "Profile '{}' expires within {} day(s)",
                profile.name,
                (profile.expires_at - now).num_days().max(0)
            ));
        }
        if let Some(udid) = target_udid
            && !profile.provisioned_udids.is_empty()
            && !profile.provisioned_udids.iter().any(|u| u.eq_ignore_ascii_case(udid))
        {
            warnings.push(format!(
                "Device {udid} is not listed in provisioning profile '{}'",
                profile.name
            ));
        }
        Ok(warnings)
    }

    async fn sign_and_patch(
        &self,
        input_path: &HostPath,
        output_ipa: &HostPath,
        identity: &SigningIdentity,
        p12_password: &Zeroizing<String>,
        profile: &ProvisioningProfileInfo,
        options: &PatchOptions,
        cancel: CancellationToken,
    ) -> KyoResult<SignedArtifact> {
        let bin = self.resolve_binary()?;
        if let Some(parent) = output_ipa.as_path().parent() {
            tokio::fs::create_dir_all(parent).await?;
        }

        let (args, _secret_indices) =
            Self::build_args(input_path, output_ipa, identity, p12_password, profile, options);

        let mut cmd = Command::new(&bin);
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }

        // Security debt note (documented in ARCHITECTURE.md §8.3):
        // CLI `-p` is briefly visible in /proc/<pid>/cmdline. A future v2 C++ FFI
        // wrapper around libzsign removes argv password exposure completely.
        let output = tokio::select! {
            _ = cancel.cancelled() => return Err(KyoError::Cancelled),
            res = tokio::time::timeout(Duration::from_secs(120), cmd.output()) => match res {
                Ok(Ok(out)) => out,
                Ok(Err(e)) => return Err(KyoError::Signing {
                    code: "ZSIGN_SPAWN_FAILED",
                    message: e.to_string(),
                }),
                Err(_) => return Err(KyoError::Signing {
                    code: "ZSIGN_TIMEOUT",
                    message: "zsign timed out after 120s".to_owned(),
                }),
            }
        };

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);
            return Err(KyoError::Signing {
                code: "ZSIGN_FAILED",
                message: format!(
                    "exit {:?}: {}{}",
                    output.status.code(),
                    stderr.trim(),
                    if stderr.trim().is_empty() { stdout.trim() } else { "" }
                ),
            });
        }

        let (mut effective_bundle_id, mut effective_display_name) =
            match read_info_plist_bytes(output_ipa)
                .and_then(|bytes| parse_info_plist(&bytes))
            {
                Ok(meta) => (meta.bundle_id, meta.display_name),
                Err(_) => (
                    options.bundle_id.clone().unwrap_or_default(),
                    options.display_name.clone().unwrap_or_default(),
                ),
            };
        if let Some(bid) = &options.bundle_id {
            effective_bundle_id = bid.clone();
        }
        if let Some(name) = &options.display_name {
            effective_display_name = name.clone();
        }

        Ok(SignedArtifact {
            ipa_path: output_ipa.clone(),
            effective_bundle_id,
            effective_display_name,
            injected_dylibs: options
                .inject_dylibs
                .iter()
                .map(|d| {
                    d.target_name.clone().unwrap_or_else(|| {
                        d.dylib_path
                            .as_path()
                            .file_name()
                            .map(|s| s.to_string_lossy().into_owned())
                            .unwrap_or_default()
                    })
                })
                .collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use uuid::Uuid;
    use crate::signing::engine::DylibInjection;
    use crate::types::{CertId, ProfileId};

    #[test]
    fn builds_zsign_args_with_redacted_password_index() {
        let id = SigningIdentity {
            id: CertId(Uuid::new_v4()),
            display_name: "Dev".to_owned(),
            p12_path: HostPath(PathBuf::from("/tmp/dev.p12")),
            team_id: None,
            expires_at: None,
        };
        let prof = ProvisioningProfileInfo {
            id: ProfileId(Uuid::new_v4()),
            path: HostPath(PathBuf::from("/tmp/dev.mobileprovision")),
            name: "Dev".to_owned(),
            uuid: "u".to_owned(),
            team_id: "T".to_owned(),
            app_id_pattern: "T.*".to_owned(),
            is_wildcard: true,
            expires_at: Utc::now(),
            provisioned_udids: vec![],
            has_get_task_allow: true,
            entitlements_xml: String::new(),
        };
        let opts = PatchOptions {
            bundle_id: Some("com.kyo.demo".to_owned()),
            inject_dylibs: vec![DylibInjection {
                dylib_path: HostPath(PathBuf::from("/tmp/tweak.dylib")),
                weak_load: true,
                target_name: None,
            }],
            ..PatchOptions::default()
        };
        let pwd = Zeroizing::new("secret123".to_owned());
        let (args, secret_idx) = ZsignEngine::build_args(
            &HostPath(PathBuf::from("/tmp/in.ipa")),
            &HostPath(PathBuf::from("/tmp/out.ipa")),
            &id,
            &pwd,
            &prof,
            &opts,
        );
        assert_eq!(secret_idx.len(), 1);
        assert_eq!(args[secret_idx[0]], "secret123");
        assert!(args.contains(&"-w".to_owned()));
        assert!(args.contains(&"-l".to_owned()));
        assert!(args.contains(&"-b".to_owned()));
    }
}
