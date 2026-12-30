//! Optional RFB/VNC stream helper for previewing the guest iOS Simulator screen.
//! Compiled under `--features simulator-vnc` so the default release binary stays lean.

use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio_util::sync::CancellationToken;

use crate::error::{KyoError, KyoResult};
use crate::vm::vnc_client::{VncEvent, VncInput, run_vnc_session};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VncBanner {
    pub endpoint: String,
    pub protocol_version: String,
}

/// Connects to a localhost VNC/RFB endpoint and reads the server protocol greeting.
pub async fn probe_vnc_endpoint(host: &str, port: u16) -> KyoResult<VncBanner> {
    let endpoint = format!("{host}:{port}");
    let mut stream = tokio::time::timeout(Duration::from_secs(3), TcpStream::connect(&endpoint))
        .await
        .map_err(|_| KyoError::Vm {
            code: "VNC_TIMEOUT",
            message: format!("Timed out connecting to VNC endpoint {endpoint}"),
        })?
        .map_err(|e| KyoError::Vm {
            code: "VNC_CONNECT_FAILED",
            message: format!("{endpoint}: {e}"),
        })?;
    let mut buf = [0u8; 12];
    let n = tokio::time::timeout(Duration::from_secs(3), stream.read(&mut buf))
        .await
        .map_err(|_| KyoError::Vm {
            code: "VNC_READ_TIMEOUT",
            message: format!("Timed out reading RFB banner from {endpoint}"),
        })??;
    let version = String::from_utf8_lossy(&buf[..n]).trim().to_owned();
    if !version.starts_with("RFB ") {
        return Err(KyoError::Vm {
            code: "VNC_BAD_BANNER",
            message: format!("Unexpected banner from {endpoint}: {version}"),
        });
    }
    Ok(VncBanner {
        endpoint,
        protocol_version: version,
    })
}

/// Streams live RFB 3.8 frames and forwards pointer/keyboard events to the guest VM VNC server.
pub async fn stream_vnc_frames(
    host: String,
    port: u16,
    input_rx: flume::Receiver<VncInput>,
    ev_tx: flume::Sender<VncEvent>,
    cancel: CancellationToken,
) {
    run_vnc_session(host, port, input_rx, ev_tx, cancel).await;
}
