use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use tokio_util::sync::CancellationToken;

use crate::error::{KyoError, KyoResult};
use crate::vm::controller::AnathemaVmConfig;
use crate::vm::ssh_client::{SshBuildClient, shell_quote};

const DEV_DIR_PREFIX: &str = "export DEVELOPER_DIR=\"${DEVELOPER_DIR:-$(xcode-select -p 2>/dev/null || echo /Applications/Xcode.app/Contents/Developer)}\"; ";
const MAX_DEVICES_JSON_BYTES: usize = 2 * 1024 * 1024;
const MAX_FRAME_PNG_BYTES: usize = 16 * 1024 * 1024;
const MAX_CMD_OUT_BYTES: usize = 512 * 1024;
const REMOTE_FRAME_PATH: &str = "/tmp/kyo-sim-frame.png";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimDevice {
    pub udid: String,
    pub name: String,
    pub runtime: String,
    pub state: String,
}

impl SimDevice {
    #[must_use]
    pub fn is_booted(&self) -> bool {
        self.state.eq_ignore_ascii_case("Booted")
    }
}

#[derive(Debug, Clone)]
pub enum SimulatorEvent {
    Devices(Vec<SimDevice>),
    Status(String),
    Frame {
        width: u32,
        height: u32,
        png_bytes: Vec<u8>,
        bgra: Vec<u8>,
    },
    Error(String),
    Stopped,
}

#[derive(Debug, Deserialize)]
struct SimctlDevicesOutput {
    devices: BTreeMap<String, Vec<SimctlDeviceRaw>>,
}

#[derive(Debug, Deserialize)]
struct SimctlDeviceRaw {
    udid: String,
    name: String,
    state: String,
    #[serde(rename = "isAvailable", default)]
    is_available: bool,
}

fn format_runtime_label(runtime_id: &str) -> String {
    let suffix = runtime_id
        .rsplit('.')
        .next()
        .unwrap_or(runtime_id);
    if let Some(rest) = suffix.strip_prefix("iOS-") {
        format!("iOS {}", rest.replace('-', "."))
    } else if let Some(rest) = suffix.strip_prefix("tvOS-") {
        format!("tvOS {}", rest.replace('-', "."))
    } else if let Some(rest) = suffix.strip_prefix("watchOS-") {
        format!("watchOS {}", rest.replace('-', "."))
    } else if let Some(rest) = suffix.strip_prefix("xrOS-") {
        format!("visionOS {}", rest.replace('-', "."))
    } else {
        suffix.to_owned()
    }
}

/// Parses `xcrun simctl list devices available -j`, putting iOS devices (booted first) at the top.
pub fn parse_simctl_devices_json(raw: &str) -> KyoResult<Vec<SimDevice>> {
    let parsed: SimctlDevicesOutput = serde_json::from_str(raw).map_err(|e| KyoError::Vm {
        code: "SIM_PARSE_FAILED",
        message: format!("Failed to parse simctl device list: {e}"),
    })?;
    let mut out = Vec::new();
    for (runtime_id, list) in parsed.devices {
        let runtime = format_runtime_label(&runtime_id);
        for d in list {
            if !d.is_available {
                continue;
            }
            out.push(SimDevice {
                udid: d.udid,
                name: d.name,
                runtime: runtime.clone(),
                state: d.state,
            });
        }
    }
    out.sort_by(|a, b| {
        let a_ios = a.runtime.starts_with("iOS ");
        let b_ios = b.runtime.starts_with("iOS ");
        b.is_booted()
            .cmp(&a.is_booted())
            .then_with(|| b_ios.cmp(&a_ios))
            .then_with(|| a.runtime.cmp(&b.runtime))
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(out)
}

/// Decodes a PNG frame into tightly packed BGRA bytes for GPUI `RenderImage`.
pub fn decode_png_to_bgra(png_bytes: &[u8]) -> KyoResult<(u32, u32, Vec<u8>)> {
    let img = image::load_from_memory_with_format(png_bytes, image::ImageFormat::Png).map_err(
        |e| KyoError::Vm {
            code: "SIM_PNG_DECODE_FAILED",
            message: format!("Invalid simulator PNG frame: {e}"),
        },
    )?;
    let mut rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    for px in rgba.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    Ok((w, h, rgba.into_raw()))
}

/// Pooled SSH client wrapper for driving `xcrun simctl` inside the Anathema macOS VM.
pub struct SimulatorSession {
    ssh: SshBuildClient,
}

impl SimulatorSession {
    pub fn from_vm_config(cfg: &AnathemaVmConfig, known_hosts_path: PathBuf) -> Self {
        Self {
            ssh: SshBuildClient::new(
                "127.0.0.1".to_owned(),
                cfg.ssh_host_port,
                cfg.ssh_user.clone(),
                cfg.ssh_key_host_path.clone(),
                known_hosts_path,
            ),
        }
    }

    pub async fn list_devices(&self, cancel: CancellationToken) -> KyoResult<Vec<SimDevice>> {
        let cmd = format!("{DEV_DIR_PREFIX}xcrun simctl list devices available -j");
        let (code, stdout, stderr) = self
            .ssh
            .exec_capture_bytes(&cmd, MAX_DEVICES_JSON_BYTES, cancel)
            .await?;
        if code != 0 {
            return Err(KyoError::Vm {
                code: "SIM_LIST_FAILED",
                message: format!("simctl list exited with {code}: {}", stderr.trim()),
            });
        }
        let text = String::from_utf8_lossy(&stdout);
        parse_simctl_devices_json(&text)
    }

    pub async fn boot(&self, udid: &str, cancel: CancellationToken) -> KyoResult<()> {
        let cmd = format!("{DEV_DIR_PREFIX}xcrun simctl boot {}", shell_quote(udid));
        let (code, stdout, stderr) = self
            .ssh
            .exec_capture_bytes(&cmd, MAX_CMD_OUT_BYTES, cancel)
            .await?;
        if code == 0 {
            return Ok(());
        }
        let combined = format!(
            "{} {}",
            stderr.trim(),
            String::from_utf8_lossy(&stdout).trim()
        );
        if combined.contains("current state: Booted") {
            return Ok(());
        }
        Err(KyoError::Vm {
            code: "SIM_BOOT_FAILED",
            message: format!("simctl boot failed ({code}): {combined}"),
        })
    }

    pub async fn shutdown(&self, udid: &str, cancel: CancellationToken) -> KyoResult<()> {
        let cmd = format!("{DEV_DIR_PREFIX}xcrun simctl shutdown {}", shell_quote(udid));
        let (code, _stdout, stderr) = self
            .ssh
            .exec_capture_bytes(&cmd, MAX_CMD_OUT_BYTES, cancel)
            .await?;
        if code == 0 || stderr.contains("current state: Shutdown") {
            return Ok(());
        }
        Err(KyoError::Vm {
            code: "SIM_SHUTDOWN_FAILED",
            message: format!("simctl shutdown failed ({code}): {}", stderr.trim()),
        })
    }

    pub async fn open_simulator_gui(
        &self,
        udid: Option<&str>,
        cancel: CancellationToken,
    ) -> KyoResult<()> {
        let cmd = if let Some(id) = udid {
            let q = shell_quote(id);
            format!(
                "{DEV_DIR_PREFIX}xcrun simctl boot {q} >/dev/null 2>&1 || true; open -a Simulator --args -CurrentDeviceUDID {q}"
            )
        } else {
            format!("{DEV_DIR_PREFIX}open -a Simulator")
        };
        let (code, _stdout, stderr) = self
            .ssh
            .exec_capture_bytes(&cmd, MAX_CMD_OUT_BYTES, cancel)
            .await?;
        if code != 0 {
            return Err(KyoError::Vm {
                code: "SIM_OPEN_GUI_FAILED",
                message: format!("Failed to open Simulator.app ({code}): {}", stderr.trim()),
            });
        }
        Ok(())
    }

    pub async fn capture_png(&self, udid: &str, cancel: CancellationToken) -> KyoResult<Vec<u8>> {
        let q = shell_quote(udid);
        let cmd = format!(
            "{DEV_DIR_PREFIX}xcrun simctl io {q} screenshot --type=png {REMOTE_FRAME_PATH} >/dev/null && cat {REMOTE_FRAME_PATH}"
        );
        let (code, stdout, stderr) = self
            .ssh
            .exec_capture_bytes(&cmd, MAX_FRAME_PNG_BYTES, cancel)
            .await?;
        if code != 0 {
            return Err(KyoError::Vm {
                code: "SIM_SCREENSHOT_FAILED",
                message: format!("simctl screenshot failed ({code}): {}", stderr.trim()),
            });
        }
        if !stdout.starts_with(b"\x89PNG\r\n\x1a\n") {
            return Err(KyoError::Vm {
                code: "SIM_BAD_FRAME",
                message: "Simulator screenshot did not return a valid PNG stream.".to_owned(),
            });
        }
        Ok(stdout)
    }

    pub async fn install_and_launch(
        &self,
        udid: &str,
        guest_app_path: &str,
        bundle_id: Option<&str>,
        cancel: CancellationToken,
    ) -> KyoResult<()> {
        let q_udid = shell_quote(udid);
        let q_app = shell_quote(guest_app_path);
        let cmd = if let Some(bid) = bundle_id.filter(|s| !s.trim().is_empty()) {
            format!(
                "{DEV_DIR_PREFIX}xcrun simctl install {q_udid} {q_app} && xcrun simctl launch {q_udid} {}",
                shell_quote(bid)
            )
        } else {
            format!("{DEV_DIR_PREFIX}xcrun simctl install {q_udid} {q_app}")
        };
        let (code, _stdout, stderr) = self
            .ssh
            .exec_capture_bytes(&cmd, MAX_CMD_OUT_BYTES, cancel)
            .await?;
        if code != 0 {
            return Err(KyoError::Vm {
                code: "SIM_INSTALL_FAILED",
                message: format!("simctl install/launch failed ({code}): {}", stderr.trim()),
            });
        }
        Ok(())
    }

    pub async fn disconnect(&self) {
        self.ssh.disconnect().await;
    }
}

/// Continuously captures LCD frames from a booted iOS Simulator over SSH and emits decoded BGRA
/// frames only when the PNG bytes change.
pub async fn run_simulator_stream(
    session: Arc<SimulatorSession>,
    udid: String,
    interval: Duration,
    ev_tx: flume::Sender<SimulatorEvent>,
    cancel: CancellationToken,
) {
    let mut last_png: Vec<u8> = Vec::new();
    let mut consecutive_errors = 0u32;

    loop {
        if cancel.is_cancelled() {
            break;
        }
        match session.capture_png(&udid, cancel.clone()).await {
            Ok(png) => {
                consecutive_errors = 0;
                if png != last_png {
                    let png_for_decode = png.clone();
                    let decoded =
                        tokio::task::spawn_blocking(move || decode_png_to_bgra(&png_for_decode))
                            .await;
                    match decoded {
                        Ok(Ok((width, height, bgra))) => {
                            last_png = png.clone();
                            let _ = ev_tx.try_send(SimulatorEvent::Frame {
                                width,
                                height,
                                png_bytes: png,
                                bgra,
                            });
                        }
                        Ok(Err(err)) => {
                            let _ = ev_tx.try_send(SimulatorEvent::Error(err.to_string()));
                        }
                        Err(err) => {
                            let _ = ev_tx.try_send(SimulatorEvent::Error(err.to_string()));
                        }
                    }
                }
            }
            Err(err) if err.is_cancelled() => break,
            Err(err) => {
                consecutive_errors += 1;
                let _ = ev_tx.try_send(SimulatorEvent::Error(err.to_string()));
                if consecutive_errors >= 3 {
                    break;
                }
            }
        }

        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(interval) => {}
        }
    }

    let _ = ev_tx.try_send(SimulatorEvent::Stopped);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_simctl_devices_and_sorts_booted_ios_first() {
        let json = r#"{
            "devices": {
                "com.apple.CoreSimulator.SimRuntime.tvOS-26-5": [
                    {"udid": "TV-1", "name": "Apple TV", "state": "Shutdown", "isAvailable": true}
                ],
                "com.apple.CoreSimulator.SimRuntime.iOS-26-5": [
                    {"udid": "IOS-2", "name": "iPhone 17 Pro", "state": "Shutdown", "isAvailable": true},
                    {"udid": "IOS-1", "name": "iPhone 17", "state": "Booted", "isAvailable": true},
                    {"udid": "IOS-BAD", "name": "Old Phone", "state": "Shutdown", "isAvailable": false}
                ]
            }
        }"#;
        let devices = parse_simctl_devices_json(json).expect("parse simctl json");
        assert_eq!(devices.len(), 3);
        assert_eq!(devices[0].udid, "IOS-1");
        assert_eq!(devices[0].runtime, "iOS 26.5");
        assert!(devices[0].is_booted());
        assert_eq!(devices[1].udid, "IOS-2");
        assert_eq!(devices[2].udid, "TV-1");
        assert_eq!(devices[2].runtime, "tvOS 26.5");
    }

    #[test]
    fn decodes_png_to_bgra() {
        let mut img = image::RgbaImage::new(1, 1);
        img.put_pixel(0, 0, image::Rgba([0x11, 0x22, 0x33, 0xff]));
        let mut png = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png, image::ImageFormat::Png).expect("encode png");
        let (w, h, bgra) = decode_png_to_bgra(&png.into_inner()).expect("decode png");
        assert_eq!((w, h), (1, 1));
        assert_eq!(bgra, vec![0x33, 0x22, 0x11, 0xff]);
    }
}
