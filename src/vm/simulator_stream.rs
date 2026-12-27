//! Optional RFB/VNC stream helper for previewing the guest iOS Simulator screen.
//! Compiled strictly under `--features simulator-vnc` so the default release binary stays lean.

use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;

use crate::error::{KyoError, KyoResult};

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
