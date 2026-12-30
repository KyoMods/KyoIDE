use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::error::{KyoError, KyoResult};
use crate::platform::environment::{BuildEnvironment, CommandSpec, OutputLine};
use crate::platform::process_supervisor::ProcessSupervisorHandle;
use crate::types::{HostPath, LogEntry, LogLevel, LogStreamKind, VmPath};
use crate::vm::anathema_download::ensure_writable_image_format;
use crate::vm::controller::{
    AnathemaVmConfig, KvmProbeResult, RemoteExecOutput, VmBackendKind, VmController,
    VmLifecycleState,
};
use crate::vm::kvm_probe;
use crate::vm::qmp_client::QmpClient;
use crate::vm::shared_dir::sync_project;
use crate::vm::ssh_client::SshBuildClient;

struct RunningVmHandle {
    started_at: Instant,
    supervisor: Option<Arc<ProcessSupervisorHandle>>,
    cancel: CancellationToken,
    ssh: Arc<SshBuildClient>,
    endpoint: String,
}

/// Headless QEMU + KVM controller for Anathema (macOS 27 KDK x86_64 kernel).
/// Launches QEMU with `-display none`, manages graceful shutdown via QMP, and
/// keeps one persistent `russh` session for `xcodebuild` and artifact transfer.
pub struct QemuAnathemaController {
    cfg: AnathemaVmConfig,
    env: Arc<dyn BuildEnvironment>,
    known_hosts_path: PathBuf,
    state: Mutex<VmLifecycleState>,
    running: Mutex<Option<RunningVmHandle>>,
}

impl QemuAnathemaController {
    pub fn new(
        mut cfg: AnathemaVmConfig,
        env: Arc<dyn BuildEnvironment>,
        known_hosts_path: PathBuf,
    ) -> Self {
        crate::vm::auto_setup::normalize_guest_workspace_root(&mut cfg);
        Self {
            cfg,
            env,
            known_hosts_path,
            state: Mutex::new(VmLifecycleState::Stopped),
            running: Mutex::new(None),
        }
    }

    pub fn config(&self) -> &AnathemaVmConfig {
        &self.cfg
    }

    pub fn build_qemu_spec(&self, bind_addr: &str) -> CommandSpec {
        let mut spec = CommandSpec::new(&self.cfg.qemu_binary);
        // Upstream Anathema vm.sh requires q35 (PCIe MCFG + AHCI) rather than legacy i440fx.
        spec.args.push("-machine".to_owned());
        spec.args.push("q35,accel=kvm".to_owned());
        spec.args.push("-vga".to_owned());
        spec.args.push("std".to_owned());
        spec.args.push("-display".to_owned());
        spec.args.push("none".to_owned());
        spec.args.push("-serial".to_owned());
        spec.args.push("stdio".to_owned());
        spec.args.push("-qmp".to_owned());
        spec.args
            .push(format!("unix:{},server,nowait", self.cfg.qmp_socket_path));
        spec.args.push("-m".to_owned());
        spec.args.push(format!("{}G", self.cfg.memory_gb.max(8)));
        spec.args.push("-smp".to_owned());
        spec.args.push(format!("{}", self.cfg.cpu_cores.max(4)));
        if !self.cfg.cpu_model.trim().is_empty() {
            spec.args.push("-cpu".to_owned());
            spec.args.push(self.cfg.cpu_model.clone());
        }
        spec.args.push("-device".to_owned());
        spec.args.push("qemu-xhci,id=xhci".to_owned());
        spec.args.push("-device".to_owned());
        spec.args
            .push("usb-kbd,bus=xhci.0,port=3".to_owned());
        spec.args.push("-device".to_owned());
        // usb-tablet reports absolute coordinates so host and macOS cursors stay 1:1 in VNC.
        spec.args
            .push("usb-tablet,bus=xhci.0,port=4".to_owned());
        if !self.cfg.uefi_firmware_path.trim().is_empty() {
            spec.args.push("-drive".to_owned());
            spec.args.push(format!(
                "if=pflash,format=raw,readonly=on,file={}",
                self.cfg.uefi_firmware_path
            ));
        }
        if let Some(vars) = self
            .cfg
            .efi_vars_path
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            spec.args.push("-drive".to_owned());
            spec.args
                .push(format!("if=pflash,format=raw,file={vars}"));
        }
        if !self.cfg.disk_image_path.trim().is_empty() {
            let fmt = ensure_writable_image_format(&self.cfg.disk_image_path);
            spec.args.push("-drive".to_owned());
            spec.args.push(format!(
                "file={},format={fmt},if=none,id=sysdisk,cache=writeback",
                self.cfg.disk_image_path
            ));
            // Match upstream Anathema vm.sh (AHCI/SATA ide-hd) with an explicit serial number
            // so both macOS boot storage drivers and the installer's NoSerial check succeed.
            spec.args.push("-device".to_owned());
            spec.args
                .push("ide-hd,bus=ide.0,drive=sysdisk,serial=KYO-MACOS27-DISK".to_owned());
        }
        spec.args.push("-nic".to_owned());
        // Anathema bundles AnathemaEM.kext for Intel 82574L (e1000e), bringing en0 up cleanly.
        spec.args.push(format!(
            "user,model=e1000e,hostfwd=tcp:{bind_addr}:{}-:22",
            self.cfg.ssh_host_port
        ));

        if let Some(vnc_port) = self.cfg.vnc_port {
            let display = vnc_port.saturating_sub(5900);
            spec.args.push("-vnc".to_owned());
            spec.args.push(format!("127.0.0.1:{display}"));
        }

        for extra in &self.cfg.extra_qemu_args {
            spec.args.push(extra.clone());
        }
        spec
    }

    /// Builds a QEMU launch spec that boots the downloaded Anathema online installer
    /// alongside the sparse target disk and exposes VNC on `127.0.0.1:5900` (`:0`).
    pub fn build_installer_qemu_spec(&self, bind_addr: &str) -> KyoResult<CommandSpec> {
        let installer = self
            .cfg
            .installer_image_path
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| KyoError::Vm {
                code: "VM_NO_INSTALLER",
                message: "Download the Anathema online installer first.".to_owned(),
            })?;
        let mut spec = self.build_qemu_spec(bind_addr);
        // Replace `-display none` with local VNC so the user can accept Apple's license interactively.
        if let Some(pos) = spec.args.iter().position(|a| a == "-display")
            && pos + 1 < spec.args.len()
        {
            spec.args[pos + 1] = "vnc=127.0.0.1:0".to_owned();
        }
        if let Some(pos) = spec.args.iter().position(|a| a == "-vnc") {
            let end = (pos + 2).min(spec.args.len());
            spec.args.drain(pos..end);
        }
        spec.args.push("-drive".to_owned());
        spec.args.push(format!(
            "file={installer},format=raw,if=none,id=anathema_usb,readonly=on"
        ));
        spec.args.push("-device".to_owned());
        spec.args
            .push("usb-storage,bus=xhci.0,port=1,drive=anathema_usb,bootindex=1".to_owned());
        Ok(spec)
    }

    /// Boots the installed macOS 27 disk directly (no installer USB) with VNC on `127.0.0.1:5900`
    /// so the user can complete first-time setup and enable SSH.
    pub fn build_vnc_boot_spec(&self, bind_addr: &str) -> CommandSpec {
        let mut spec = self.build_qemu_spec(bind_addr);
        if let Some(pos) = spec.args.iter().position(|a| a == "-display")
            && pos + 1 < spec.args.len()
        {
            spec.args[pos + 1] = "vnc=127.0.0.1:0".to_owned();
        }
        if let Some(pos) = spec.args.iter().position(|a| a == "-vnc") {
            let end = (pos + 2).min(spec.args.len());
            spec.args.drain(pos..end);
        }
        spec
    }

    async fn resolve_ssh_host(&self, cancel: CancellationToken) -> String {
        if !self.env.is_wsl() {
            return "127.0.0.1".to_owned();
        }
        if let Ok(caps) = self.env.probe_capabilities(cancel).await
            && let Some(ip) = caps.wsl_ip
        {
            return ip;
        }
        "127.0.0.1".to_owned()
    }

    async fn set_state(&self, st: VmLifecycleState, tx: &flume::Sender<VmLifecycleState>) {
        *self.state.lock().await = st.clone();
        let _ = tx.send_async(st).await;
    }

    async fn active_ssh(&self) -> KyoResult<Arc<SshBuildClient>> {
        self.running
            .lock()
            .await
            .as_ref()
            .map(|r| Arc::clone(&r.ssh))
            .ok_or_else(|| KyoError::Vm {
                code: "VM_NOT_RUNNING",
                message: "Anathema VM is not running.".to_owned(),
            })
    }
}

#[async_trait]
impl VmController for QemuAnathemaController {
    async fn state(&self) -> VmLifecycleState {
        let mut st = self.state.lock().await.clone();
        if let VmLifecycleState::Running { ref ssh_endpoint, .. } = st
            && let Some(r) = self.running.lock().await.as_ref()
        {
            st = VmLifecycleState::Running {
                ssh_endpoint: ssh_endpoint.clone(),
                uptime_s: r.started_at.elapsed().as_secs(),
            };
        }
        st
    }

    async fn probe_kvm(&self, cancel: CancellationToken) -> KyoResult<KvmProbeResult> {
        kvm_probe::probe_kvm(self.env.as_ref(), cancel).await
    }

    async fn ensure_running(
        &self,
        log_tx: flume::Sender<LogEntry>,
        state_tx: flume::Sender<VmLifecycleState>,
        cancel: CancellationToken,
    ) -> KyoResult<()> {
        if self.cfg.backend == VmBackendKind::StambhaArm64e {
            return Err(KyoError::Vm {
                code: "VM_UNSUPPORTED_BACKEND",
                message: "Stambha arm64e VM backend is planned for a future release.".to_owned(),
            });
        }
        let already_running = {
            self.running
                .lock()
                .await
                .as_ref()
                .map(|existing| (existing.started_at.elapsed().as_secs(), existing.endpoint.clone()))
        };
        if let Some((uptime_s, ep)) = already_running {
            self.set_state(
                VmLifecycleState::Running {
                    ssh_endpoint: ep,
                    uptime_s,
                },
                &state_tx,
            )
            .await;
            return Ok(());
        }

        let ssh_host = self.resolve_ssh_host(cancel.clone()).await;
        let endpoint = format!("{ssh_host}:{}", self.cfg.ssh_host_port);
        let probe_ssh = Arc::new(SshBuildClient::new(
            ssh_host.clone(),
            self.cfg.ssh_host_port,
            self.cfg.ssh_user.clone(),
            self.cfg.ssh_key_host_path.clone(),
            self.known_hosts_path.clone(),
        ));
        // Reuse an already-running detached VM (e.g. across IDE restarts) instead of
        // spawning a second QEMU that collides on the SSH hostfwd port.
        if matches!(
            tokio::time::timeout(Duration::from_secs(3), probe_ssh.probe_connect()).await,
            Ok(Ok(()))
        ) {
            *self.running.lock().await = Some(RunningVmHandle {
                started_at: Instant::now(),
                supervisor: None,
                cancel: CancellationToken::new(),
                ssh: probe_ssh,
                endpoint: endpoint.clone(),
            });
            self.set_state(
                VmLifecycleState::Running {
                    ssh_endpoint: endpoint,
                    uptime_s: 0,
                },
                &state_tx,
            )
            .await;
            return Ok(());
        }

        if self.cfg.disk_image_path.trim().is_empty()
            || self.cfg.uefi_firmware_path.trim().is_empty()
        {
            return Err(KyoError::Vm {
                code: "VM_NOT_CONFIGURED",
                message: "Configure Anathema UEFI firmware and macOS 27 disk image paths first."
                    .to_owned(),
            });
        }

        self.set_state(VmLifecycleState::ProbingKvm, &state_tx).await;
        if let Err(err) = self.probe_kvm(cancel.clone()).await {
            self.set_state(
                VmLifecycleState::Failed {
                    message: err.to_string(),
                },
                &state_tx,
            )
            .await;
            return Err(err);
        }

        let bind_addr = if self.env.is_wsl() {
            "0.0.0.0"
        } else {
            "127.0.0.1"
        };
        let spec = self.build_qemu_spec(bind_addr);
        let vm_cancel = CancellationToken::new();
        let mut proc = self.env.spawn_streaming(spec, vm_cancel.clone()).await?;
        self.set_state(VmLifecycleState::StartingQemu { pid_or_pgid: 0 }, &state_tx)
            .await;

        let serial_tx = log_tx.clone();
        tokio::spawn(async move {
            let mut seq = 1u64;
            while let Some(line) = proc.output_rx.recv().await {
                let (level, raw) = match line {
                    OutputLine::Stdout(s) => (LogLevel::Info, s),
                    OutputLine::Stderr(s) => (LogLevel::Warn, s),
                };
                let cleaned = crate::build::diagnostic_parser::strip_ansi_codes(&raw);
                let text = cleaned.trim_end_matches('\r').trim();
                if text.is_empty() {
                    continue;
                }
                let _ = serial_tx.try_send(LogEntry {
                    seq,
                    timestamp_ms: chrono::Utc::now().timestamp_millis(),
                    stream: LogStreamKind::VmSerial,
                    level,
                    process: Some("qemu".to_owned()),
                    message: text.to_owned(),
                });
                seq += 1;
            }
        });

        let ssh_host = self.resolve_ssh_host(cancel.clone()).await;
        let endpoint = format!("{ssh_host}:{}", self.cfg.ssh_host_port);
        let ssh = Arc::new(SshBuildClient::new(
            ssh_host,
            self.cfg.ssh_host_port,
            self.cfg.ssh_user.clone(),
            self.cfg.ssh_key_host_path.clone(),
            self.known_hosts_path.clone(),
        ));

        let wait_start = Instant::now();
        let mut connected = false;
        while wait_start.elapsed() < Duration::from_secs(120) {
            if cancel.is_cancelled() {
                let _ = proc.supervisor.terminate_tree(Duration::from_secs(2)).await;
                self.set_state(VmLifecycleState::Stopped, &state_tx).await;
                return Err(KyoError::Cancelled);
            }
            let elapsed_s = wait_start.elapsed().as_secs() as u32;
            self.set_state(VmLifecycleState::WaitingForSsh { elapsed_s }, &state_tx)
                .await;
            match ssh.probe_connect().await {
                Ok(()) => {
                    connected = true;
                    break;
                }
                Err(err) if err.to_string().contains("Unknown server key") => {
                    let _ = proc.supervisor.terminate_tree(Duration::from_secs(2)).await;
                    let msg = format!(
                        "Host key changed for {endpoint} — remove ~/.config/kyoide/known_hosts and retry."
                    );
                    self.set_state(VmLifecycleState::Failed { message: msg.clone() }, &state_tx)
                        .await;
                    return Err(KyoError::Vm {
                        code: "VM_SSH_HOST_KEY_CHANGED",
                        message: msg,
                    });
                }
                Err(_) => {}
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        if !connected {
            let _ = proc.supervisor.terminate_tree(Duration::from_secs(2)).await;
            let msg = format!("Timed out waiting for guest SSH at {endpoint}");
            self.set_state(VmLifecycleState::Failed { message: msg.clone() }, &state_tx)
                .await;
            return Err(KyoError::Vm {
                code: "VM_SSH_TIMEOUT",
                message: msg,
            });
        }

        *self.running.lock().await = Some(RunningVmHandle {
            started_at: Instant::now(),
            supervisor: Some(proc.supervisor),
            cancel: vm_cancel,
            ssh,
            endpoint: endpoint.clone(),
        });
        self.set_state(
            VmLifecycleState::Running {
                ssh_endpoint: endpoint,
                uptime_s: 0,
            },
            &state_tx,
        )
        .await;
        Ok(())
    }

    async fn stop_graceful(&self, state_tx: flume::Sender<VmLifecycleState>) -> KyoResult<()> {
        let Some(handle) = self.running.lock().await.take() else {
            self.set_state(VmLifecycleState::Stopped, &state_tx).await;
            return Ok(());
        };
        self.set_state(VmLifecycleState::Stopping, &state_tx).await;
        handle.ssh.disconnect().await;

        let qmp = QmpClient::new(&self.cfg.qmp_socket_path);
        if qmp.system_powerdown().await.is_ok() {
            tokio::time::sleep(Duration::from_secs(5)).await;
            let _ = qmp.quit().await;
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        handle.cancel.cancel();
        if let Some(supervisor) = handle.supervisor {
            let _ = supervisor.terminate_tree(Duration::from_secs(2)).await;
        }
        self.set_state(VmLifecycleState::Stopped, &state_tx).await;
        Ok(())
    }

    async fn sync_project_to_guest(
        &self,
        project_host_dir: &HostPath,
        project_name: &str,
        cancel: CancellationToken,
    ) -> KyoResult<VmPath> {
        let ssh = self.active_ssh().await?;
        sync_project(
            self.cfg.shared_dir_transport,
            &self.cfg.guest_workspace_root,
            project_host_dir,
            project_name,
            &ssh,
            cancel,
        )
        .await
    }

    async fn exec_streaming(
        &self,
        cmd: &str,
        cwd: Option<&VmPath>,
        env: &BTreeMap<String, String>,
        log_tx: flume::Sender<LogEntry>,
        cancel: CancellationToken,
    ) -> KyoResult<RemoteExecOutput> {
        let ssh = self.active_ssh().await?;
        ssh.exec_streaming(cmd, cwd, env, log_tx, cancel).await
    }

    async fn pull_artifact(
        &self,
        guest_path: &VmPath,
        host_dest: &HostPath,
        cancel: CancellationToken,
    ) -> KyoResult<()> {
        let ssh = self.active_ssh().await?;
        ssh.download_path(guest_path, host_dest, cancel).await
    }
}

/// Safe fallback controller when no Anathema VM image is configured yet.
pub struct UnconfiguredVmController {
    env: Arc<dyn BuildEnvironment>,
}

impl UnconfiguredVmController {
    pub fn new(env: Arc<dyn BuildEnvironment>) -> Self {
        Self { env }
    }
}

#[async_trait]
impl VmController for UnconfiguredVmController {
    async fn state(&self) -> VmLifecycleState {
        VmLifecycleState::Stopped
    }

    async fn probe_kvm(&self, cancel: CancellationToken) -> KyoResult<KvmProbeResult> {
        kvm_probe::probe_kvm(self.env.as_ref(), cancel).await
    }

    async fn ensure_running(
        &self,
        _log_tx: flume::Sender<LogEntry>,
        _state_tx: flume::Sender<VmLifecycleState>,
        _cancel: CancellationToken,
    ) -> KyoResult<()> {
        Err(KyoError::Vm {
            code: "VM_NOT_CONFIGURED",
            message: "Configure Anathema VM firmware, disk image, and SSH key in config.toml."
                .to_owned(),
        })
    }

    async fn stop_graceful(&self, state_tx: flume::Sender<VmLifecycleState>) -> KyoResult<()> {
        let _ = state_tx.send_async(VmLifecycleState::Stopped).await;
        Ok(())
    }

    async fn sync_project_to_guest(
        &self,
        _project_host_dir: &HostPath,
        _project_name: &str,
        _cancel: CancellationToken,
    ) -> KyoResult<VmPath> {
        Err(KyoError::Vm {
            code: "VM_NOT_CONFIGURED",
            message: "Anathema VM is not configured.".to_owned(),
        })
    }

    async fn exec_streaming(
        &self,
        _cmd: &str,
        _cwd: Option<&VmPath>,
        _env: &BTreeMap<String, String>,
        _log_tx: flume::Sender<LogEntry>,
        _cancel: CancellationToken,
    ) -> KyoResult<RemoteExecOutput> {
        Err(KyoError::Vm {
            code: "VM_NOT_CONFIGURED",
            message: "Anathema VM is not configured.".to_owned(),
        })
    }

    async fn pull_artifact(
        &self,
        _guest_path: &VmPath,
        _host_dest: &HostPath,
        _cancel: CancellationToken,
    ) -> KyoResult<()> {
        Err(KyoError::Vm {
            code: "VM_NOT_CONFIGURED",
            message: "Anathema VM is not configured.".to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::unix_env::HostUnixEnvironment;

    #[test]
    fn qemu_spec_assigns_serial_to_target_disk() {
        let cfg = AnathemaVmConfig {
            disk_image_path: "/tmp/macos27.img".to_owned(),
            uefi_firmware_path: "/tmp/OVMF_CODE.fd".to_owned(),
            ..Default::default()
        };
        let env: Arc<dyn BuildEnvironment> = Arc::new(HostUnixEnvironment::new());
        let ctrl = QemuAnathemaController::new(cfg, env, PathBuf::from("/tmp/known_hosts"));
        let spec = ctrl.build_qemu_spec("127.0.0.1");
        assert!(
            spec.args
                .windows(2)
                .any(|w| w[0] == "-machine" && w[1] == "q35,accel=kvm")
        );
        assert!(
            spec.args
                .iter()
                .any(|a| a == "ide-hd,bus=ide.0,drive=sysdisk,serial=KYO-MACOS27-DISK")
        );
        assert!(
            spec.args
                .iter()
                .any(|a| a.starts_with("user,model=e1000e,"))
        );
        assert!(
            spec.args
                .iter()
                .any(|a| a == "usb-tablet,bus=xhci.0,port=4")
        );
    }

    #[test]
    fn normalizes_placeholder_builder_workspace_root() {
        let cfg = AnathemaVmConfig {
            ssh_user: "nurssssky".to_owned(),
            guest_workspace_root: VmPath("/Users/builder/KyoWorkspace".to_owned()),
            ..Default::default()
        };
        let env: Arc<dyn BuildEnvironment> = Arc::new(HostUnixEnvironment::new());
        let ctrl = QemuAnathemaController::new(cfg, env, PathBuf::from("/tmp/known_hosts"));
        assert_eq!(
            ctrl.config().guest_workspace_root.as_str(),
            "/Users/nurssssky/KyoWorkspace"
        );
    }
}
