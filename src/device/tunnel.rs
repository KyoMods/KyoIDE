use crate::types::DeviceId;

/// Tracks a cached iOS 17+ CoreDeviceProxy / RemoteXPC tunnel record per device.
/// Active software-tunnel handshakes and RSD service lookups run on demand inside
/// `IdeviceManager` (`launch_app_via_rsd`) and invalidate when a device detaches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunnelSession {
    pub udid: DeviceId,
    pub rsd_port: Option<u16>,
}

impl TunnelSession {
    pub fn new(udid: DeviceId, rsd_port: Option<u16>) -> Self {
        Self { udid, rsd_port }
    }
}
