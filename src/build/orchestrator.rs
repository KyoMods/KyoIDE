use std::sync::Arc;
use std::time::Instant;

use tokio_util::sync::CancellationToken;

use crate::build::anathema_vm_backend::AnathemaVmBackend;
use crate::build::backend::{
    BuildArtifact, BuildBackend, BuildContext, BuildRequest, ParsedCompilerDiagnostic,
    TheosDeployMode,
};
use crate::build::bazel_backend::BazelBackend;
use crate::build::theos_backend::TheosBackend;
use crate::build::xtool_backend::XtoolBackend;
use crate::config::models::{ProvisioningProfileInfo, SigningIdentity};
use crate::config::secrets::SecretStore;
use crate::device::deb_deployer::{SshDebConfig, deploy_deb_over_ssh};
use crate::device::manager::{DeviceManager, InstallProgress};
use crate::error::{KyoError, KyoResult};
use crate::platform::environment::BuildEnvironment;
use crate::runtime::build_log_file::{
    BuildLogWriter, format_build_log_entry, global_build_log_path, project_build_log_path,
};
use crate::signing::engine::{DylibInjection, PatchOptions, SigningEngine};
use crate::types::{BuildPhase, BuildProfile, DeviceId, HostPath, LogEntry};
use crate::vm::controller::VmController;

pub struct RunPipelineRequest {
    pub build: BuildRequest,
    pub device_id: Option<DeviceId>,
    pub device_name: Option<String>,
    pub identity: Option<SigningIdentity>,
    pub profile: Option<ProvisioningProfileInfo>,
    pub patch_options: PatchOptions,
    pub jailbreak_ssh: Option<SshDebConfig>,
}

pub struct BuildOrchestrator {
    env: Arc<dyn BuildEnvironment>,
    vm: Arc<dyn VmController>,
    signer: Arc<dyn SigningEngine>,
    secrets: Arc<dyn SecretStore>,
    devices: Arc<dyn DeviceManager>,
    xtool: XtoolBackend,
    theos: TheosBackend,
    anathema: AnathemaVmBackend,
    bazel: BazelBackend,
}

impl BuildOrchestrator {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        env: Arc<dyn BuildEnvironment>,
        vm: Arc<dyn VmController>,
        signer: Arc<dyn SigningEngine>,
        secrets: Arc<dyn SecretStore>,
        devices: Arc<dyn DeviceManager>,
        xtool_binary: Option<String>,
        theos_path: Option<String>,
        bazel_binary: Option<String>,
    ) -> Self {
        Self {
            env,
            vm,
            signer,
            secrets,
            devices,
            xtool: XtoolBackend::new(xtool_binary),
            theos: TheosBackend::new(theos_path),
            anathema: AnathemaVmBackend::new(),
            bazel: BazelBackend::new(bazel_binary),
        }
    }

    fn backend_for(&self, profile: BuildProfile) -> KyoResult<&dyn BuildBackend> {
        match profile {
            BuildProfile::Xtool => Ok(&self.xtool),
            BuildProfile::Theos => Ok(&self.theos),
            BuildProfile::AnathemaVm => Ok(&self.anathema),
            BuildProfile::Bazel => Ok(&self.bazel),
        }
    }

    /// Runs the full pipeline: Check -> Build -> Sign / Inject -> Deploy -> Launch.
    pub async fn run(
        &self,
        req: RunPipelineRequest,
        log_tx: flume::Sender<LogEntry>,
        diag_tx: flume::Sender<ParsedCompilerDiagnostic>,
        phase_tx: flume::Sender<BuildPhase>,
        cancel: CancellationToken,
    ) -> KyoResult<()> {
        let started = Instant::now();
        let backend = self.backend_for(req.build.profile)?;

        let mut log_paths = vec![project_build_log_path(&req.build.manifest.root)];
        if let Some(global_path) = global_build_log_path() {
            log_paths.push(global_path);
        }
        let (tee_file_tx, tee_file_rx) = flume::bounded::<String>(8192);
        let writer_task = tokio::task::spawn_blocking(move || {
            let mut writer = BuildLogWriter::open_truncated(&log_paths);
            let mut unflushed = 0usize;
            while let Ok(line) = tee_file_rx.recv() {
                writer.write_line_buffered(&line);
                unflushed += 1;
                if unflushed >= 64 || tee_file_rx.is_empty() {
                    writer.flush();
                    unflushed = 0;
                }
            }
            writer.flush();
        });

        let (tee_log_tx, tee_log_rx) = flume::bounded::<LogEntry>(4096);
        let (tee_diag_tx, tee_diag_rx) = flume::bounded::<ParsedCompilerDiagnostic>(512);
        let (tee_phase_tx, tee_phase_rx) = flume::bounded::<BuildPhase>(64);

        // Always persist every line losslessly to disk (`file_tx.send_async`), while
        // forwarding non-blockingly (`try_send`) to the caller's channel so a slow or
        // un-drained caller can never deadlock the build pipeline or drop trailing logs.
        let log_fwd = {
            let out_tx = log_tx.clone();
            let file_tx = tee_file_tx.clone();
            tokio::spawn(async move {
                while let Ok(entry) = tee_log_rx.recv_async().await {
                    let _ = file_tx.send_async(format_build_log_entry(&entry)).await;
                    let _ = out_tx.try_send(entry);
                }
            })
        };
        let diag_fwd = {
            let out_tx = diag_tx.clone();
            let file_tx = tee_file_tx.clone();
            tokio::spawn(async move {
                while let Ok(diag) = tee_diag_rx.recv_async().await {
                    let _ = file_tx
                        .send_async(format!("[DIAG {:?}] {}", diag.severity, diag.raw))
                        .await;
                    let _ = out_tx.try_send(diag);
                }
            })
        };
        let phase_fwd = {
            let out_tx = phase_tx.clone();
            let file_tx = tee_file_tx.clone();
            tokio::spawn(async move {
                while let Ok(phase) = tee_phase_rx.recv_async().await {
                    let _ = file_tx
                        .send_async(format!("=== PHASE: {} ===", phase.label()))
                        .await;
                    let _ = out_tx.try_send(phase);
                }
            })
        };

        let ctx = BuildContext {
            env: self.env.as_ref(),
            vm: self.vm.as_ref(),
            log_tx: tee_log_tx.clone(),
            diag_tx: tee_diag_tx,
            phase_tx: tee_phase_tx.clone(),
            cancel: cancel.clone(),
        };

        let run_res = async {
            let _ = tee_phase_tx
                .send_async(BuildPhase::CheckingEnvironment)
                .await;
            backend.check_ready(&ctx, &req.build).await?;

            let _ = tee_phase_tx
                .send_async(BuildPhase::Compiling {
                    profile: req.build.profile,
                })
                .await;
            let artifact = backend.build(&ctx, &req.build).await?;

            match artifact {
                BuildArtifact::Deb { path, .. } => {
                    let device_id = req.device_id.clone().ok_or_else(|| KyoError::Device {
                        code: "DEV_NONE_SELECTED",
                        udid: None,
                        message: "Select a jailbroken device to deploy the .deb package."
                            .to_owned(),
                    })?;
                    let dev_label = req
                        .device_name
                        .clone()
                        .unwrap_or_else(|| device_id.as_str().to_owned());
                    let _ = tee_phase_tx
                        .send_async(BuildPhase::Deploying {
                            device_name: dev_label,
                        })
                        .await;
                    let ssh_cfg = req.jailbreak_ssh.clone().unwrap_or_default();
                    let respring = match &req.build.theos_mode {
                        Some(TheosDeployMode::JailbrokenDeb {
                            respring_command, ..
                        }) => respring_command.clone(),
                        _ => Some("sbreload".to_owned()),
                    };
                    let fwd = self.devices.forward_port(&device_id, 22, None).await?;
                    deploy_deb_over_ssh(
                        "127.0.0.1",
                        fwd.local_port,
                        &ssh_cfg,
                        &path,
                        respring.as_deref(),
                        cancel.clone(),
                    )
                    .await?;
                    fwd.cancel.cancel();
                }
                BuildArtifact::Ipa { path, .. } | BuildArtifact::AppBundle { path, .. } => {
                    self.sign_deploy_launch(
                        &req,
                        &path,
                        req.patch_options.clone(),
                        &tee_log_tx,
                        &tee_phase_tx,
                        cancel,
                    )
                    .await?;
                }
                BuildArtifact::Dylib { path, inject_plan } => {
                    let TheosDeployMode::JailedSideloadInject {
                        target_ipa,
                        weak_load,
                        dylib_name_override,
                    } = inject_plan
                    else {
                        return Err(KyoError::Build {
                            code: "THEOS_MODE_MISMATCH",
                            message: "Dylib artifact requires JailedSideloadInject plan."
                                .to_owned(),
                            exit_code: None,
                        });
                    };
                    if target_ipa.as_path().as_os_str().is_empty() && req.device_id.is_none() {
                        let _ = tee_log_tx.try_send(LogEntry {
                            seq: 0,
                            timestamp_ms: chrono::Utc::now().timestamp_millis(),
                            stream: crate::types::LogStreamKind::System,
                            level: crate::types::LogLevel::Info,
                            process: Some("kyo-ide".to_owned()),
                            message: format!(
                                "Built unsigned dylib (no target IPA or device selected): {}",
                                path.to_lossy_string()
                            ),
                        });
                    } else {
                        let _ = tee_phase_tx
                            .send_async(BuildPhase::InjectingTweak {
                                dylib: path.clone(),
                            })
                            .await;
                        let mut opts = req.patch_options.clone();
                        opts.inject_dylibs.push(DylibInjection {
                            dylib_path: path,
                            weak_load,
                            target_name: dylib_name_override,
                        });
                        self.sign_deploy_launch(
                            &req,
                            &target_ipa,
                            opts,
                            &tee_log_tx,
                            &tee_phase_tx,
                            cancel,
                        )
                        .await?;
                    }
                }
            }

            let _ = tee_phase_tx
                .send_async(BuildPhase::Succeeded {
                    elapsed_ms: started.elapsed().as_millis() as u64,
                })
                .await;
            Ok(())
        }
        .await;

        drop(ctx);
        drop(tee_log_tx);
        drop(tee_phase_tx);
        let _ = log_fwd.await;
        let _ = diag_fwd.await;
        let _ = phase_fwd.await;
        if let Err(ref err) = run_res {
            let phase = if err.is_cancelled() {
                BuildPhase::Cancelled
            } else {
                BuildPhase::Failed {
                    message: err.to_string(),
                }
            };
            let _ = tee_file_tx
                .send_async(format!("=== PHASE: {} ===", phase.label()))
                .await;
        }
        drop(tee_file_tx);
        let _ = writer_task.await;

        run_res
    }

    async fn sign_deploy_launch(
        &self,
        req: &RunPipelineRequest,
        input_path: &HostPath,
        patch_opts: PatchOptions,
        log_tx: &flume::Sender<LogEntry>,
        phase_tx: &flume::Sender<BuildPhase>,
        cancel: CancellationToken,
    ) -> KyoResult<()> {
        let (identity, profile) = match (req.identity.as_ref(), req.profile.as_ref()) {
            (Some(id), Some(prof)) => (id, prof),
            _ if req.device_id.is_none() => {
                let _ = log_tx.try_send(LogEntry {
                    seq: 0,
                    timestamp_ms: chrono::Utc::now().timestamp_millis(),
                    stream: crate::types::LogStreamKind::System,
                    level: crate::types::LogLevel::Info,
                    process: Some("kyo-ide".to_owned()),
                    message: format!(
                        "Built unsigned artifact (no device selected and signing not configured): {}",
                        input_path.to_lossy_string()
                    ),
                });
                return Ok(());
            }
            (None, _) => {
                return Err(KyoError::Signing {
                    code: "SIGN_NO_IDENTITY",
                    message: "Configure a .p12 signing identity in Signing Manager.".to_owned(),
                });
            }
            (_, None) => {
                return Err(KyoError::Signing {
                    code: "SIGN_NO_PROFILE",
                    message: "Configure a .mobileprovision profile in Signing Manager.".to_owned(),
                });
            }
        };
        let secret_key = format!("cert:{}", identity.id.0);
        let password = self
            .secrets
            .get_secret(&secret_key)?
            .unwrap_or_else(|| zeroize::Zeroizing::new(String::new()));

        let _ = phase_tx
            .send_async(BuildPhase::Signing { tool: "zsign" })
            .await;
        let signed_out = req.build.output_dir.join("signed.ipa");
        let signed = self
            .signer
            .sign_and_patch(
                input_path,
                &signed_out,
                identity,
                &password,
                profile,
                &patch_opts,
                cancel.clone(),
            )
            .await?;

        let Some(device_id) = &req.device_id else {
            return Ok(());
        };
        let dev_name = req
            .device_name
            .clone()
            .unwrap_or_else(|| device_id.as_str().to_owned());
        let _ = phase_tx
            .send_async(BuildPhase::Deploying {
                device_name: dev_name,
            })
            .await;
        let _ = self.devices.ensure_tunnel(device_id, cancel.clone()).await;

        let (prog_tx, _prog_rx) = flume::bounded::<InstallProgress>(64);
        self.devices
            .install_ipa(device_id, &signed.ipa_path, prog_tx, cancel.clone())
            .await?;

        if !signed.effective_bundle_id.is_empty() {
            let _ = phase_tx
                .send_async(BuildPhase::Launching {
                    bundle_id: signed.effective_bundle_id.clone(),
                })
                .await;
            let _ = self
                .devices
                .launch_app(device_id, &signed.effective_bundle_id, &[], cancel)
                .await;
        }
        Ok(())
    }
}
