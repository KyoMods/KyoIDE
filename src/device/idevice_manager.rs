use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::StreamExt;
use idevice::core_device::AppServiceClient;
use idevice::core_device_proxy::CoreDeviceProxy;
use idevice::lockdown::LockdownClient;
use idevice::rsd::RsdHandshake;
use idevice::syslog_relay::SyslogRelayClient;
use idevice::usbmuxd::{Connection, UsbmuxdAddr, UsbmuxdConnection, UsbmuxdDevice, UsbmuxdListenEvent};
use idevice::utils::installation::install_package_with_callback;
use idevice::IdeviceService;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

use crate::device::manager::{
    ConnectionKind, DeviceInfo, DeviceManager, DeviceWatchEvent, InstallProgress,
    PortForwardHandle,
};
use crate::device::port_forward::start_usb_port_forward;
use crate::device::tunnel::TunnelSession;
use crate::error::{KyoError, KyoResult};
use crate::types::{DeviceId, HostPath, LogEntry, LogLevel, LogStreamKind};

pub struct IdeviceManager {
    tunnels: RwLock<HashMap<DeviceId, Arc<TunnelSession>>>,
    seq: AtomicU64,
}

impl Default for IdeviceManager {
    fn default() -> Self {
        Self::new()
    }
}

impl IdeviceManager {
    pub fn new() -> Self {
        Self {
            tunnels: RwLock::new(HashMap::new()),
            seq: AtomicU64::new(1),
        }
    }

    fn resolve_addr() -> UsbmuxdAddr {
        UsbmuxdAddr::from_env_var().unwrap_or_default()
    }

    async fn fetch_device_info(addr: &UsbmuxdAddr, dev: &UsbmuxdDevice) -> DeviceInfo {
        let connection = match dev.connection_type {
            Connection::Usb => ConnectionKind::Usb,
            Connection::Network(_) => ConnectionKind::Network,
            Connection::Unknown(_) => ConnectionKind::Usb,
        };
        let mut info = DeviceInfo {
            udid: DeviceId(dev.udid.clone()),
            name: short_udid(&dev.udid),
            product_type: "iOS Device".to_owned(),
            ios_version: semver::Version::new(0, 0, 0),
            connection,
            paired: false,
            developer_mode_enabled: None,
            requires_remote_xpc_tunnel: false,
        };

        let provider = dev.to_provider(addr.clone(), "kyo-ide");
        if let Ok(mut lockdown) = LockdownClient::connect(&provider).await {
            if let Ok(val) = lockdown.get_value(Some("DeviceName"), None).await
                && let Some(name) = val.as_string()
            {
                info.name = name.to_owned();
            }
            if let Ok(val) = lockdown.get_value(Some("ProductType"), None).await
                && let Some(pt) = val.as_string()
            {
                info.product_type = pt.to_owned();
            }
            if let Ok(val) = lockdown.get_value(Some("ProductVersion"), None).await
                && let Some(ver_str) = val.as_string()
            {
                info.ios_version = parse_ios_version(ver_str);
                info.requires_remote_xpc_tunnel = info.ios_version.major >= 17;
            }
            if let Ok(pair_file) = Self::try_load_pair_file(addr, &dev.udid).await
                && lockdown.start_session(&pair_file).await.is_ok()
            {
                info.paired = true;
                if let Ok(val) = lockdown
                    .get_value(Some("DeveloperModeStatus"), Some("com.apple.security.mac.amfi"))
                    .await
                    && let Some(enabled) = val.as_boolean()
                {
                    info.developer_mode_enabled = Some(enabled);
                }
                let _ = lockdown.stop_session().await;
            }
        }
        info
    }

    async fn try_load_pair_file(
        addr: &UsbmuxdAddr,
        udid: &str,
    ) -> KyoResult<idevice::pairing_file::PairingFile> {
        let mut mux = addr.connect(0).await.map_err(|e| KyoError::Device {
            code: "DEV_USBMUX_UNAVAILABLE",
            udid: Some(udid.to_owned()),
            message: e.to_string(),
        })?;
        mux.get_pair_record(udid).await.map_err(|e| KyoError::Device {
            code: "DEV_UNPAIRED",
            udid: Some(udid.to_owned()),
            message: e.to_string(),
        })
    }

    fn next_seq(&self) -> u64 {
        self.seq.fetch_add(1, Ordering::Relaxed)
    }
}

async fn launch_app_via_rsd(
    provider: idevice::provider::UsbmuxdProvider,
    bundle_id: String,
    env: Vec<(String, String)>,
) -> Result<Option<u32>, idevice::IdeviceError> {
    let proxy = CoreDeviceProxy::connect(&provider).await?;
    let rsd_port = proxy.tunnel_info().server_rsd_port;
    let adapter = proxy.create_software_tunnel()?;
    let mut handle = adapter.to_async_handle();
    let rsd_stream = handle.connect(rsd_port).await?;
    let handshake = RsdHandshake::new(rsd_stream).await?;
    let app_service_port = handshake
        .services
        .get("com.apple.coredevice.appservice")
        .ok_or_else(|| {
            idevice::IdeviceError::UnexpectedResponse(
                "com.apple.coredevice.appservice missing from RSD handshake".into(),
            )
        })?
        .port;
    let app_stream = handle.connect(app_service_port).await?;
    let mut app_service = AppServiceClient::new(app_stream).await?;
    let env_dict = if env.is_empty() {
        None
    } else {
        let mut d = plist::Dictionary::new();
        for (k, v) in env {
            d.insert(k, plist::Value::String(v));
        }
        Some(d)
    };
    let resp = app_service
        .launch_application(bundle_id, &[], true, false, env_dict, None, None)
        .await?;
    Ok(Some(resp.pid))
}

fn short_udid(udid: &str) -> String {
    if udid.len() > 12 {
        format!("iPhone ({}…)", &udid[..8])
    } else {
        format!("iPhone ({udid})")
    }
}

fn parse_ios_version(raw: &str) -> semver::Version {
    let mut parts = raw.trim().split('.').map(|p| p.parse::<u64>().unwrap_or(0));
    let major = parts.next().unwrap_or(0);
    let minor = parts.next().unwrap_or(0);
    let patch = parts.next().unwrap_or(0);
    semver::Version::new(major, minor, patch)
}

/// Parses a raw Apple syslog_relay line into `(process, level, message)`.
pub fn parse_syslog_line(raw: &str) -> (Option<String>, LogLevel, String) {
    let cleaned = raw.trim_end_matches(['\r', '\n', '\0']);
    let level = if cleaned.contains("<Fault>") || cleaned.contains("FAULT") {
        LogLevel::Fault
    } else if cleaned.contains("<Error>") || cleaned.contains("ERROR:") {
        LogLevel::Error
    } else if cleaned.contains("<Warning>") || cleaned.contains("<Notice>") {
        if cleaned.contains("<Warning>") {
            LogLevel::Warn
        } else {
            LogLevel::Info
        }
    } else if cleaned.contains("<Debug>") {
        LogLevel::Debug
    } else {
        LogLevel::Info
    };

    // Format is typically: "Dec 27 11:45:01 iPhone SpringBoard[62] <Notice>: message"
    let process = cleaned
        .split_whitespace()
        .nth(4)
        .and_then(|token| token.split('[').next())
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    (process, level, cleaned.to_owned())
}

#[async_trait]
impl DeviceManager for IdeviceManager {
    async fn watch_devices(
        &self,
        event_tx: flume::Sender<DeviceWatchEvent>,
        cancel: CancellationToken,
    ) -> KyoResult<()> {
        let mut backoff = Duration::from_secs(1);
        let addr = Self::resolve_addr();

        loop {
            if cancel.is_cancelled() {
                return Ok(());
            }

            let mut muxer: UsbmuxdConnection = match addr.connect(0).await {
                Ok(conn) => {
                    backoff = Duration::from_secs(1);
                    conn
                }
                Err(err) => {
                    let _ = event_tx
                        .send_async(DeviceWatchEvent::MuxUnavailable {
                            reason: err.to_string(),
                        })
                        .await;
                    tokio::select! {
                        _ = cancel.cancelled() => return Ok(()),
                        _ = tokio::time::sleep(backoff) => {}
                    }
                    backoff = (backoff * 2).min(Duration::from_secs(10));
                    continue;
                }
            };

            let mut mux_id_to_udid: HashMap<u64, DeviceId> = HashMap::new();

            // Seed currently attached devices immediately.
            if let Ok(existing) = muxer.get_devices().await {
                for dev in existing {
                    let info = Self::fetch_device_info(&addr, &dev).await;
                    mux_id_to_udid.insert(u64::from(dev.device_id), info.udid.clone());
                    let _ = event_tx
                        .send_async(DeviceWatchEvent::Attached(info))
                        .await;
                }
            }

            // Reconnect for streaming listen events (usbmuxd turns the socket into event mode).
            let mut listen_conn = match addr.connect(1).await {
                Ok(conn) => conn,
                Err(err) => {
                    let _ = event_tx
                        .send_async(DeviceWatchEvent::MuxUnavailable {
                            reason: err.to_string(),
                        })
                        .await;
                    tokio::select! {
                        _ = cancel.cancelled() => return Ok(()),
                        _ = tokio::time::sleep(backoff) => {}
                    }
                    continue;
                }
            };

            let mut stream = match listen_conn.listen().await {
                Ok(s) => s,
                Err(err) => {
                    let _ = event_tx
                        .send_async(DeviceWatchEvent::MuxUnavailable {
                            reason: err.to_string(),
                        })
                        .await;
                    tokio::select! {
                        _ = cancel.cancelled() => return Ok(()),
                        _ = tokio::time::sleep(backoff) => {}
                    }
                    continue;
                }
            };

            loop {
                tokio::select! {
                    _ = cancel.cancelled() => return Ok(()),
                    next = stream.next() => match next {
                        Some(Ok(UsbmuxdListenEvent::Connected(dev))) => {
                            let info = Self::fetch_device_info(&addr, &dev).await;
                            mux_id_to_udid.insert(u64::from(dev.device_id), info.udid.clone());
                            let _ = event_tx.send_async(DeviceWatchEvent::Attached(info)).await;
                        }
                        Some(Ok(UsbmuxdListenEvent::Disconnected(mux_id))) => {
                            if let Some(udid) = mux_id_to_udid.remove(&mux_id) {
                                self.tunnels.write().await.remove(&udid);
                                let _ = event_tx.send_async(DeviceWatchEvent::Detached(udid)).await;
                            }
                        }
                        Some(Err(err)) => {
                            tracing::warn!(%err, "usbmuxd listen stream error; reconnecting");
                            break;
                        }
                        None => {
                            tracing::info!("usbmuxd listen stream closed; reconnecting");
                            break;
                        }
                    }
                }
            }

            tokio::select! {
                _ = cancel.cancelled() => return Ok(()),
                _ = tokio::time::sleep(backoff) => {}
            }
        }
    }

    async fn list_devices(&self, cancel: CancellationToken) -> KyoResult<Vec<DeviceInfo>> {
        if cancel.is_cancelled() {
            return Err(KyoError::Cancelled);
        }
        let addr = Self::resolve_addr();
        let mut muxer = addr.connect(0).await.map_err(|e| KyoError::Device {
            code: "DEV_USBMUX_UNAVAILABLE",
            udid: None,
            message: e.to_string(),
        })?;
        let devices = muxer.get_devices().await.map_err(|e| KyoError::Device {
            code: "DEV_LIST_FAILED",
            udid: None,
            message: e.to_string(),
        })?;
        let mut out = Vec::with_capacity(devices.len());
        for dev in &devices {
            if cancel.is_cancelled() {
                return Err(KyoError::Cancelled);
            }
            out.push(Self::fetch_device_info(&addr, dev).await);
        }
        Ok(out)
    }

    async fn ensure_tunnel(&self, udid: &DeviceId, cancel: CancellationToken) -> KyoResult<()> {
        if cancel.is_cancelled() {
            return Err(KyoError::Cancelled);
        }
        let mut guard = self.tunnels.write().await;
        guard
            .entry(udid.clone())
            .or_insert_with(|| Arc::new(TunnelSession::placeholder(udid.clone())));
        Ok(())
    }

    async fn install_ipa(
        &self,
        udid: &DeviceId,
        ipa_path: &HostPath,
        progress_tx: flume::Sender<InstallProgress>,
        cancel: CancellationToken,
    ) -> KyoResult<()> {
        if cancel.is_cancelled() {
            return Err(KyoError::Cancelled);
        }
        let addr = Self::resolve_addr();
        let mut muxer = addr.connect(0).await.map_err(|e| KyoError::Device {
            code: "DEV_USBMUX_UNAVAILABLE",
            udid: Some(udid.as_str().to_owned()),
            message: e.to_string(),
        })?;
        let dev = muxer
            .get_device(udid.as_str())
            .await
            .map_err(|e| KyoError::Device {
                code: "DEV_NOT_FOUND",
                udid: Some(udid.as_str().to_owned()),
                message: e.to_string(),
            })?;
        let provider = dev.to_provider(addr, "kyo-ide-install");
        let path = ipa_path.as_path().to_path_buf();

        tokio::select! {
            _ = cancel.cancelled() => Err(KyoError::Cancelled),
            res = install_package_with_callback(
                &provider,
                path,
                None,
                move |(pct, tx): (u64, flume::Sender<InstallProgress>)| async move {
                    let _ = tx.try_send(InstallProgress {
                        percent: pct.min(100) as u8,
                        status: if pct >= 100 { "Complete".to_owned() } else { "Installing".to_owned() },
                    });
                },
                progress_tx,
            ) => res.map_err(|e| KyoError::Device {
                code: "DEV_INSTALL_FAILED",
                udid: Some(udid.as_str().to_owned()),
                message: e.to_string(),
            }),
        }
    }

    async fn launch_app(
        &self,
        udid: &DeviceId,
        bundle_id: &str,
        env: &[(String, String)],
        cancel: CancellationToken,
    ) -> KyoResult<Option<u32>> {
        if cancel.is_cancelled() {
            return Err(KyoError::Cancelled);
        }
        let addr = Self::resolve_addr();
        let mut muxer = addr.connect(0).await.map_err(|e| KyoError::Device {
            code: "DEV_USBMUX_UNAVAILABLE",
            udid: Some(udid.as_str().to_owned()),
            message: e.to_string(),
        })?;
        let dev = muxer
            .get_device(udid.as_str())
            .await
            .map_err(|e| KyoError::Device {
                code: "DEV_NOT_FOUND",
                udid: Some(udid.as_str().to_owned()),
                message: e.to_string(),
            })?;
        let provider = dev.to_provider(addr, "kyo-ide-launch");

        let launch_task = tokio::spawn(launch_app_via_rsd(
            provider,
            bundle_id.to_owned(),
            env.to_vec(),
        ));
        let abort = launch_task.abort_handle();

        tokio::select! {
            _ = cancel.cancelled() => {
                abort.abort();
                Err(KyoError::Cancelled)
            }
            res = launch_task => match res {
                Ok(Ok(pid)) => Ok(pid),
                Ok(Err(e)) => Err(KyoError::Device {
                    code: "DEV_LAUNCH_FAILED",
                    udid: Some(udid.as_str().to_owned()),
                    message: e.to_string(),
                }),
                Err(join_err) => Err(KyoError::Device {
                    code: "DEV_LAUNCH_FAILED",
                    udid: Some(udid.as_str().to_owned()),
                    message: join_err.to_string(),
                }),
            },
        }
    }

    async fn stream_syslog(
        &self,
        udid: &DeviceId,
        filter_process: Option<String>,
        log_tx: flume::Sender<LogEntry>,
        cancel: CancellationToken,
    ) -> KyoResult<()> {
        let addr = Self::resolve_addr();
        let mut muxer = addr.connect(0).await.map_err(|e| KyoError::Device {
            code: "DEV_USBMUX_UNAVAILABLE",
            udid: Some(udid.as_str().to_owned()),
            message: e.to_string(),
        })?;
        let dev = muxer
            .get_device(udid.as_str())
            .await
            .map_err(|e| KyoError::Device {
                code: "DEV_NOT_FOUND",
                udid: Some(udid.as_str().to_owned()),
                message: e.to_string(),
            })?;
        let provider = dev.to_provider(addr, "kyo-ide-syslog");
        let mut relay = SyslogRelayClient::connect(&provider)
            .await
            .map_err(|e| KyoError::Device {
                code: "DEV_SYSLOG_FAILED",
                udid: Some(udid.as_str().to_owned()),
                message: e.to_string(),
            })?;

        let filter_lower = filter_process.map(|s| s.to_lowercase());
        loop {
            tokio::select! {
                _ = cancel.cancelled() => return Ok(()),
                res = relay.next() => match res {
                    Ok(raw) => {
                        let (process, level, message) = parse_syslog_line(&raw);
                        if let Some(ref f) = filter_lower {
                            let proc_match = process.as_deref().is_some_and(|p| p.to_lowercase().contains(f));
                            let msg_match = message.to_lowercase().contains(f);
                            if !proc_match && !msg_match {
                                continue;
                            }
                        }
                        let entry = LogEntry {
                            seq: self.next_seq(),
                            timestamp_ms: chrono::Utc::now().timestamp_millis(),
                            stream: LogStreamKind::Syslog,
                            level,
                            process,
                            message,
                        };
                        // Bounded channel: drop silently under extreme burst rather than blocking reader.
                        let _ = log_tx.try_send(entry);
                    }
                    Err(err) => {
                        return Err(KyoError::Device {
                            code: "DEV_SYSLOG_DISCONNECTED",
                            udid: Some(udid.as_str().to_owned()),
                            message: err.to_string(),
                        });
                    }
                }
            }
        }
    }

    async fn forward_port(
        &self,
        udid: &DeviceId,
        device_port: u16,
        preferred_local_port: Option<u16>,
    ) -> KyoResult<PortForwardHandle> {
        let addr = Self::resolve_addr();
        start_usb_port_forward(addr, udid.clone(), device_port, preferred_local_port).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ios_version_with_missing_patch() {
        assert_eq!(parse_ios_version("18.2"), semver::Version::new(18, 2, 0));
        assert_eq!(
            parse_ios_version("17.5.1"),
            semver::Version::new(17, 5, 1)
        );
    }

    #[test]
    fn parses_syslog_line_process_and_level() {
        let raw = "Dec 27 11:45:01 iPhone SpringBoard[62] <Error>: failed to launch\n";
        let (proc_name, level, msg) = parse_syslog_line(raw);
        assert_eq!(proc_name.as_deref(), Some("SpringBoard"));
        assert_eq!(level, LogLevel::Error);
        assert!(!msg.ends_with('\n'));
    }
}
