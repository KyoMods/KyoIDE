use crate::types::DeviceId;

/// Tracks an active iOS 17+ CoreDeviceProxy / RemoteXPC tunnel session.
/// Full tunnel handshake + DVT app launch is wired in Phase 3.
#[derive(Debug)]
pub struct TunnelSession {
    pub udid: DeviceId,
    pub rsd_port: Option<u16>,
}

impl TunnelSession {
    pub fn placeholder(udid: DeviceId) -> Self {
        Self {
            udid,
            rsd_port: None,
        }
    }
}
