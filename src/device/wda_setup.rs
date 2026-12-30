//! Downloads the latest official `appium/WebDriverAgent` runner archive from GitHub,
//! repacks it into a clean `.ipa` (stripping `.dSYM` and enforcing zip-slip safety),
//! signs it with the IDE's active signing engine (`CZsign` or `zsign`), and installs it.

use std::io::{self, Write};
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;

use serde_json::Value;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::config::models::{ProvisioningProfileInfo, SigningBackend, SigningIdentity};
use crate::config::secrets::SecretStore;
use crate::device::manager::DeviceManager;
use crate::error::{KyoError, KyoResult};
use crate::signing::engine::{PatchOptions, SigningEngine};
use crate::types::{DeviceId, HostPath};

const WDA_RELEASES_API: &str =
    "https://api.github.com/repos/appium/WebDriverAgent/releases/latest";
const WDA_ASSET_NAME: &str = "WebDriverAgentRunner-Runner.zip";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WdaReleaseInfo {
    pub tag: String,
    pub asset_name: String,
    pub download_url: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct WdaInstallResult {
    pub tag: String,
    pub bundle_id: String,
    pub backend: SigningBackend,
}

/// Parses GitHub's `/releases/latest` JSON payload for `WebDriverAgentRunner-Runner.zip`.
pub fn parse_latest_wda_release(body: &str) -> KyoResult<WdaReleaseInfo> {
    let val: Value = serde_json::from_str(body).map_err(|e| KyoError::Device {
        code: "WDA_RELEASE_JSON",
        udid: None,
        message: format!("Invalid GitHub release JSON: {e}"),
    })?;
    let tag = val
        .get("tag_name")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| KyoError::Device {
            code: "WDA_RELEASE_INVALID",
            udid: None,
            message: "GitHub release is missing tag_name.".to_owned(),
        })?
        .to_owned();
    let assets = val
        .get("assets")
        .and_then(Value::as_array)
        .ok_or_else(|| KyoError::Device {
            code: "WDA_RELEASE_INVALID",
            udid: None,
            message: "GitHub release is missing assets list.".to_owned(),
        })?;
    let asset = assets
        .iter()
        .find(|a| a.get("name").and_then(Value::as_str) == Some(WDA_ASSET_NAME))
        .ok_or_else(|| KyoError::Device {
            code: "WDA_ASSET_MISSING",
            udid: None,
            message: format!("Release {tag} does not include {WDA_ASSET_NAME}."),
        })?;
    let download_url = asset
        .get("browser_download_url")
        .and_then(Value::as_str)
        .filter(|u| u.starts_with("https://"))
        .ok_or_else(|| KyoError::Device {
            code: "WDA_BAD_URL",
            udid: None,
            message: format!("Release asset {WDA_ASSET_NAME} has invalid URL."),
        })?
        .to_owned();
    let size_bytes = asset.get("size").and_then(Value::as_u64).unwrap_or(0);
    Ok(WdaReleaseInfo {
        tag,
        asset_name: WDA_ASSET_NAME.to_owned(),
        download_url,
        size_bytes,
    })
}

/// Picks a safe WDA bundle ID matching `profile` that will not overwrite another app.
///
/// Wildcard profiles (`TEAM.*` or `TEAM.prefix.*`) get a dedicated `.wda` bundle ID.
/// Explicit non-wildcard profiles are rejected unless their App ID already identifies WDA,
/// because iOS requires an exact match and installing under an existing app's ID would overwrite it.
pub fn choose_wda_bundle_id(profile: &ProvisioningProfileInfo) -> KyoResult<String> {
    let raw = profile.app_id_pattern.trim();
    let suffix = if let Some(rest) = raw.strip_prefix(&format!("{}.", profile.team_id)) {
        rest
    } else if let Some((_, rest)) = raw.split_once('.') {
        rest
    } else {
        raw
    };
    if suffix.is_empty() || suffix == "*" {
        return Ok("com.kyoide.WebDriverAgentRunner.wda".to_owned());
    }
    if let Some(prefix) = suffix.strip_suffix(".*") {
        if prefix.is_empty() {
            return Ok("com.kyoide.WebDriverAgentRunner.wda".to_owned());
        }
        return Ok(format!("{prefix}.wda"));
    }
    let lower = suffix.to_ascii_lowercase();
    if lower.contains("wda") || lower.contains("webdriveragent") {
        return Ok(suffix.to_owned());
    }
    Err(KyoError::Signing {
        code: "WDA_EXPLICIT_PROFILE_CONFLICT",
        message: format!(
            "Profile '{}' is locked to explicit Bundle ID '{suffix}' (not wildcard). Installing WDA with it would overwrite that app on your iPhone, and iOS rejects '{suffix}.wda' under a non-wildcard profile. Import a wildcard profile (TEAM.*) or a dedicated *.wda profile.",
            profile.name
        ),
    })
}

fn is_safe_archive_path(name: &str) -> bool {
    if name.is_empty() || name.starts_with('/') || name.starts_with('\\') || name.contains('\0') {
        return false;
    }
    !name
        .split(['/', '\\'])
        .any(|seg| seg == ".." || seg.contains(':'))
}

/// Repacks `WebDriverAgentRunner-Runner.zip` into an unsigned `.ipa` under `Payload/`.
/// Strips `.dSYM` bundles and enforces zip-slip and symlink safety checks.
pub fn repack_wda_zip_to_ipa(runner_zip: &Path, output_ipa: &Path) -> KyoResult<()> {
    let src_file = std::fs::File::open(runner_zip)?;
    let mut archive = ZipArchive::new(src_file).map_err(|e| KyoError::Signing {
        code: "WDA_ZIP_INVALID",
        message: format!("Failed to open {WDA_ASSET_NAME}: {e}"),
    })?;
    if let Some(parent) = output_ipa.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let dst_file = std::fs::File::create(output_ipa)?;
    let mut writer = ZipWriter::new(dst_file);
    let mut saw_app = false;

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| KyoError::Signing {
            code: "WDA_ZIP_READ",
            message: e.to_string(),
        })?;
        let name = entry.name().replace('\\', "/");
        if !is_safe_archive_path(&name) {
            return Err(KyoError::UnsafePath {
                code: "WDA_ZIP_SLIP",
                path: name,
            });
        }
        // Skip symlinks and debug symbol bundles.
        if entry.is_symlink() || name.contains(".dSYM/") || name.ends_with(".dSYM") {
            continue;
        }
        if name.starts_with("WebDriverAgentRunner-Runner.app/") {
            saw_app = true;
        }
        let target_name = if name.starts_with("Payload/") {
            name.clone()
        } else {
            format!("Payload/{name}")
        };
        let mut opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        if let Some(mode) = entry.unix_mode() {
            opts = opts.unix_permissions(mode);
        }
        if entry.is_dir() || target_name.ends_with('/') {
            writer
                .add_directory(target_name, opts)
                .map_err(|e| KyoError::Signing {
                    code: "WDA_IPA_WRITE",
                    message: e.to_string(),
                })?;
        } else {
            writer
                .start_file(target_name, opts)
                .map_err(|e| KyoError::Signing {
                    code: "WDA_IPA_WRITE",
                    message: e.to_string(),
                })?;
            io::copy(&mut entry, &mut writer)?;
        }
    }

    let mut out = writer.finish().map_err(|e| KyoError::Signing {
        code: "WDA_IPA_FINISH",
        message: e.to_string(),
    })?;
    out.flush()?;
    if !saw_app {
        let _ = std::fs::remove_file(output_ipa);
        return Err(KyoError::Signing {
            code: "WDA_APP_MISSING",
            message: format!("{WDA_ASSET_NAME} did not contain WebDriverAgentRunner-Runner.app"),
        });
    }
    Ok(())
}

/// Downloads the latest WebDriverAgent runner, packs it into an `.ipa`, signs it with
/// the selected identity/profile using `signing_engine`, and installs it on `udid`.
#[allow(clippy::too_many_arguments)]
pub async fn download_sign_and_install_wda(
    udid: DeviceId,
    identity: SigningIdentity,
    profile: ProvisioningProfileInfo,
    backend: SigningBackend,
    signing_engine: Arc<dyn SigningEngine>,
    secret_store: Arc<dyn SecretStore>,
    device_manager: Arc<dyn DeviceManager>,
    status_tx: flume::Sender<String>,
    cancel: CancellationToken,
) -> KyoResult<WdaInstallResult> {
    let report = |msg: String| {
        let _ = status_tx.try_send(msg);
    };

    // Validate profile safety BEFORE downloading/signing so we never overwrite another app.
    let bundle_override = choose_wda_bundle_id(&profile)?;

    report("Checking installed apps for Bundle ID conflicts...".to_owned());
    if let Ok(installed) =
        crate::device::commands::list_installed_apps(&udid, cancel.clone()).await
        && let Some(conflict) = installed.iter().find(|app| {
            app.bundle_id.eq_ignore_ascii_case(&bundle_override)
                && !app.name.to_ascii_lowercase().contains("webdriveragent")
                && !app.name.to_ascii_lowercase().contains("wda")
        })
    {
        return Err(KyoError::Signing {
            code: "WDA_BUNDLE_ID_IN_USE",
            message: format!(
                "Refusing to overwrite installed app '{}' ({}). Use a wildcard profile or a dedicated *.wda Bundle ID.",
                conflict.name, conflict.bundle_id
            ),
        });
    }

    report("Fetching latest WebDriverAgent release...".to_owned());
    let release_json = tokio::select! {
        _ = cancel.cancelled() => return Err(KyoError::Cancelled),
        out = Command::new("curl")
            .args([
                "-fsSL",
                "--connect-timeout",
                "15",
                "-H",
                "Accept: application/vnd.github+json",
                "-H",
                "User-Agent: KyoIDE",
                WDA_RELEASES_API,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output() => {
            let out = out.map_err(|e| KyoError::Device {
                code: "WDA_CURL_SPAWN",
                udid: Some(udid.as_str().to_owned()),
                message: format!("curl failed: {e}"),
            })?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr);
                return Err(KyoError::Device {
                    code: "WDA_RELEASE_FETCH",
                    udid: Some(udid.as_str().to_owned()),
                    message: format!("GitHub API failed ({}): {}", out.status, stderr.trim()),
                });
            }
            String::from_utf8_lossy(&out.stdout).into_owned()
        }
    };

    let release = parse_latest_wda_release(&release_json)?;
    let size_mb = release.size_bytes as f64 / (1024.0 * 1024.0);
    report(format!("Downloading {} ({size_mb:.1} MB)...", release.tag));

    let work = tempfile::Builder::new()
        .prefix("kyoide-wda-")
        .tempdir()?;
    let zip_path = work.path().join(WDA_ASSET_NAME);
    let unsigned_ipa = work.path().join("WDA-unsigned.ipa");
    let signed_ipa = work.path().join("WDA-signed.ipa");

    tokio::select! {
        _ = cancel.cancelled() => return Err(KyoError::Cancelled),
        out = Command::new("curl")
            .args([
                "-fsSL",
                "--retry",
                "3",
                "--connect-timeout",
                "15",
                "-o",
                zip_path.to_string_lossy().as_ref(),
                &release.download_url,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output() => {
            let out = out.map_err(|e| KyoError::Device {
                code: "WDA_CURL_SPAWN",
                udid: Some(udid.as_str().to_owned()),
                message: format!("curl failed: {e}"),
            })?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr);
                return Err(KyoError::Device {
                    code: "WDA_DOWNLOAD_FAILED",
                    udid: Some(udid.as_str().to_owned()),
                    message: format!("Download failed ({}): {}", out.status, stderr.trim()),
                });
            }
        }
    }

    report("Packing WebDriverAgent .ipa...".to_owned());
    let z_src = zip_path.clone();
    let u_dst = unsigned_ipa.clone();
    tokio::task::spawn_blocking(move || repack_wda_zip_to_ipa(&z_src, &u_dst))
        .await
        .map_err(|e| KyoError::Device {
            code: "WDA_PACK_JOIN",
            udid: Some(udid.as_str().to_owned()),
            message: e.to_string(),
        })??;

    let secret_key = format!("cert:{}", identity.id.0);
    let password = secret_store
        .get_secret(&secret_key)?
        .unwrap_or_else(|| zeroize::Zeroizing::new(String::new()));

    let patch_opts = PatchOptions {
        bundle_id: Some(bundle_override),
        display_name: Some("WebDriverAgent (WDA)".to_owned()),
        force_resign: true,
        ..PatchOptions::default()
    };

    report(format!("Signing with {}...", backend.label()));
    let signed = signing_engine
        .sign_and_patch(
            &HostPath(unsigned_ipa),
            &HostPath(signed_ipa),
            &identity,
            &password,
            &profile,
            &patch_opts,
            cancel.clone(),
        )
        .await?;

    report("Installing WebDriverAgent to iPhone...".to_owned());
    let (prog_tx, _prog_rx) = flume::bounded(16);
    device_manager
        .install_ipa(&udid, &signed.ipa_path, prog_tx, cancel)
        .await?;

    Ok(WdaInstallResult {
        tag: release.tag,
        bundle_id: signed.effective_bundle_id,
        backend,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use uuid::Uuid;
    use crate::types::ProfileId;

    fn sample_profile(team: &str, pattern: &str, wildcard: bool) -> ProvisioningProfileInfo {
        ProvisioningProfileInfo {
            id: ProfileId(Uuid::new_v4()),
            path: HostPath(std::path::PathBuf::from("/tmp/p.mobileprovision")),
            name: "Dev".to_owned(),
            uuid: "u".to_owned(),
            team_id: team.to_owned(),
            app_id_pattern: pattern.to_owned(),
            is_wildcard: wildcard,
            expires_at: Utc::now(),
            provisioned_udids: vec![],
            has_get_task_allow: true,
            entitlements_xml: String::new(),
        }
    }

    #[test]
    fn parses_latest_wda_release_json() {
        let json = r#"{
            "tag_name": "v16.15.3",
            "assets": [
                {"name": "WebDriverAgentRunner-Build-Sim-arm64.zip", "size": 100, "browser_download_url": "https://example.com/sim.zip"},
                {"name": "WebDriverAgentRunner-Runner.zip", "size": 1145983, "browser_download_url": "https://github.com/appium/WebDriverAgent/releases/download/v16.15.3/WebDriverAgentRunner-Runner.zip"}
            ]
        }"#;
        let info = parse_latest_wda_release(json).expect("valid release json");
        assert_eq!(info.tag, "v16.15.3");
        assert_eq!(info.size_bytes, 1_145_983);
        assert!(info.download_url.ends_with("WebDriverAgentRunner-Runner.zip"));
    }

    #[test]
    fn chooses_bundle_id_matching_profile_pattern() {
        assert_eq!(
            choose_wda_bundle_id(&sample_profile("ABC123", "ABC123.*", true)).expect("wildcard"),
            "com.kyoide.WebDriverAgentRunner.wda"
        );
        assert_eq!(
            choose_wda_bundle_id(&sample_profile("ABC123", "ABC123.com.kyo.*", true))
                .expect("prefix wildcard"),
            "com.kyo.wda"
        );
        assert_eq!(
            choose_wda_bundle_id(&sample_profile("ABC123", "ABC123.com.kyo.wda", false))
                .expect("explicit wda"),
            "com.kyo.wda"
        );
        let err = choose_wda_bundle_id(&sample_profile(
            "4ZC4RHJZ3G",
            "4ZC4RHJZ3G.app.garnet8366.jade4946",
            false,
        ))
        .expect_err("explicit non-wda profile must be rejected");
        assert!(err.to_string().contains("WDA_EXPLICIT_PROFILE_CONFLICT"));
    }

    #[test]
    fn repacks_runner_zip_into_payload_and_strips_dsym() {
        let dir = tempfile::tempdir().expect("tempdir");
        let src = dir.path().join("runner.zip");
        let dst = dir.path().join("out.ipa");
        {
            let f = std::fs::File::create(&src).expect("create zip");
            let mut zw = ZipWriter::new(f);
            let opts = SimpleFileOptions::default();
            zw.start_file("WebDriverAgentRunner-Runner.app/Info.plist", opts)
                .expect("start plist");
            zw.write_all(b"<plist/>").expect("write plist");
            zw.start_file(
                "WebDriverAgentRunner-Runner.app/PlugIns/WebDriverAgentRunner.xctest.dSYM/Contents/Info.plist",
                opts,
            )
            .expect("start dsym");
            zw.write_all(b"debug").expect("write dsym");
            zw.finish().expect("finish zip");
        }
        repack_wda_zip_to_ipa(&src, &dst).expect("repack");
        let out_file = std::fs::File::open(&dst).expect("open ipa");
        let mut zr = ZipArchive::new(out_file).expect("read ipa");
        let names: Vec<String> = (0..zr.len())
            .map(|i| zr.by_index(i).expect("entry").name().to_owned())
            .collect();
        assert_eq!(
            names,
            vec!["Payload/WebDriverAgentRunner-Runner.app/Info.plist".to_owned()]
        );
    }
}
