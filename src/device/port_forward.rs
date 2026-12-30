use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use crate::device::manager::PortForwardHandle;
use crate::error::{KyoError, KyoResult};
use crate::types::DeviceId;
use idevice::usbmuxd::UsbmuxdAddr;

/// Starts a loopback TCP listener forwarding connections over USB `usbmuxd`
/// to `device_port` on `udid` (e.g. `:22` for jailbroken SSH or debugserver).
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
                    tokio::spawn(async move {
                        let Ok(mut mux) = conn_addr.connect(0).await else {
                            return;
                        };
                        let Ok(dev) = mux.get_device(conn_udid.as_str()).await else {
                            return;
                        };
                        let Ok(mux2) = conn_addr.connect(0).await else {
                            return;
                        };
                        let Ok(idev) = mux2.connect_to_device(dev.device_id, device_port, "kyo-fwd").await else {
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
