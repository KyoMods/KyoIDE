use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use crate::error::KyoResult;
use crate::types::{DeviceId, HostPath, LogEntry};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionKind {
    Usb,
    Network,
}

impl ConnectionKind {
    pub fn label(self) -> &'static str {
        match self {
            ConnectionKind::Usb => "USB",
            ConnectionKind::Network => "Wi-Fi",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    pub udid: DeviceId,
    pub name: String,
    pub product_type: String,
    pub ios_version: semver::Version,
    pub connection: ConnectionKind,
    pub paired: bool,
    pub developer_mode_enabled: Option<bool>,
    pub requires_remote_xpc_tunnel: bool,
}

#[derive(Debug, Clone)]
pub enum DeviceWatchEvent {
    Attached(DeviceInfo),
    Detached(DeviceId),
    Updated(DeviceInfo),
    MuxUnavailable { reason: String },
}

#[derive(Debug, Clone)]
pub struct InstallProgress {
    pub percent: u8,
    pub status: String,
}

pub struct PortForwardHandle {
    pub local_port: u16,
    pub device_port: u16,
    pub cancel: CancellationToken,
}

/// Pure-Rust iOS device communication interface backed by `idevice` (no Python).
/// On Windows this ALWAYS runs natively on the Windows host talking to Apple Mobile Device Service.
#[async_trait]
pub trait DeviceManager: Send + Sync {
    async fn watch_devices(
        &self,
        event_tx: flume::Sender<DeviceWatchEvent>,
        cancel: CancellationToken,
    ) -> KyoResult<()>;

    async fn list_devices(&self, cancel: CancellationToken) -> KyoResult<Vec<DeviceInfo>>;

    async fn ensure_tunnel(&self, udid: &DeviceId, cancel: CancellationToken) -> KyoResult<()>;

    async fn install_ipa(
        &self,
        udid: &DeviceId,
        ipa_path: &HostPath,
        progress_tx: flume::Sender<InstallProgress>,
        cancel: CancellationToken,
    ) -> KyoResult<()>;

    async fn launch_app(
        &self,
        udid: &DeviceId,
        bundle_id: &str,
        env: &[(String, String)],
        cancel: CancellationToken,
    ) -> KyoResult<Option<u32>>;

    async fn stream_syslog(
        &self,
        udid: &DeviceId,
        filter_process: Option<String>,
        log_tx: flume::Sender<LogEntry>,
        cancel: CancellationToken,
    ) -> KyoResult<()>;

    async fn forward_port(
        &self,
        udid: &DeviceId,
        device_port: u16,
        preferred_local_port: Option<u16>,
    ) -> KyoResult<PortForwardHandle>;
}
