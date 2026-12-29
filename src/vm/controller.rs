use std::collections::BTreeMap;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::error::KyoResult;
use crate::types::{HostPath, LogEntry, VmPath};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum VmBackendKind {
    #[default]
    AnathemaX86_64Kvm,
    StambhaArm64e,
}

impl VmBackendKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::AnathemaX86_64Kvm => "Anathema (x86_64 KVM)",
            Self::StambhaArm64e => "Stambha (arm64e, planned)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SharedDirTransport {
    VirtioFs,
    Plan9,
    #[default]
    SftpTarSync,
}

impl SharedDirTransport {
    pub fn label(self) -> &'static str {
        match self {
            Self::VirtioFs => "virtiofs",
            Self::Plan9 => "9p",
            Self::SftpTarSync => "SFTP sync",
        }
    }
}

pub const MIN_VM_CORES: u32 = 4;
pub const MIN_VM_MEMORY_GB: u32 = 8;
/// Anathema 0.1.2 installer enforces >= 114 GB decimal whole drive (~107 GiB),
/// so 120 GiB (~128.8 GB decimal) is the real minimum and 128 GiB is the default.
pub const MIN_VM_DISK_GB: u32 = 120;
pub const RECOMMENDED_VM_DISK_GB: u32 = 128;

fn default_disk_size_gb() -> u32 {
    RECOMMENDED_VM_DISK_GB
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnathemaVmConfig {
    pub backend: VmBackendKind,
    pub qemu_binary: String,
    pub uefi_firmware_path: String,
    pub disk_image_path: String,
    #[serde(default = "default_disk_size_gb")]
    pub disk_size_gb: u32,
    #[serde(default)]
    pub installer_image_path: Option<String>,
    #[serde(default)]
    pub macos_installed: bool,
    #[serde(default)]
    pub ssh_configured: bool,
    #[serde(default)]
    pub xcode_installed: bool,
    pub efi_vars_path: Option<String>,
    pub memory_gb: u32,
    pub cpu_cores: u32,
    pub cpu_model: String,
    pub ssh_host_port: u16,
    pub ssh_user: String,
    pub ssh_key_host_path: HostPath,
    pub qmp_socket_path: String,
    pub shared_dir_transport: SharedDirTransport,
    pub guest_workspace_root: VmPath,
    pub vnc_port: Option<u16>,
    pub extra_qemu_args: Vec<String>,
}

impl Default for AnathemaVmConfig {
    fn default() -> Self {
        Self {
            backend: VmBackendKind::AnathemaX86_64Kvm,
            qemu_binary: "qemu-system-x86_64".to_owned(),
            uefi_firmware_path: String::new(),
            disk_image_path: String::new(),
            disk_size_gb: RECOMMENDED_VM_DISK_GB,
            installer_image_path: None,
            macos_installed: false,
            ssh_configured: false,
            xcode_installed: false,
            efi_vars_path: None,
            memory_gb: 16,
            cpu_cores: 4,
            // Verified against macOS 27.3 (26C62): Haswell-noTSX hangs at kernel jump, Haswell boots cleanly.
            cpu_model: "Haswell,kvm=on".to_owned(),
            ssh_host_port: 2222,
            ssh_user: "builder".to_owned(),
            ssh_key_host_path: HostPath(std::path::PathBuf::new()),
            qmp_socket_path: "/tmp/kyo-anathema-qmp.sock".to_owned(),
            shared_dir_transport: SharedDirTransport::SftpTarSync,
            guest_workspace_root: VmPath("/Users/builder/KyoWorkspace".to_owned()),
            vnc_port: None,
            extra_qemu_args: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KvmProbeResult {
    pub has_kvm: bool,
    pub kvm_writable: bool,
    pub detail: String,
    pub remediation: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum VmLifecycleState {
    #[default]
    Stopped,
    ProbingKvm,
    StartingQemu {
        pid_or_pgid: u32,
    },
    WaitingForSsh {
        elapsed_s: u32,
    },
    Running {
        ssh_endpoint: String,
        uptime_s: u64,
    },
    Stopping,
    Failed {
        message: String,
    },
}

impl VmLifecycleState {
    pub fn label(&self) -> String {
        match self {
            Self::Stopped => "Stopped".to_owned(),
            Self::ProbingKvm => "Probing KVM".to_owned(),
            Self::StartingQemu { pid_or_pgid } => format!("Starting ({pid_or_pgid})"),
            Self::WaitingForSsh { elapsed_s } => format!("Waiting SSH ({elapsed_s}s)"),
            Self::Running {
                ssh_endpoint,
                uptime_s,
            } => format!("Running ({ssh_endpoint}, {uptime_s}s)"),
            Self::Stopping => "Stopping".to_owned(),
            Self::Failed { message } => format!("Failed: {message}"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct RemoteExecOutput {
    pub exit_code: i32,
    pub stdout_tail: String,
    pub stderr_tail: String,
}

#[async_trait]
pub trait VmController: Send + Sync {
    async fn state(&self) -> VmLifecycleState;
    async fn probe_kvm(&self, cancel: CancellationToken) -> KyoResult<KvmProbeResult>;
    async fn ensure_running(
        &self,
        log_tx: flume::Sender<LogEntry>,
        state_tx: flume::Sender<VmLifecycleState>,
        cancel: CancellationToken,
    ) -> KyoResult<()>;
    async fn stop_graceful(&self, state_tx: flume::Sender<VmLifecycleState>) -> KyoResult<()>;
    async fn sync_project_to_guest(
        &self,
        project_host_dir: &HostPath,
        project_name: &str,
        cancel: CancellationToken,
    ) -> KyoResult<VmPath>;
    async fn exec_streaming(
        &self,
        cmd: &str,
        cwd: Option<&VmPath>,
        env: &BTreeMap<String, String>,
        log_tx: flume::Sender<LogEntry>,
        cancel: CancellationToken,
    ) -> KyoResult<RemoteExecOutput>;
    async fn pull_artifact(
        &self,
        guest_path: &VmPath,
        host_dest: &HostPath,
        cancel: CancellationToken,
    ) -> KyoResult<()>;
}
