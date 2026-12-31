use std::sync::Arc;

use tokio::net::TcpListener;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::device::manager::PortForwardHandle;
use crate::error::{KyoError, KyoResult};
use crate::types::DeviceId;
use idevice::usbmuxd::UsbmuxdAddr;

async fn connect_device_port(
    addr: &UsbmuxdAddr,
    udid: &str,
    device_port: u16,
    cached_dev_id: &Mutex<Option<u32>>,
) -> Option<idevice::Idevice> {
    let cached = *cached_dev_id.lock().await;
    if let Some(dev_id) = cached
        && let Ok(mux) = addr.connect(0).await
        && let Ok(idev) = mux.connect_to_device(dev_id, device_port, "kyo-fwd").await
    {
        return Some(idev);
    }

    let mut mux = addr.connect(0).await.ok()?;
    let dev = mux.get_device(udid).await.ok()?;
    *cached_dev_id.lock().await = Some(dev.device_id);
    let mux2 = addr.connect(0).await.ok()?;
    mux2.connect_to_device(dev.device_id, device_port, "kyo-fwd")
        .await
        .ok()
}

/// Starts a loopback TCP listener forwarding connections over USB `usbmuxd`
/// to `device_port` on `udid` (e.g. `:22` for jailbroken SSH or `:8100` for WDA).
pub async fn start_usb_port_forward(
    addr: UsbmuxdAddr,
    udid: DeviceId,
    device_port: u16,
    preferred_local_port: Option<u16>,
) -> KyoResult<PortForwardHandle> {
    let bind_addr = format!("127.0.0.1:{}", preferred_local_port.unwrap_or(0));
    let listener = TcpListener::bind(&bind_addr).await.map_err(|e| KyoError::Device {
        code: "DEV_FWD_BIND_FAILED",
        udid: Some(udid.as_str().to_owned()),
        message: format!("{bind_addr}: {e}"),
    })?;
    let local_port = listener.local_addr()?.port();
    let cancel = CancellationToken::new();
    let task_cancel = cancel.clone();
    let task_udid = udid.clone();
    let cached_dev_id = Arc::new(Mutex::new(None::<u32>));

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = task_cancel.cancelled() => break,
                accepted = listener.accept() => {
                    let Ok((mut client, _)) = accepted else {
                        break;
                    };
                    let _ = client.set_nodelay(true);
                    let conn_addr = addr.clone();
                    let conn_udid = task_udid.clone();
                    let conn_cancel = task_cancel.clone();
                    let conn_cache = Arc::clone(&cached_dev_id);
                    tokio::spawn(async move {
                        let Some(idev) = connect_device_port(
                            &conn_addr,
                            conn_udid.as_str(),
                            device_port,
                            &conn_cache,
                        )
                        .await
                        else {
                            return;
                        };
                        let Some(mut remote) = idev.get_socket() else {
                            return;
                        };
                        tokio::select! {
                            _ = conn_cancel.cancelled() => {}
                            _ = tokio::io::copy_bidirectional(&mut client, &mut remote) => {}
                        }
                    });
                }
            }
        }
    });

    Ok(PortForwardHandle {
        local_port,
        device_port,
        cancel,
    })
}
