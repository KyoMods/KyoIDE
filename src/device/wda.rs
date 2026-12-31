//! WebDriverAgent HTTP/1.1 keep-alive & MJPEG client supporting both USB (`usbmuxd`)
//! and direct Wi-Fi TCP connections, plus true multi-point W3C touch gestures.

use std::time::Duration;

use idevice::usbmuxd::{Connection, UsbmuxdAddr};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_util::sync::CancellationToken;

use crate::device::manager::PortForwardHandle;
use crate::device::port_forward::start_usb_port_forward;
use crate::error::{KyoError, KyoResult};
use crate::types::DeviceId;

pub const DEFAULT_WDA_PORT: u16 = 8100;
pub const DEFAULT_MJPEG_PORT: u16 = 9100;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
const STATUS_TIMEOUT: Duration = Duration::from_secs(3);
const SESSION_CREATE_TIMEOUT: Duration = Duration::from_secs(10);
const ACTION_TIMEOUT: Duration = Duration::from_secs(8);
const HTTP_TIMEOUT: Duration = Duration::from_secs(8);
const DELETE_SESSION_TIMEOUT: Duration = Duration::from_millis(450);
const WINDOW_SIZE_TIMEOUT: Duration = Duration::from_millis(1500);
const MAX_HTTP_RESPONSE: usize = 16 * 1024 * 1024;
const MAX_MJPEG_BUFFER: usize = 8 * 1024 * 1024;
/// Each `pointerMove` in WDA's `FBW3CActionsSynthesizer` resolves an `XCUICoordinate.screenPoint`
/// via `testmanagerd` (~100–120 ms each). Keep straight swipes to 2 points and curved drags <= 4.
const MAX_GESTURE_POINTS: usize = 4;
const STRAIGHT_SWIPE_DEV_PT: f32 = 22.0;
const MAX_SYNTHETIC_SWIPE_MS: u64 = 240;

/// Transport endpoint for a WebDriverAgent session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WdaEndpoint {
    /// Forward over USB `usbmuxd` for the given device UDID.
    Usb(DeviceId),
    /// Direct TCP connection over Wi-Fi/LAN to `<host>:<wda_port>` (and `<host>:<mjpeg_port>`).
    Wifi {
        host: String,
        udid: Option<DeviceId>,
    },
}

/// Lock-free target descriptor used by background PNG screenshot fallback polling.
#[derive(Debug, Clone)]
pub struct WdaTarget {
    pub host: String,
    pub port: u16,
    pub device_port: u16,
    pub udid: Option<DeviceId>,
    pub is_wifi: bool,
}

/// One sampled pointer coordinate in iOS logical points with relative timestamp.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TouchPoint {
    pub x: f32,
    pub y: f32,
    pub t_ms: u64,
}

#[derive(Debug, Clone)]
pub enum WdaStreamEvent {
    Frame {
        width: u32,
        height: u32,
        png_or_jpeg: Vec<u8>,
        is_png: bool,
        bgra: Vec<u8>,
    },
    MjpegUnavailable(String),
    Error(String),
    Stopped,
}

/// Parses a user-entered Wi-Fi WDA address (`192.168.1.42`, `192.168.1.42:8100`,
/// `http://iphone.local:8100/`, `[::1]:8100`) into `(host, port)`.
pub fn parse_wifi_host(input: &str, default_port: u16) -> KyoResult<(String, u16)> {
    let trimmed = input.trim();
    let without_scheme = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
        .unwrap_or(trimmed);
    let authority = without_scheme
        .split('/')
        .next()
        .unwrap_or("")
        .trim();
    if authority.is_empty() {
        return Err(KyoError::Device {
            code: "WDA_BAD_HOST",
            udid: None,
            message: "Enter the iPhone Wi-Fi IP or hostname (e.g. 192.168.1.42).".to_owned(),
        });
    }

    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let Some((h, after)) = rest.split_once(']') else {
            return Err(KyoError::Device {
                code: "WDA_BAD_HOST",
                udid: None,
                message: format!("Invalid IPv6 address: {authority}"),
            });
        };
        let port = if let Some(p_str) = after.strip_prefix(':') {
            parse_port(p_str, authority)?
        } else if after.is_empty() {
            default_port
        } else {
            return Err(KyoError::Device {
                code: "WDA_BAD_HOST",
                udid: None,
                message: format!("Invalid Wi-Fi address: {authority}"),
            });
        };
        (h.to_owned(), port)
    } else if let Some((h, p_str)) = authority.rsplit_once(':')
        && !h.contains(':')
    {
        (h.trim().to_owned(), parse_port(p_str, authority)?)
    } else {
        (authority.to_owned(), default_port)
    };

    if host.is_empty() {
        return Err(KyoError::Device {
            code: "WDA_BAD_HOST",
            udid: None,
            message: "Wi-Fi host cannot be empty.".to_owned(),
        });
    }
    Ok((host, port))
}

fn parse_port(raw: &str, authority: &str) -> KyoResult<u16> {
    raw.trim()
        .parse::<u16>()
        .ok()
        .filter(|p| *p > 0)
        .ok_or_else(|| KyoError::Device {
            code: "WDA_BAD_HOST",
            udid: None,
            message: format!("Invalid port in Wi-Fi address: {authority}"),
        })
}

/// Checks `usbmuxd` for a Wi-Fi-synced device's LAN IP address, if present.
pub async fn resolve_device_wifi_ip(udid: &DeviceId) -> Option<String> {
    let addr = UsbmuxdAddr::from_env_var().unwrap_or_default();
    let mut mux = addr.connect(0).await.ok()?;
    let devices = mux.get_devices().await.ok()?;
    // Prefer an explicit Network entry for this UDID when both USB and Wi-Fi entries exist.
    devices.into_iter().find_map(|d| {
        if d.udid == udid.as_str()
            && let Connection::Network(ip) = d.connection_type
        {
            Some(ip.to_string())
        } else {
            None
        }
    })
}

/// Returns `(w, h)` oriented to match the framebuffer aspect ratio (handles rotation seamlessly).
pub fn effective_logical_size(logical: (f32, f32), fb_size: (u32, u32)) -> (f32, f32) {
    let (lw, lh) = logical;
    let (fw, fh) = fb_size;
    if fw == 0 || fh == 0 || lw <= 1.0 || lh <= 1.0 {
        return logical;
    }
    let logical_landscape = lw > lh;
    let fb_landscape = fw > fh;
    if logical_landscape != fb_landscape {
        (lh, lw)
    } else {
        (lw, lh)
    }
}

/// Downsamples a raw pointer trail to at most `max_points` while preserving endpoints.
pub fn downsample_path(points: &[TouchPoint], max_points: usize) -> Vec<TouchPoint> {
    let cap = max_points.max(2);
    if points.len() <= cap {
        return points.to_vec();
    }
    let mut out = Vec::with_capacity(cap);
    let last_idx = points.len() - 1;
    for i in 0..cap {
        let idx = (i * last_idx) / (cap - 1);
        out.push(points[idx]);
    }
    out
}

/// Collapses near-straight swipes to 2 endpoints (cutting ~1s of per-point WDA IPC)
/// while keeping up to `max_points` waypoints for genuinely curved gestures.
pub fn simplify_gesture_path(points: &[TouchPoint], max_points: usize) -> Vec<TouchPoint> {
    if points.len() <= 2 {
        return points.to_vec();
    }
    let first = points[0];
    let last = points[points.len() - 1];
    let dx = last.x - first.x;
    let dy = last.y - first.y;
    let chord_len = dx.hypot(dy);
    let max_dev = if chord_len <= 1.0 {
        points
            .iter()
            .skip(1)
            .take(points.len().saturating_sub(2))
            .map(|p| (p.x - first.x).hypot(p.y - first.y))
            .fold(0.0f32, f32::max)
    } else {
        points
            .iter()
            .skip(1)
            .take(points.len().saturating_sub(2))
            .map(|p| ((p.x - first.x) * dy - (p.y - first.y) * dx).abs() / chord_len)
            .fold(0.0f32, f32::max)
    };
    if max_dev < STRAIGHT_SWIPE_DEV_PT {
        return vec![first, last];
    }
    downsample_path(points, max_points.clamp(2, MAX_GESTURE_POINTS))
}

fn wda_not_running_error(target: &WdaTarget) -> KyoError {
    if target.is_wifi {
        KyoError::Device {
            code: "WDA_NOT_RUNNING",
            udid: target.udid.as_ref().map(|u| u.as_str().to_owned()),
            message: format!(
                "WebDriverAgent is unreachable over Wi-Fi at {}:{}. Verify the iPhone IP, keep both devices on the same network, and start WebDriverAgentRunner.",
                target.host, target.device_port
            ),
        }
    } else {
        KyoError::Device {
            code: "WDA_NOT_RUNNING",
            udid: target.udid.as_ref().map(|u| u.as_str().to_owned()),
            message: format!(
                "WebDriverAgent is not running on this iPhone (USB port {} refused). Start WebDriverAgentRunner on the device first, or open Apps & idevice (works without WDA).",
                target.device_port
            ),
        }
    }
}

fn is_connection_closed_err(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::ConnectionRefused
            | std::io::ErrorKind::UnexpectedEof
            | std::io::ErrorKind::BrokenPipe
            | std::io::ErrorKind::ConnectionAborted
    )
}

async fn open_nodelay_stream(host: &str, port: u16) -> Result<TcpStream, std::io::Error> {
    let stream = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect((host, port)))
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "connect timed out"))??;
    let _ = stream.set_nodelay(true);
    Ok(stream)
}

/// Active WebDriverAgent session over USB port-forward or direct Wi-Fi TCP with HTTP keep-alive.
pub struct WdaSession {
    pub wda_fwd: Option<PortForwardHandle>,
    pub mjpeg_fwd: Option<PortForwardHandle>,
    pub session_id: Option<String>,
    pub logical_size: (f32, f32),
    /// Device Wi-Fi IP advertised by WDA `GET /status` (`value.ios.ip`), if available.
    pub detected_wifi_ip: Option<String>,
    target: WdaTarget,
    mjpeg_target: Option<(String, u16)>,
    mjpeg_enabled: bool,
    conn: Option<TcpStream>,
}

/// Returns `true` when WDA rejects a command because its session vanished or expired.
pub fn is_invalid_session_error(err: &KyoError) -> bool {
    let msg = err.to_string().to_ascii_lowercase();
    msg.contains("invalid session")
        || msg.contains("session does not exist")
        || msg.contains("no session")
        || msg.contains("invalid session id")
}

/// Returns the HID Consumer-page usage code (`0x0C`) for hardware volume buttons.
pub fn volume_button_hid_usage(name: &str) -> Option<u32> {
    match name.to_ascii_lowercase().as_str() {
        "volumeup" => Some(0xE9),
        "volumedown" => Some(0xEA),
        _ => None,
    }
}

/// Builds WDA's fast Appium settings payload that eliminates XCTest's default 2s
/// animation cool-off, deep AX snapshot stalls, and 9s+ `auto` active-app lookups
/// inside heavy animated apps (e.g. TikTok/Reels/games).
pub fn fast_appium_settings(mjpeg_enabled: bool) -> Value {
    let mjpeg_fps = if mjpeg_enabled { 30 } else { 1 };
    json!({
        "settings": {
            "waitForIdleTimeout": 0,
            "animationCoolOffTimeout": 0,
            "actionAcknowledgmentTimeout": 0,
            "waitForQuiescence": false,
            "shouldWaitForQuiescence": false,
            "shouldUseTestManagerForVisibilityDetection": false,
            "shouldUseCompactResponses": true,
            "respectSystemAlerts": false,
            "accessibilityDeadline": 0.5,
            "snapshotMaxDepth": 1,
            "defaultActiveApplication": "com.apple.springboard",
            "maxTypingFrequency": 240,
            "mjpegServerFramerate": mjpeg_fps,
            "mjpegScalingFactor": 50,
            "mjpegServerScreenshotQuality": 55
        }
    })
}

/// Extracts `value.ios.ip` from a WDA `GET /status` JSON payload.
pub fn parse_status_wifi_ip(val: &Value) -> Option<String> {
    val.pointer("/value/ios/ip")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

/// Briefly probes WDA over USB `usbmuxd` (`GET /status`) to read the iPhone's Wi-Fi IP.
pub async fn probe_usb_wifi_ip(udid: &DeviceId, wda_device_port: u16) -> Option<String> {
    let addr = UsbmuxdAddr::from_env_var().unwrap_or_default();
    let fwd = start_usb_port_forward(addr, udid.clone(), wda_device_port, None)
        .await
        .ok()?;
    let target = WdaTarget {
        host: "127.0.0.1".to_owned(),
        port: fwd.local_port,
        device_port: wda_device_port,
        udid: Some(udid.clone()),
        is_wifi: false,
    };
    let ip = WdaSession::http_json_oneshot(&target, "GET", "/status", None)
        .await
        .ok()
        .and_then(|v| parse_status_wifi_ip(&v));
    fwd.cancel.cancel();
    ip
}

impl WdaSession {
    /// Connects to WDA via USB `usbmuxd` or direct Wi-Fi TCP and verifies `GET /status`.
    pub async fn connect(
        endpoint: WdaEndpoint,
        wda_device_port: u16,
        mjpeg_device_port: Option<u16>,
    ) -> KyoResult<Self> {
        let (target, wda_fwd, mjpeg_fwd, mjpeg_target) = match endpoint {
            WdaEndpoint::Usb(udid) => {
                let addr = UsbmuxdAddr::from_env_var().unwrap_or_default();
                let fwd = start_usb_port_forward(addr.clone(), udid.clone(), wda_device_port, None)
                    .await?;
                let local_port = fwd.local_port;
                let mjpeg_fwd = match mjpeg_device_port {
                    Some(mp) => Some(start_usb_port_forward(addr, udid.clone(), mp, None).await?),
                    None => None,
                };
                let mjpeg_target = mjpeg_fwd
                    .as_ref()
                    .map(|m| ("127.0.0.1".to_owned(), m.local_port));
                let target = WdaTarget {
                    host: "127.0.0.1".to_owned(),
                    port: local_port,
                    device_port: wda_device_port,
                    udid: Some(udid),
                    is_wifi: false,
                };
                (target, Some(fwd), mjpeg_fwd, mjpeg_target)
            }
            WdaEndpoint::Wifi { host, udid } => {
                let mjpeg_target = mjpeg_device_port.map(|mp| (host.clone(), mp));
                let target = WdaTarget {
                    host,
                    port: wda_device_port,
                    device_port: wda_device_port,
                    udid,
                    is_wifi: true,
                };
                (target, None, None, mjpeg_target)
            }
        };

        let mut this = Self {
            wda_fwd,
            mjpeg_fwd,
            session_id: None,
            logical_size: (393.0, 852.0),
            detected_wifi_ip: None,
            target,
            mjpeg_target,
            mjpeg_enabled: mjpeg_device_port.is_some(),
            conn: None,
        };

        let status_val = match this.http_json_timeout("GET", "/status", None, STATUS_TIMEOUT).await {
            Ok(v) => v,
            Err(err) => {
                this.shutdown();
                return Err(err);
            }
        };
        this.detected_wifi_ip = parse_status_wifi_ip(&status_val);

        if let Err(err) = this.create_fast_session().await {
            tracing::warn!(%err, "initial WDA fast session creation failed; retrying on first command");
        }
        if this.session_id.is_some() {
            let _ = this.refresh_window_size().await;
        }
        Ok(this)
    }

    async fn create_fast_session(&mut self) -> KyoResult<String> {
        // Binding to SpringBoard with `forceAppLaunch: false` and `shouldTerminateApp: false`
        // keeps the user's current foreground app untouched while letting `FBSession.activeApplication`
        // short-circuit in ~3 ms instead of stalling up to 10 s probing animated foreground apps.
        let fast_caps = json!({
            "capabilities": {
                "alwaysMatch": {
                    "bundleId": "com.apple.springboard",
                    "forceAppLaunch": false,
                    "shouldTerminateApp": false,
                    "shouldWaitForQuiescence": false,
                    "disableAutomaticScreenshots": true,
                    "shouldUseSingletonTestManager": true,
                    "eventloopIdleDelaySec": 0,
                    "waitForIdleTimeout": 0,
                    "animationCoolOffTimeout": 0,
                    "actionAcknowledgmentTimeout": 0,
                    "accessibilityDeadline": 0.5
                }
            }
        });
        let val = self
            .http_json_timeout("POST", "/session", Some(fast_caps), SESSION_CREATE_TIMEOUT)
            .await?;
        let id = val
            .pointer("/sessionId")
            .or_else(|| val.pointer("/value/sessionId"))
            .and_then(Value::as_str)
            .ok_or_else(|| KyoError::Device {
                code: "WDA_NO_SESSION",
                udid: self.target.udid.as_ref().map(|u| u.as_str().to_owned()),
                message: "WebDriverAgent did not return a sessionId.".to_owned(),
            })?
            .to_owned();
        self.session_id = Some(id.clone());

        // Eliminate XCTest's default 2s animation cool-off and idle/quiescence stalls
        // so taps/swipes stay responsive even inside live video feeds (e.g. TikTok/Reels).
        if let Err(err) = self
            .http_json_timeout(
                "POST",
                &format!("/session/{id}/appium/settings"),
                Some(fast_appium_settings(self.mjpeg_enabled)),
                ACTION_TIMEOUT,
            )
            .await
        {
            tracing::warn!(%err, session_id = %id, "failed to apply fast WDA appium/settings");
        }
        Ok(id)
    }

    fn should_recover_session(err: &KyoError) -> bool {
        // Never reset & replay on `WDA_TIMEOUT`: dropping the TCP socket does not cancel
        // WDA's in-flight XCTest synthesis, so recreating a session queues behind it and
        // causes multi-second cascading timeouts + duplicate gestures.
        is_invalid_session_error(err)
    }

    async fn reset_fast_session(&mut self) -> KyoResult<String> {
        self.session_id = None;
        self.conn = None;
        self.create_fast_session().await
    }

    /// Backwards-compatible convenience wrapper for USB connections.
    pub async fn connect_usb(
        udid: DeviceId,
        wda_device_port: u16,
        mjpeg_device_port: Option<u16>,
    ) -> KyoResult<Self> {
        Self::connect(WdaEndpoint::Usb(udid), wda_device_port, mjpeg_device_port).await
    }

    /// Updates `logical_size` preferring `/wda/screen` (avoids slow AX snapshots on `/window/size`).
    pub async fn refresh_window_size(&mut self) -> KyoResult<(f32, f32)> {
        let id = self.ensure_session_id().await?;
        if let Ok(scr) = self
            .http_json_timeout("GET", &format!("/session/{id}/wda/screen"), None, WINDOW_SIZE_TIMEOUT)
            .await
            && let (Some(w), Some(h)) = (
                scr.pointer("/value/screenSize/width")
                    .or_else(|| scr.pointer("/value/width"))
                    .and_then(Value::as_f64),
                scr.pointer("/value/screenSize/height")
                    .or_else(|| scr.pointer("/value/height"))
                    .and_then(Value::as_f64),
            )
            && w > 1.0
            && h > 1.0
        {
            self.logical_size = (w as f32, h as f32);
            return Ok(self.logical_size);
        }
        let sz = self
            .http_json_timeout("GET", &format!("/session/{id}/window/size"), None, WINDOW_SIZE_TIMEOUT)
            .await?;
        if let (Some(w), Some(h)) = (
            sz.pointer("/value/width").and_then(Value::as_f64),
            sz.pointer("/value/height").and_then(Value::as_f64),
        ) && w > 1.0
            && h > 1.0
        {
            self.logical_size = (w as f32, h as f32);
        }
        Ok(self.logical_size)
    }

    /// Clones a lock-free screenshot target so polling never blocks touch commands on `Mutex`.
    pub fn screenshot_target(&self) -> WdaTarget {
        self.target.clone()
    }

    pub fn mjpeg_endpoint(&self) -> Option<(String, u16)> {
        self.mjpeg_target.clone()
    }

    pub fn is_wifi(&self) -> bool {
        self.target.is_wifi
    }

    pub fn host(&self) -> &str {
        &self.target.host
    }

    pub fn device_port(&self) -> u16 {
        self.target.device_port
    }

    /// Queries WDA `GET /status` over the keep-alive connection.
    pub async fn status(&mut self) -> KyoResult<Value> {
        self.http_json_timeout("GET", "/status", None, STATUS_TIMEOUT)
            .await
    }

    /// Captures a PNG screenshot and returns the raw whitespace-stripped base64 string.
    pub async fn screenshot_base64(&mut self) -> KyoResult<String> {
        let val = self.http_json("GET", "/screenshot", None).await?;
        let raw = val
            .pointer("/value")
            .and_then(Value::as_str)
            .ok_or_else(|| KyoError::Device {
                code: "WDA_BAD_SCREENSHOT",
                udid: self.target.udid.as_ref().map(|u| u.as_str().to_owned()),
                message: "WDA /screenshot did not return base64 PNG data.".to_owned(),
            })?;
        Ok(raw.chars().filter(|c| !c.is_ascii_whitespace()).collect())
    }

    pub async fn screenshot_png_at(target: &WdaTarget) -> KyoResult<Vec<u8>> {
        let val = Self::http_json_oneshot(target, "GET", "/screenshot", None).await?;
        let b64 = val
            .pointer("/value")
            .and_then(Value::as_str)
            .ok_or_else(|| KyoError::Device {
                code: "WDA_BAD_SCREENSHOT",
                udid: target.udid.as_ref().map(|u| u.as_str().to_owned()),
                message: "WDA /screenshot did not return base64 PNG data.".to_owned(),
            })?;
        decode_base64(b64).ok_or_else(|| KyoError::Device {
            code: "WDA_BAD_SCREENSHOT",
            udid: target.udid.as_ref().map(|u| u.as_str().to_owned()),
            message: "Invalid base64 payload from WDA /screenshot.".to_owned(),
        })
    }

    /// Best-effort `DELETE /session/{id}` before tearing down port forwards so WDA does
    /// not accumulate stale/hung sessions across reconnects or IDE restarts.
    pub async fn close(&mut self) {
        if let Some(id) = self.session_id.take() {
            let _ = self
                .http_json_timeout(
                    "DELETE",
                    &format!("/session/{id}"),
                    None,
                    DELETE_SESSION_TIMEOUT,
                )
                .await;
        }
        self.shutdown();
    }

    pub fn shutdown(&mut self) {
        self.conn = None;
        if let Some(ref fwd) = self.wda_fwd {
            fwd.cancel.cancel();
        }
        if let Some(ref m) = self.mjpeg_fwd {
            m.cancel.cancel();
        }
    }

    async fn ensure_session_id(&mut self) -> KyoResult<String> {
        if let Some(ref id) = self.session_id {
            return Ok(id.clone());
        }
        self.create_fast_session().await
    }

    async fn session_post_timeout(
        &mut self,
        suffix: &str,
        body: Value,
        timeout: Duration,
    ) -> KyoResult<Value> {
        let id = self.ensure_session_id().await?;
        let path = format!("/session/{id}{suffix}");
        match self.http_json_timeout("POST", &path, Some(body.clone()), timeout).await {
            Ok(v) => Ok(v),
            Err(err) if Self::should_recover_session(&err) => {
                tracing::warn!(%err, %suffix, "resetting WDA session after stall/expiry and retrying once");
                let new_id = self.reset_fast_session().await?;
                self.http_json_timeout("POST", &format!("/session/{new_id}{suffix}"), Some(body), timeout)
                    .await
            }
            Err(err) => Err(err),
        }
    }

    /// Sends an HTTP/1.1 JSON request over the persistent keep-alive socket, retrying once
    /// if a stale idle socket closed before returning any bytes.
    pub async fn http_json(
        &mut self,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> KyoResult<Value> {
        self.http_json_timeout(method, path, body, HTTP_TIMEOUT)
            .await
    }

    async fn http_json_timeout(
        &mut self,
        method: &str,
        path: &str,
        body: Option<Value>,
        timeout: Duration,
    ) -> KyoResult<Value> {
        let raw_body = body.map(|v| v.to_string()).unwrap_or_default();
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}:{}\r\nConnection: keep-alive\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{raw_body}",
            self.target.host,
            self.target.port,
            raw_body.len()
        );

        let had_cached = self.conn.is_some();
        match self.send_on_cached(&req, timeout).await {
            Ok(parsed) => Ok(parsed),
            Err(SendFailure::StaleBeforeReply) if had_cached => {
                self.conn = None;
                self.send_on_cached(&req, timeout)
                    .await
                    .map_err(|f| f.into_error(&self.target, method, path))
            }
            Err(other) => {
                self.conn = None;
                Err(other.into_error(&self.target, method, path))
            }
        }
    }

    async fn send_on_cached(&mut self, req: &str, timeout: Duration) -> Result<Value, SendFailure> {
        if self.conn.is_none() {
            let stream = open_nodelay_stream(&self.target.host, self.target.port)
                .await
                .map_err(SendFailure::Io)?;
            self.conn = Some(stream);
        }
        let stream = self.conn.as_mut().ok_or(SendFailure::StaleBeforeReply)?;
        let res = tokio::time::timeout(timeout, async {
            if let Err(err) = stream.write_all(req.as_bytes()).await {
                return Err(if is_connection_closed_err(&err) {
                    SendFailure::StaleBeforeReply
                } else {
                    SendFailure::Io(err)
                });
            }
            let mut buf = Vec::with_capacity(4096);
            let mut chunk = [0u8; 8192];
            loop {
                let n = match stream.read(&mut chunk).await {
                    Ok(n) => n,
                    Err(err) => {
                        return Err(if buf.is_empty() && is_connection_closed_err(&err) {
                            SendFailure::StaleBeforeReply
                        } else {
                            SendFailure::Io(err)
                        });
                    }
                };
                if n == 0 {
                    if buf.is_empty() {
                        return Err(SendFailure::StaleBeforeReply);
                    }
                    break;
                }
                if buf.len() + n > MAX_HTTP_RESPONSE {
                    return Err(SendFailure::Io(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "WDA response exceeded limit",
                    )));
                }
                buf.extend_from_slice(&chunk[..n]);
                if is_http_response_complete(&buf) {
                    break;
                }
            }
            Ok(buf)
        })
        .await
        .map_err(|_| SendFailure::Timeout)??;

        let parsed = parse_http_response_owned(&res).map_err(SendFailure::Protocol)?;
        if parsed.close_after {
            self.conn = None;
        }
        if parsed.status >= 400 {
            let msg = String::from_utf8_lossy(&parsed.body);
            return Err(SendFailure::Protocol(KyoError::Device {
                code: "WDA_STATUS_ERROR",
                udid: self.target.udid.as_ref().map(|u| u.as_str().to_owned()),
                message: format!("WDA returned HTTP {}: {}", parsed.status, msg.trim()),
            }));
        }
        if parsed.body.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&parsed.body).map_err(|e| {
            SendFailure::Protocol(KyoError::Device {
                code: "WDA_JSON_FAILED",
                udid: self.target.udid.as_ref().map(|u| u.as_str().to_owned()),
                message: format!("Invalid WDA JSON: {e}"),
            })
        })
    }

    async fn http_json_oneshot(
        target: &WdaTarget,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> KyoResult<Value> {
        let raw_body = body.map(|v| v.to_string()).unwrap_or_default();
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}:{}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{raw_body}",
            target.host,
            target.port,
            raw_body.len()
        );
        let resp = tokio::time::timeout(HTTP_TIMEOUT, async {
            let mut stream = open_nodelay_stream(&target.host, target.port).await?;
            stream.write_all(req.as_bytes()).await?;
            let mut buf = Vec::with_capacity(8192);
            let mut chunk = [0u8; 8192];
            loop {
                let n = stream.read(&mut chunk).await?;
                if n == 0 {
                    break;
                }
                if buf.len() + n > MAX_HTTP_RESPONSE {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "WDA response exceeded limit",
                    ));
                }
                buf.extend_from_slice(&chunk[..n]);
                if is_http_response_complete(&buf) {
                    break;
                }
            }
            Ok::<_, std::io::Error>(buf)
        })
        .await
        .map_err(|_| KyoError::Device {
            code: "WDA_TIMEOUT",
            udid: target.udid.as_ref().map(|u| u.as_str().to_owned()),
            message: format!("Timed out calling WDA {method} {path}"),
        })?
        .map_err(|e| {
            if is_connection_closed_err(&e) {
                wda_not_running_error(target)
            } else {
                KyoError::Device {
                    code: "WDA_HTTP_FAILED",
                    udid: target.udid.as_ref().map(|u| u.as_str().to_owned()),
                    message: format!("WDA unreachable on {}:{}: {e}", target.host, target.device_port),
                }
            }
        })?;

        if resp.is_empty() {
            return Err(wda_not_running_error(target));
        }
        let parsed = parse_http_response_owned(&resp)?;
        if parsed.status >= 400 {
            let msg = String::from_utf8_lossy(&parsed.body);
            return Err(KyoError::Device {
                code: "WDA_STATUS_ERROR",
                udid: target.udid.as_ref().map(|u| u.as_str().to_owned()),
                message: format!("WDA {method} {path} returned HTTP {}: {}", parsed.status, msg.trim()),
            });
        }
        if parsed.body.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&parsed.body).map_err(|e| KyoError::Device {
            code: "WDA_JSON_FAILED",
            udid: target.udid.as_ref().map(|u| u.as_str().to_owned()),
            message: format!("Invalid WDA JSON: {e}"),
        })
    }

    async fn post_actions(&mut self, actions: Vec<Value>) -> KyoResult<()> {
        self.post_actions_with_timeout(actions, ACTION_TIMEOUT).await
    }

    async fn post_actions_with_timeout(
        &mut self,
        actions: Vec<Value>,
        timeout: Duration,
    ) -> KyoResult<()> {
        let payload = json!({
            "actions": [{
                "type": "pointer",
                "id": "finger1",
                "parameters": { "pointerType": "touch" },
                "actions": actions,
            }]
        });
        let _ = self.session_post_timeout("/actions", payload, timeout).await?;
        Ok(())
    }

    pub async fn tap(&mut self, x: f32, y: f32) -> KyoResult<()> {
        self.post_actions(vec![
            json!({ "type": "pointerMove", "duration": 0, "x": x.round() as i32, "y": y.round() as i32 }),
            json!({ "type": "pointerDown", "button": 0 }),
            json!({ "type": "pause", "duration": 10 }),
            json!({ "type": "pointerUp", "button": 0 }),
        ])
        .await
    }

    pub async fn double_tap(&mut self, x: f32, y: f32) -> KyoResult<()> {
        let ix = x.round() as i32;
        let iy = y.round() as i32;
        self.post_actions(vec![
            json!({ "type": "pointerMove", "duration": 0, "x": ix, "y": iy }),
            json!({ "type": "pointerDown", "button": 0 }),
            json!({ "type": "pause", "duration": 15 }),
            json!({ "type": "pointerUp", "button": 0 }),
            json!({ "type": "pause", "duration": 40 }),
            json!({ "type": "pointerDown", "button": 0 }),
            json!({ "type": "pause", "duration": 15 }),
            json!({ "type": "pointerUp", "button": 0 }),
        ])
        .await
    }

    /// Press and hold at `(x, y)` for `duration_ms` (clamped to `450..=5000` ms).
    pub async fn long_press(&mut self, x: f32, y: f32, duration_ms: u64) -> KyoResult<()> {
        let hold = duration_ms.clamp(450, 5000);
        let timeout = ACTION_TIMEOUT.max(Duration::from_millis(hold.saturating_add(3000)));
        self.post_actions_with_timeout(
            vec![
                json!({ "type": "pointerMove", "duration": 0, "x": x.round() as i32, "y": y.round() as i32 }),
                json!({ "type": "pointerDown", "button": 0 }),
                json!({ "type": "pause", "duration": hold }),
                json!({ "type": "pointerUp", "button": 0 }),
            ],
            timeout,
        )
        .await
    }

    /// Replays a recorded pointer trajectory with optional initial hold (supports both
    /// natural curved swipes/flicks and iOS long-press-then-drag icon/slider manipulation).
    pub async fn gesture_path(
        &mut self,
        points: &[TouchPoint],
        hold_before_move_ms: u64,
    ) -> KyoResult<()> {
        let Some(first) = points.first().copied() else {
            return Ok(());
        };
        if points.len() == 1 {
            return if hold_before_move_ms >= 380 {
                self.long_press(first.x, first.y, hold_before_move_ms).await
            } else {
                self.tap(first.x, first.y).await
            };
        }
        let sampled = simplify_gesture_path(points, MAX_GESTURE_POINTS);
        let raw_span = sampled
            .last()
            .map_or(0, |last| last.t_ms.saturating_sub(first.t_ms));
        let max_span = if hold_before_move_ms >= 180 {
            600
        } else {
            MAX_SYNTHETIC_SWIPE_MS
        };
        let target_span = raw_span.clamp(55, max_span);
        let scale = if sampled.len() > 1 {
            target_span as f64 / (raw_span.max(1) as f64)
        } else {
            1.0
        };

        let mut actions = Vec::with_capacity(sampled.len() + 4);
        actions.push(json!({
            "type": "pointerMove",
            "duration": 0,
            "x": first.x.round() as i32,
            "y": first.y.round() as i32
        }));
        actions.push(json!({ "type": "pointerDown", "button": 0 }));
        if hold_before_move_ms >= 180 {
            actions.push(json!({
                "type": "pause",
                "duration": hold_before_move_ms.min(4000)
            }));
        }

        let mut prev_t = first.t_ms;
        for pt in sampled.iter().skip(1) {
            let raw_dt = pt.t_ms.saturating_sub(prev_t) as f64 * scale;
            let dt = (raw_dt.round() as u64).clamp(16, max_span);
            prev_t = pt.t_ms;
            actions.push(json!({
                "type": "pointerMove",
                "duration": dt,
                "x": pt.x.round() as i32,
                "y": pt.y.round() as i32
            }));
        }
        actions.push(json!({ "type": "pointerUp", "button": 0 }));
        let timeout = ACTION_TIMEOUT.max(Duration::from_millis(
            hold_before_move_ms
                .min(4000)
                .saturating_add(target_span)
                .saturating_add(3000),
        ));
        self.post_actions_with_timeout(actions, timeout).await
    }

    pub async fn swipe(
        &mut self,
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        duration_ms: u32,
    ) -> KyoResult<()> {
        self.post_actions(vec![
            json!({ "type": "pointerMove", "duration": 0, "x": x1.round() as i32, "y": y1.round() as i32 }),
            json!({ "type": "pointerDown", "button": 0 }),
            json!({ "type": "pointerMove", "duration": duration_ms.clamp(60, 1500), "x": x2.round() as i32, "y": y2.round() as i32 }),
            json!({ "type": "pointerUp", "button": 0 }),
        ])
        .await
    }

    /// Performs a smooth natural wheel scroll centered near `(x, y)` inside safe margins.
    pub async fn scroll_swipe(
        &mut self,
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
        logical: (f32, f32),
    ) -> KyoResult<()> {
        let (lw, lh) = (logical.0.max(100.0), logical.1.max(100.0));
        let margin_x = lw * 0.08;
        let margin_y = lh * 0.14;
        let sx = x.clamp(margin_x, lw - margin_x);
        let sy = y.clamp(margin_y, lh - margin_y);
        let ex = (sx + dx).clamp(margin_x, lw - margin_x);
        let ey = (sy + dy).clamp(margin_y, lh - margin_y);
        if (ex - sx).hypot(ey - sy) < 6.0 {
            return Ok(());
        }
        self.swipe(sx, sy, ex, ey, 95).await
    }

    /// Swipes from the left edge to navigate back in iOS apps.
    pub async fn edge_back(&mut self, logical: (f32, f32)) -> KyoResult<()> {
        let (lw, lh) = logical;
        self.swipe(3.0, lh * 0.5, lw * 0.68, lh * 0.5, 170).await
    }

    /// Swipes up from the home indicator and briefly holds to open the iOS App Switcher.
    pub async fn app_switcher(&mut self, logical: (f32, f32)) -> KyoResult<()> {
        let (lw, lh) = logical;
        self.post_actions(vec![
            json!({ "type": "pointerMove", "duration": 0, "x": (lw * 0.5).round() as i32, "y": (lh - 6.0).round() as i32 }),
            json!({ "type": "pointerDown", "button": 0 }),
            json!({ "type": "pointerMove", "duration": 240, "x": (lw * 0.5).round() as i32, "y": (lh * 0.5).round() as i32 }),
            json!({ "type": "pause", "duration": 380 }),
            json!({ "type": "pointerUp", "button": 0 }),
        ])
        .await
    }

    pub async fn home(&mut self) -> KyoResult<()> {
        let _ = self
            .http_json_timeout("POST", "/wda/homescreen", Some(json!({})), ACTION_TIMEOUT)
            .await?;
        Ok(())
    }

    pub async fn lock(&mut self) -> KyoResult<()> {
        let _ = self
            .http_json_timeout("POST", "/wda/lock", Some(json!({})), ACTION_TIMEOUT)
            .await?;
        Ok(())
    }

    pub async fn unlock(&mut self) -> KyoResult<()> {
        let _ = self
            .http_json_timeout("POST", "/wda/unlock", Some(json!({})), ACTION_TIMEOUT)
            .await?;
        Ok(())
    }

    async fn perform_io_hid_event(
        &mut self,
        page: u32,
        usage: u32,
        duration_secs: f64,
    ) -> KyoResult<()> {
        let _ = self
            .session_post_timeout(
                "/wda/performIoHidEvent",
                json!({ "page": page, "usage": usage, "duration": duration_secs }),
                ACTION_TIMEOUT,
            )
            .await?;
        Ok(())
    }

    pub async fn press_button(&mut self, name: &str) -> KyoResult<()> {
        let normalized = match name {
            "volumeUp" => "volumeup",
            "volumeDown" => "volumedown",
            other => other,
        };
        match self
            .session_post_timeout(
                "/wda/pressButton",
                json!({ "name": normalized }),
                ACTION_TIMEOUT,
            )
            .await
        {
            Ok(_) => Ok(()),
            Err(err) => {
                if let Some(usage) = volume_button_hid_usage(normalized) {
                    tracing::warn!(%err, button = normalized, "pressButton failed; falling back to performIoHidEvent");
                    self.perform_io_hid_event(0x0C, usage, 0.05).await
                } else {
                    Err(err)
                }
            }
        }
    }

    pub async fn send_keys(&mut self, text: &str) -> KyoResult<()> {
        if text.is_empty() {
            return Ok(());
        }
        let chars: Vec<String> = text.chars().map(|c| c.to_string()).collect();
        let timeout = ACTION_TIMEOUT.max(Duration::from_millis((chars.len() as u64) * 20 + 2500));
        let _ = self
            .session_post_timeout(
                "/wda/keys",
                json!({ "value": chars, "frequency": 240 }),
                timeout,
            )
            .await?;
        Ok(())
    }

    pub async fn launch_app(&mut self, bundle_id: &str) -> KyoResult<()> {
        let _ = self
            .session_post_timeout(
                "/wda/apps/launch",
                json!({ "bundleId": bundle_id }),
                HTTP_TIMEOUT,
            )
            .await?;
        Ok(())
    }

    pub async fn terminate_app(&mut self, bundle_id: &str) -> KyoResult<()> {
        let _ = self
            .session_post_timeout(
                "/wda/apps/terminate",
                json!({ "bundleId": bundle_id }),
                ACTION_TIMEOUT,
            )
            .await?;
        Ok(())
    }
}

enum SendFailure {
    StaleBeforeReply,
    Timeout,
    Io(std::io::Error),
    Protocol(KyoError),
}

impl From<std::io::Error> for SendFailure {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

impl SendFailure {
    fn into_error(self, target: &WdaTarget, method: &str, path: &str) -> KyoError {
        match self {
            Self::StaleBeforeReply => wda_not_running_error(target),
            Self::Timeout => KyoError::Device {
                code: "WDA_TIMEOUT",
                udid: target.udid.as_ref().map(|u| u.as_str().to_owned()),
                message: format!("Timed out calling WDA {method} {path}"),
            },
            Self::Io(e) if is_connection_closed_err(&e) => wda_not_running_error(target),
            Self::Io(e) => KyoError::Device {
                code: "WDA_HTTP_FAILED",
                udid: target.udid.as_ref().map(|u| u.as_str().to_owned()),
                message: format!("WDA unreachable on {}:{}: {e}", target.host, target.device_port),
            },
            Self::Protocol(err) => err,
        }
    }
}

struct ParsedHttpResponse {
    status: u16,
    body: Vec<u8>,
    close_after: bool,
}

/// Returns `true` once `raw` contains the full HTTP response body indicated by
/// `Content-Length` (or chunked terminator `0\r\n\r\n`), because WDA keeps TCP sockets alive
/// even when the client sends `Connection: close`.
fn is_http_response_complete(raw: &[u8]) -> bool {
    let Some(sep) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return false;
    };
    let head = String::from_utf8_lossy(&raw[..sep]);
    let body = &raw[sep + 4..];
    for line in head.lines().skip(1) {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length")
                && let Ok(len) = v.trim().parse::<usize>()
            {
                return body.len() >= len;
            }
            if k.trim().eq_ignore_ascii_case("transfer-encoding")
                && v.to_ascii_lowercase().contains("chunked")
            {
                return body.ends_with(b"0\r\n\r\n");
            }
        }
    }
    false
}

fn decode_chunked_body(raw: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    loop {
        let rest = raw.get(pos..)?;
        let line_end = rest.windows(2).position(|w| w == b"\r\n")?;
        let size_line = std::str::from_utf8(&rest[..line_end]).ok()?;
        let size_hex = size_line.split(';').next()?.trim();
        let size = usize::from_str_radix(size_hex, 16).ok()?;
        pos += line_end + 2;
        if size == 0 {
            return Some(out);
        }
        let chunk = raw.get(pos..pos + size)?;
        out.extend_from_slice(chunk);
        pos += size + 2;
    }
}

fn parse_http_response_owned(raw: &[u8]) -> KyoResult<ParsedHttpResponse> {
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| KyoError::Device {
            code: "WDA_BAD_HTTP",
            udid: None,
            message: "Malformed HTTP response from WDA.".to_owned(),
        })?;
    let head = String::from_utf8_lossy(&raw[..sep]);
    let status_line = head.lines().next().unwrap_or("");
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| KyoError::Device {
            code: "WDA_BAD_HTTP",
            udid: None,
            message: format!("Missing HTTP status code: {status_line}"),
        })?;
    let mut content_len: Option<usize> = None;
    let mut is_chunked = false;
    let mut close_after = false;
    for line in head.lines().skip(1) {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim();
            let val = v.trim();
            if key.eq_ignore_ascii_case("content-length") {
                content_len = val.parse::<usize>().ok();
            } else if key.eq_ignore_ascii_case("transfer-encoding")
                && val.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            } else if key.eq_ignore_ascii_case("connection")
                && val.eq_ignore_ascii_case("close")
            {
                close_after = true;
            }
        }
    }
    let body_slice = &raw[sep + 4..];
    let body = if is_chunked {
        decode_chunked_body(body_slice).ok_or_else(|| KyoError::Device {
            code: "WDA_BAD_HTTP",
            udid: None,
            message: "Malformed chunked HTTP body from WDA.".to_owned(),
        })?
    } else if let Some(len) = content_len {
        body_slice[..body_slice.len().min(len)].to_vec()
    } else {
        close_after = true;
        body_slice.to_vec()
    };
    Ok(ParsedHttpResponse {
        status,
        body,
        close_after,
    })
}

/// Decodes JPEG bytes into tightly packed BGRA for GPUI `RenderImage`.
pub fn decode_jpeg_to_bgra(bytes: &[u8]) -> KyoResult<(u32, u32, Vec<u8>)> {
    decode_image_to_bgra(bytes, image::ImageFormat::Jpeg)
}

/// Decodes PNG bytes into tightly packed BGRA for GPUI `RenderImage`.
pub fn decode_png_to_bgra(bytes: &[u8]) -> KyoResult<(u32, u32, Vec<u8>)> {
    decode_image_to_bgra(bytes, image::ImageFormat::Png)
}

fn decode_image_to_bgra(bytes: &[u8], fmt: image::ImageFormat) -> KyoResult<(u32, u32, Vec<u8>)> {
    let img = image::load_from_memory_with_format(bytes, fmt).map_err(|e| KyoError::Device {
        code: "WDA_IMAGE_DECODE",
        udid: None,
        message: format!("Failed to decode WDA frame: {e}"),
    })?;
    let mut rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    for px in rgba.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    Ok((w, h, rgba.into_raw()))
}

/// Extracts complete JPEG frames (`\xff\xd8` .. `\xff\xd9`) from a byte buffer.
pub fn drain_jpeg_frames(buf: &mut Vec<u8>) -> Vec<Vec<u8>> {
    let mut frames = Vec::new();
    loop {
        let Some(start) = buf.windows(2).position(|w| w == [0xff, 0xd8]) else {
            if buf.len() > 1 {
                let keep = buf[buf.len() - 1];
                buf.clear();
                buf.push(keep);
            }
            break;
        };
        if start > 0 {
            buf.drain(..start);
        }
        let Some(end_rel) = buf[2..].windows(2).position(|w| w == [0xff, 0xd9]) else {
            break;
        };
        let end = 2 + end_rel + 2;
        frames.push(buf.drain(..end).collect());
    }
    frames
}

/// Connects to WDA's MJPEG server (`host:port`) and streams decoded BGRA frames.
/// Decouples TCP reading from JPEG decoding via a latest-frame-wins `watch` slot so
/// stale frames never pile up in the kernel socket buffer while previous frames decode.
pub async fn run_mjpeg_stream(
    host: &str,
    port: u16,
    ev_tx: flume::Sender<WdaStreamEvent>,
    cancel: CancellationToken,
) {
    let mut stream = match open_nodelay_stream(host, port).await {
        Ok(s) => s,
        Err(e) => {
            let _ = ev_tx.try_send(WdaStreamEvent::MjpegUnavailable(format!(
                "MJPEG port unreachable: {e}"
            )));
            return;
        }
    };
    let req = format!("GET / HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\n\r\n");
    if let Err(e) = stream.write_all(req.as_bytes()).await {
        let _ = ev_tx.try_send(WdaStreamEvent::MjpegUnavailable(e.to_string()));
        return;
    }

    let (latest_tx, mut latest_rx) = tokio::sync::watch::channel::<Option<Vec<u8>>>(None);
    let dec_tx = ev_tx.clone();
    let dec_cancel = cancel.clone();
    let decoder = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = dec_cancel.cancelled() => break,
                changed = latest_rx.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    let Some(latest) = latest_rx.borrow_and_update().clone() else {
                        continue;
                    };
                    let for_decode = latest.clone();
                    let decoded = tokio::task::spawn_blocking(move || decode_jpeg_to_bgra(&for_decode)).await;
                    if let Ok(Ok((width, height, bgra))) = decoded {
                        let _ = dec_tx.try_send(WdaStreamEvent::Frame {
                            width,
                            height,
                            png_or_jpeg: latest,
                            is_png: false,
                            bgra,
                        });
                    }
                }
            }
        }
    });

    let mut acc = Vec::with_capacity(128 * 1024);
    let mut chunk = vec![0u8; 64 * 1024];
    let mut saw_frame = false;
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            res = stream.read(&mut chunk) => match res {
                Ok(0) => {
                    if !saw_frame {
                        let _ = ev_tx.try_send(WdaStreamEvent::MjpegUnavailable(
                            "MJPEG stream closed — using PNG screenshot fallback".to_owned(),
                        ));
                    }
                    break;
                }
                Ok(n) => {
                    if acc.len() + n > MAX_MJPEG_BUFFER {
                        acc.clear();
                    }
                    acc.extend_from_slice(&chunk[..n]);
                    let frames = drain_jpeg_frames(&mut acc);
                    if let Some(latest) = frames.into_iter().last() {
                        saw_frame = true;
                        let _ = latest_tx.send(Some(latest));
                    }
                }
                Err(e) => {
                    if is_connection_closed_err(&e) && !saw_frame {
                        let _ = ev_tx.try_send(WdaStreamEvent::MjpegUnavailable(
                            "MJPEG stream unavailable — using PNG screenshot fallback".to_owned(),
                        ));
                    } else {
                        let _ = ev_tx.try_send(WdaStreamEvent::Error(e.to_string()));
                    }
                    break;
                }
            }
        }
    }
    drop(latest_tx);
    let _ = decoder.await;
}

/// Decodes a standard base64 string (ignoring ASCII whitespace) into raw bytes.
pub fn decode_base64_bytes(input: &str) -> Option<Vec<u8>> {
    decode_base64(input)
}

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let bytes: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if bytes.is_empty() || !bytes.len().is_multiple_of(4) {
        return None;
    }
    let val = |b: u8| -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.as_chunks::<4>().0 {
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = val(chunk[2])?;
            out.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = val(chunk[3])?;
                out.push((c << 6) | d);
            }
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_http_response_status_body_and_chunked() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\n\r\n{\"ok\":true}";
        assert!(is_http_response_complete(raw));
        assert!(!is_http_response_complete(&raw[..raw.len() - 1]));
        let parsed = parse_http_response_owned(raw).expect("parse http");
        assert_eq!(parsed.status, 200);
        assert_eq!(parsed.body, b"{\"ok\":true}");
        assert!(!parsed.close_after);

        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n5\r\n{\"ok\"\r\n6\r\n:true}\r\n0\r\n\r\n";
        assert!(is_http_response_complete(chunked));
        let parsed_c = parse_http_response_owned(chunked).expect("parse chunked");
        assert_eq!(parsed_c.body, b"{\"ok\":true}");
        assert!(parsed_c.close_after);
    }

    #[test]
    fn parses_wifi_hosts_and_ports() {
        assert_eq!(
            parse_wifi_host("192.168.1.42", 8100).expect("ip"),
            ("192.168.1.42".to_owned(), 8100)
        );
        assert_eq!(
            parse_wifi_host("http://192.168.1.42:8200/status", 8100).expect("url"),
            ("192.168.1.42".to_owned(), 8200)
        );
        assert_eq!(
            parse_wifi_host("[fe80::1]:8101", 8100).expect("ipv6"),
            ("fe80::1".to_owned(), 8101)
        );
        assert_eq!(
            parse_wifi_host("iphone.local", 8100).expect("mdns"),
            ("iphone.local".to_owned(), 8100)
        );
        assert!(parse_wifi_host("", 8100).is_err());
        assert!(parse_wifi_host("192.168.1.42:0", 8100).is_err());
    }

    #[test]
    fn swaps_logical_size_on_rotation() {
        assert_eq!(effective_logical_size((393.0, 852.0), (590, 1280)), (393.0, 852.0));
        assert_eq!(effective_logical_size((393.0, 852.0), (1280, 590)), (852.0, 393.0));
    }

    #[test]
    fn extracts_wifi_ip_from_wda_status() {
        let val = json!({ "value": { "ios": { "ip": "192.168.0.188" }, "ready": true } });
        assert_eq!(parse_status_wifi_ip(&val).as_deref(), Some("192.168.0.188"));
        let empty = json!({ "value": { "ready": true } });
        assert_eq!(parse_status_wifi_ip(&empty), None);
    }

    #[test]
    fn downsamples_gesture_trail_preserving_endpoints() {
        let pts: Vec<TouchPoint> = (0..50)
            .map(|i| TouchPoint {
                x: i as f32,
                y: (i * 2) as f32,
                t_ms: i * 10,
            })
            .collect();
        let out = downsample_path(&pts, 10);
        assert_eq!(out.len(), 10);
        assert_eq!(out[0], pts[0]);
        assert_eq!(out[9], pts[49]);
    }

    #[test]
    fn extracts_back_to_back_mjpeg_frames() {
        let mut buf = b"--boundary\r\n\r\n\xff\xd8ABC\xff\xd9\r\n--boundary\r\n\xff\xd8DEF\xff\xd9\xff\xd8PART"
            .to_vec();
        let frames = drain_jpeg_frames(&mut buf);
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0], b"\xff\xd8ABC\xff\xd9");
        assert_eq!(frames[1], b"\xff\xd8DEF\xff\xd9");
        assert_eq!(buf, b"\xff\xd8PART");
    }

    #[test]
    fn decodes_base64_payload() {
        assert_eq!(decode_base64("SGVsbG8=").as_deref(), Some(b"Hello".as_slice()));
        assert_eq!(decode_base64("YWJjZA==\n").as_deref(), Some(b"abcd".as_slice()));
    }

    #[test]
    fn detects_closed_wda_socket_errors() {
        let reset = std::io::Error::from(std::io::ErrorKind::ConnectionReset);
        let refused = std::io::Error::from(std::io::ErrorKind::ConnectionRefused);
        let timed_out = std::io::Error::from(std::io::ErrorKind::TimedOut);
        assert!(is_connection_closed_err(&reset));
        assert!(is_connection_closed_err(&refused));
        assert!(!is_connection_closed_err(&timed_out));
        let target = WdaTarget {
            host: "127.0.0.1".to_owned(),
            port: 49999,
            device_port: 8100,
            udid: None,
            is_wifi: false,
        };
        let msg = wda_not_running_error(&target).to_string();
        assert!(msg.contains("WDA_NOT_RUNNING"));
        assert!(msg.contains("8100"));
    }

    #[test]
    fn simplifies_straight_swipes_to_two_points_and_keeps_curved_waypoints() {
        let straight: Vec<TouchPoint> = (0..20)
            .map(|i| TouchPoint {
                x: 200.0 + (i as f32) * 0.5,
                y: 700.0 - (i as f32) * 20.0,
                t_ms: i * 10,
            })
            .collect();
        let simplified = simplify_gesture_path(&straight, MAX_GESTURE_POINTS);
        assert_eq!(simplified.len(), 2);
        assert_eq!(simplified[0], straight[0]);
        assert_eq!(simplified[1], straight[19]);

        let curved = vec![
            TouchPoint { x: 100.0, y: 100.0, t_ms: 0 },
            TouchPoint { x: 100.0, y: 250.0, t_ms: 40 },
            TouchPoint { x: 100.0, y: 400.0, t_ms: 80 },
            TouchPoint { x: 220.0, y: 400.0, t_ms: 120 },
            TouchPoint { x: 340.0, y: 400.0, t_ms: 160 },
        ];
        let kept = simplify_gesture_path(&curved, MAX_GESTURE_POINTS);
        assert_eq!(kept.len(), MAX_GESTURE_POINTS);
        assert_eq!(kept[0], curved[0]);
        assert_eq!(kept[kept.len() - 1], curved[4]);
    }

    #[test]
    fn builds_fast_settings_and_detects_invalid_session_errors() {
        let airplay_settings = fast_appium_settings(false);
        assert_eq!(airplay_settings.pointer("/settings/animationCoolOffTimeout").and_then(Value::as_i64), Some(0));
        assert_eq!(airplay_settings.pointer("/settings/waitForIdleTimeout").and_then(Value::as_i64), Some(0));
        assert_eq!(airplay_settings.pointer("/settings/snapshotMaxDepth").and_then(Value::as_i64), Some(1));
        assert_eq!(airplay_settings.pointer("/settings/maxTypingFrequency").and_then(Value::as_i64), Some(240));
        assert_eq!(airplay_settings.pointer("/settings/mjpegServerFramerate").and_then(Value::as_i64), Some(1));
        assert_eq!(
            airplay_settings
                .pointer("/settings/defaultActiveApplication")
                .and_then(Value::as_str),
            Some("com.apple.springboard")
        );
        let mjpeg_settings = fast_appium_settings(true);
        assert_eq!(mjpeg_settings.pointer("/settings/mjpegServerFramerate").and_then(Value::as_i64), Some(30));

        assert_eq!(volume_button_hid_usage("volumeUp"), Some(0xE9));
        assert_eq!(volume_button_hid_usage("volumedown"), Some(0xEA));
        assert_eq!(volume_button_hid_usage("home"), None);

        let expired = KyoError::Device {
            code: "WDA_STATUS_ERROR",
            udid: None,
            message: "WDA returned HTTP 404: Session does not exist".to_owned(),
        };
        let timeout_err = KyoError::Device {
            code: "WDA_TIMEOUT",
            udid: None,
            message: "Timed out calling WDA POST /session/abc/actions".to_owned(),
        };
        let other = KyoError::Device {
            code: "WDA_STATUS_ERROR",
            udid: None,
            message: "WDA returned HTTP 500: element stale".to_owned(),
        };
        assert!(WdaSession::should_recover_session(&expired));
        assert!(!WdaSession::should_recover_session(&timeout_err));
        assert!(!WdaSession::should_recover_session(&other));
    }
}
