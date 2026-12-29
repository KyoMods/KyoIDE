use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use async_trait::async_trait;

use crate::build::backend::{BuildArtifact, BuildBackend, BuildContext, BuildRequest};
use crate::error::{KyoError, KyoResult};
use crate::signing::ipa_archive::pack_app_bundle_to_ipa;
use crate::types::{BuildConfiguration, BuildPhase, BuildProfile, HostPath, VmPath};
use crate::vm::controller::VmLifecycleState;
use crate::vm::ssh_client::shell_quote;

/// Full Xcode build backend executed over SSH inside the headless Anathema macOS 27 VM.
/// Pulls the unsigned `.app` back to the host, packs an unsigned `.ipa`, and delegates
/// signing/deploy to host `zsign` + `idevice`.
pub struct AnathemaVmBackend;

impl Default for AnathemaVmBackend {
    fn default() -> Self {
        Self
    }
}

impl AnathemaVmBackend {
    pub fn new() -> Self {
        Self
    }

    fn find_xcode_container(root: &Path) -> Option<(Option<&'static str>, String)> {
        let entries = fs::read_dir(root).ok()?;
        let mut proj = None;
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with(".xcworkspace") {
                return Some((Some("-workspace"), name));
            }
            if name.ends_with(".xcodeproj") && proj.is_none() {
                proj = Some((Some("-project"), name));
            }
        }
        if proj.is_some() {
            return proj;
        }
        // SwiftPM apps created with xtool can be built directly by xcodebuild inside Anathema VM.
        if root.join("Package.swift").exists() {
            return Some((None, "Package.swift".to_owned()));
        }
        None
    }
}

#[async_trait]
impl BuildBackend for AnathemaVmBackend {
    fn profile(&self) -> BuildProfile {
        BuildProfile::AnathemaVm
    }

    fn display_name(&self) -> &'static str {
        "Anathema VM (Xcode)"
    }

    async fn check_ready(&self, ctx: &BuildContext<'_>, req: &BuildRequest) -> KyoResult<()> {
        let _ = ctx.vm.probe_kvm(ctx.cancel.clone()).await?;
        if Self::find_xcode_container(req.manifest.root.as_path()).is_none() {
            return Err(KyoError::Build {
                code: "XCODE_NO_PROJECT",
                message: "No .xcodeproj, .xcworkspace, or Package.swift found in project root.".to_owned(),
                exit_code: None,
            });
        }
        Ok(())
    }

    async fn build(&self, ctx: &BuildContext<'_>, req: &BuildRequest) -> KyoResult<BuildArtifact> {
        let _ = ctx.phase_tx.send_async(BuildPhase::EnsuringVm).await;
        let (state_tx, _state_rx) = flume::bounded::<VmLifecycleState>(16);
        ctx.vm
            .ensure_running(ctx.log_tx.clone(), state_tx, ctx.cancel.clone())
            .await?;

        let _ = ctx.phase_tx.send_async(BuildPhase::SyncingProjectToVm).await;
        let guest_root = ctx
            .vm
            .sync_project_to_guest(&req.manifest.root, &req.manifest.name, ctx.cancel.clone())
            .await?;

        let (container_flag, container_name) =
            Self::find_xcode_container(req.manifest.root.as_path()).ok_or_else(|| {
                KyoError::Build {
                    code: "XCODE_NO_PROJECT",
                    message: "No .xcodeproj, .xcworkspace, or Package.swift found in project root.".to_owned(),
                    exit_code: None,
                }
            })?;

        let configuration = match req.configuration {
            BuildConfiguration::Debug => "Debug",
            BuildConfiguration::Release => "Release",
        };
        let scheme = req
            .target
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&req.manifest.name);
        let guest_out = VmPath(format!(
            "{}/.kyoide_build",
            guest_root.as_str().trim_end_matches('/')
        ));

        let env = BTreeMap::new();
        if req.manifest.root.join("Podfile").as_path().exists() {
            let pod_out = ctx
                .vm
                .exec_streaming("pod install", Some(&guest_root), &env, ctx.log_tx.clone(), ctx.cancel.clone())
                .await?;
            if pod_out.exit_code != 0 {
                return Err(KyoError::Build {
                    code: "POD_INSTALL_FAILED",
                    message: format!("pod install exited with code {}", pod_out.exit_code),
                    exit_code: Some(pod_out.exit_code),
                });
            }
        }

        let container_arg = match container_flag {
            Some(flag) => format!("{flag} {} ", shell_quote(&container_name)),
            None => String::new(),
        };
        let has_destination = req
            .extra_args
            .iter()
            .any(|a| a == "-destination" || a.starts_with("-destination="));
        let dest_arg = if has_destination {
            ""
        } else {
            "-destination 'generic/platform=iOS' "
        };
        let mut cmd = format!(
            "KYO_DEV_DIR=\"${{DEVELOPER_DIR:-$(xcode-select -p 2>/dev/null || echo /Applications/Xcode.app/Contents/Developer)}}\"; export DEVELOPER_DIR=\"$KYO_DEV_DIR\"; xcodebuild {container_arg}-scheme {} -configuration {configuration} -sdk iphoneos {dest_arg}CODE_SIGNING_REQUIRED=NO CODE_SIGNING_ALLOWED=NO CODE_SIGN_IDENTITY=\"\" CONFIGURATION_BUILD_DIR={} build",
            shell_quote(scheme),
            shell_quote(guest_out.as_str()),
        );
        for extra in &req.extra_args {
            cmd.push(' ');
            cmd.push_str(&shell_quote(extra));
        }

        let res = ctx
            .vm
            .exec_streaming(&cmd, Some(&guest_root), &env, ctx.log_tx.clone(), ctx.cancel.clone())
            .await?;
        if res.exit_code != 0 {
            let combined = format!("{}\n{}", res.stderr_tail, res.stdout_tail);
            let lower = combined.to_ascii_lowercase();
            if lower.contains("have not agreed to the xcode license")
                || lower.contains("xcodebuild -license")
            {
                return Err(KyoError::Build {
                    code: "XCODE_LICENSE_REQUIRED",
                    message: "Xcode license agreement required — open Anathema SSH to review and accept."
                        .to_owned(),
                    exit_code: Some(res.exit_code),
                });
            }
            let detail = combined
                .lines()
                .rev()
                .map(str::trim)
                .find(|l| {
                    l.contains("error:")
                        || l.contains("BUILD FAILED")
                        || l.starts_with("xcodebuild: error:")
                });
            let message = match detail {
                Some(line) => format!("xcodebuild exited with code {}: {line}", res.exit_code),
                None => format!("xcodebuild exited with code {}", res.exit_code),
            };
            return Err(KyoError::Build {
                code: "XCODEBUILD_FAILED",
                message,
                exit_code: Some(res.exit_code),
            });
        }

        let guest_app = VmPath(format!("{}/{}.app", guest_out.as_str(), scheme));
        fs::create_dir_all(req.output_dir.as_path())?;
        let local_app = HostPath(req.output_dir.as_path().join(format!("{scheme}.app")));
        ctx.vm
            .pull_artifact(&guest_app, &local_app, ctx.cancel.clone())
            .await?;

        let unsigned_ipa = req.output_dir.join(format!("{scheme}-unsigned.ipa"));
        pack_app_bundle_to_ipa(&local_app, &unsigned_ipa, 1)?;
        Ok(BuildArtifact::Ipa {
            path: unsigned_ipa,
            bundle_id: req.manifest.bundle_id.clone(),
        })
    }

    async fn clean(&self, ctx: &BuildContext<'_>, req: &BuildRequest) -> KyoResult<()> {
        let local_out = req.output_dir.as_path();
        if local_out.exists() {
            let _ = fs::remove_dir_all(local_out);
        }
        let _ = ctx;
        Ok(())
    }
}
