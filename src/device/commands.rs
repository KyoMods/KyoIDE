use idevice::IdeviceService;
use idevice::diagnostics_relay::DiagnosticsRelayClient;
use idevice::installation_proxy::InstallationProxyClient;
use idevice::misagent::MisagentClient;
use idevice::usbmuxd::UsbmuxdAddr;
use tokio_util::sync::CancellationToken;

use crate::error::{KyoError, KyoResult};
use crate::types::DeviceId;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledApp {
    pub bundle_id: String,
    pub name: String,
    pub version: String,
}

async fn connect_provider(
    udid: &DeviceId,
    label: &'static str,
) -> KyoResult<idevice::provider::UsbmuxdProvider> {
    let addr = UsbmuxdAddr::from_env_var().unwrap_or_default();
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
    Ok(dev.to_provider(addr, label))
}

/// Lists user-installed apps on `udid` via `installation_proxy`.
pub async fn list_installed_apps(
    udid: &DeviceId,
    cancel: CancellationToken,
) -> KyoResult<Vec<InstalledApp>> {
    if cancel.is_cancelled() {
        return Err(KyoError::Cancelled);
    }
    let provider = connect_provider(udid, "kyo-ide-apps").await?;
    let mut client = tokio::select! {
        _ = cancel.cancelled() => return Err(KyoError::Cancelled),
        res = InstallationProxyClient::connect(&provider) => res.map_err(|e| KyoError::Device {
            code: "DEV_APPS_FAILED",
            udid: Some(udid.as_str().to_owned()),
            message: e.to_string(),
        })?,
    };
    let map = tokio::select! {
        _ = cancel.cancelled() => return Err(KyoError::Cancelled),
        res = client.get_apps(Some("User"), None) => res.map_err(|e| KyoError::Device {
            code: "DEV_APPS_FAILED",
            udid: Some(udid.as_str().to_owned()),
            message: e.to_string(),
        })?,
    };
    let mut apps = Vec::with_capacity(map.len());
    for (bundle_id, val) in map {
        let dict = val.as_dictionary();
        let name = dict
            .and_then(|d| {
                d.get("CFBundleDisplayName")
                    .or_else(|| d.get("CFBundleName"))
                    .and_then(plist::Value::as_string)
            })
            .unwrap_or(&bundle_id)
            .to_owned();
        let version = dict
            .and_then(|d| {
                d.get("CFBundleShortVersionString")
                    .or_else(|| d.get("CFBundleVersion"))
                    .and_then(plist::Value::as_string)
            })
            .unwrap_or("")
            .to_owned();
        apps.push(InstalledApp {
            bundle_id,
            name,
            version,
        });
    }
    apps.sort_by_key(|a| a.name.to_lowercase());
    Ok(apps)
}

/// Uninstalls `bundle_id` from `udid` via `installation_proxy`.
pub async fn uninstall_app(
    udid: &DeviceId,
    bundle_id: &str,
    cancel: CancellationToken,
) -> KyoResult<()> {
    if cancel.is_cancelled() {
        return Err(KyoError::Cancelled);
    }
    let provider = connect_provider(udid, "kyo-ide-uninstall").await?;
    let mut client = InstallationProxyClient::connect(&provider)
        .await
        .map_err(|e| KyoError::Device {
            code: "DEV_UNINSTALL_FAILED",
            udid: Some(udid.as_str().to_owned()),
            message: e.to_string(),
        })?;
    tokio::select! {
        _ = cancel.cancelled() => Err(KyoError::Cancelled),
        res = client.uninstall(bundle_id, None) => res.map_err(|e| KyoError::Device {
            code: "DEV_UNINSTALL_FAILED",
            udid: Some(udid.as_str().to_owned()),
            message: e.to_string(),
        }),
    }
}

/// Returns the number of installed provisioning profiles on `udid` via `misagent`.
pub async fn list_provisioning_profiles_count(
    udid: &DeviceId,
    cancel: CancellationToken,
) -> KyoResult<usize> {
    if cancel.is_cancelled() {
        return Err(KyoError::Cancelled);
    }
    let provider = connect_provider(udid, "kyo-ide-misagent").await?;
    let mut client = MisagentClient::connect(&provider)
        .await
        .map_err(|e| KyoError::Device {
            code: "DEV_MISAGENT_FAILED",
            udid: Some(udid.as_str().to_owned()),
            message: e.to_string(),
        })?;
    let profiles = tokio::select! {
        _ = cancel.cancelled() => return Err(KyoError::Cancelled),
        res = client.copy_all() => res.map_err(|e| KyoError::Device {
            code: "DEV_MISAGENT_FAILED",
            udid: Some(udid.as_str().to_owned()),
            message: e.to_string(),
        })?,
    };
    Ok(profiles.len())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DevicePowerAction {
    Restart,
    Shutdown,
    Sleep,
}

/// Sends a restart, shutdown, or sleep command via `diagnostics_relay`.
pub async fn send_power_action(
    udid: &DeviceId,
    action: DevicePowerAction,
    cancel: CancellationToken,
) -> KyoResult<()> {
    if cancel.is_cancelled() {
        return Err(KyoError::Cancelled);
    }
    let provider = connect_provider(udid, "kyo-ide-diag").await?;
    let mut client = DiagnosticsRelayClient::connect(&provider)
        .await
        .map_err(|e| KyoError::Device {
            code: "DEV_DIAG_FAILED",
            udid: Some(udid.as_str().to_owned()),
            message: e.to_string(),
        })?;
    let res = match action {
        DevicePowerAction::Restart => client.restart().await,
        DevicePowerAction::Shutdown => client.shutdown().await,
        DevicePowerAction::Sleep => client.sleep().await,
    };
    res.map_err(|e| KyoError::Device {
        code: "DEV_DIAG_FAILED",
        udid: Some(udid.as_str().to_owned()),
        message: e.to_string(),
    })
}
