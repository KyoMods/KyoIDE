//! Managed headless `uxplay` AirPlay mirroring receiver streaming raw BGRA frames
//! over a loopback GStreamer Data Protocol (`gdppay`) TCP socket into KyoIDE, with
//! live click-free audio muting via PulseAudio/PipeWire (`pactl`).

use std::process::Stdio;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;
use tokio::process::Command;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

pub use crate::config::models::AirPlayAudioMode;
use crate::device::wda::WdaStreamEvent;
use crate::error::{KyoError, KyoResult};

static ACTIVE_AIRPLAY_PIDS: LazyLock<Mutex<Vec<u32>>> = LazyLock::new(|| Mutex::new(Vec::new()));

fn register_airplay_pid(pid: u32) {
    if let Ok(mut pids) = ACTIVE_AIRPLAY_PIDS.lock()
        && !pids.contains(&pid)
    {
        pids.push(pid);
    }
}

fn unregister_airplay_pid(pid: u32) {
    if let Ok(mut pids) = ACTIVE_AIRPLAY_PIDS.lock() {
        pids.retain(|p| *p != pid);
    }
}

#[cfg(unix)]
fn signal_pid_group(pid: u32, sig: nix::sys::signal::Signal) {
    let pgid = nix::unistd::Pid::from_raw(pid as i32);
    let _ = nix::sys::signal::killpg(pgid, sig);
    let _ = nix::sys::signal::kill(pgid, sig);
}

#[cfg(unix)]
fn pid_group_alive(pid: u32) -> bool {
    let pgid = nix::unistd::Pid::from_raw(pid as i32);
    nix::sys::signal::killpg(pgid, None).is_ok() || nix::sys::signal::kill(pgid, None).is_ok()
}

/// Immediately terminates every `uxplay` process group spawned by this KyoIDE instance.
/// Safe to call from `on_app_quit`, window close handlers, and after the event loop returns.
pub fn shutdown_all_airplay_processes() {
    let pids: Vec<u32> = match ACTIVE_AIRPLAY_PIDS.lock() {
        Ok(mut guard) => std::mem::take(&mut *guard),
        Err(poisoned) => std::mem::take(&mut *poisoned.into_inner()),
    };
    if pids.is_empty() {
        return;
    }
    #[cfg(unix)]
    {
        use nix::sys::signal::Signal;
        for &pid in &pids {
            signal_pid_group(pid, Signal::SIGTERM);
        }
        let deadline = std::time::Instant::now() + Duration::from_millis(250);
        while std::time::Instant::now() < deadline {
            if pids.iter().all(|&pid| !pid_group_alive(pid)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        for &pid in &pids {
            if pid_group_alive(pid) {
                signal_pid_group(pid, Signal::SIGKILL);
            }
        }
    }
    #[cfg(windows)]
    {
        for &pid in &pids {
            let _ = std::process::Command::new("taskkill")
                .args(["/PID", &pid.to_string(), "/T", "/F"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

struct AirPlayPidGuard {
    pid: u32,
}

impl AirPlayPidGuard {
    fn new(pid: u32) -> Self {
        register_airplay_pid(pid);
        Self { pid }
    }
}

impl Drop for AirPlayPidGuard {
    fn drop(&mut self) {
        unregister_airplay_pid(self.pid);
        #[cfg(unix)]
        signal_pid_group(self.pid, nix::sys::signal::Signal::SIGTERM);
    }
}

const GDP_HEADER_LEN: usize = 62;
const GDP_TYPE_BUFFER: u16 = 0x0001;
const GDP_TYPE_CAPS: u16 = 0x0002;
const MAX_GDP_PAYLOAD: usize = 4096 * 4096 * 4;
const AIRPLAY_AUDIO_CLIENT_NAME: &str = "KyoIDE-AirPlay";

/// Fixed AirPlay port triple (`35000..=35002` TCP & UDP) matching typical LAN firewall rules.
pub const DEFAULT_AIRPLAY_PORT: u16 = 35000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StreamSource {
    #[default]
    Wda,
    AirPlay,
}

impl StreamSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::Wda => "WDA",
            Self::AirPlay => "AirPlay",
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Wda => "wda",
            Self::AirPlay => "airplay",
        }
    }

    pub fn from_id(id: &str) -> Self {
        if id.eq_ignore_ascii_case("airplay") {
            Self::AirPlay
        } else {
            Self::Wda
        }
    }
}

/// Returns firewall allow commands for AirPlay mirroring on `base_port..=base_port+2` plus mDNS.
pub fn firewall_commands(base_port: u16) -> Vec<(&'static str, String)> {
    let end = base_port.saturating_add(2);
    vec![
        (
            "ufw",
            format!(
                "sudo ufw allow 5353/udp && sudo ufw allow {base_port}:{end}/tcp && sudo ufw allow {base_port}:{end}/udp"
            ),
        ),
        (
            "firewalld",
            format!(
                "sudo firewall-cmd --permanent --add-service=mdns --add-port={base_port}-{end}/tcp --add-port={base_port}-{end}/udp && sudo firewall-cmd --reload"
            ),
        ),
        (
            "nftables",
            format!(
                "sudo nft add rule inet filter input udp dport 5353 accept; sudo nft add rule inet filter input tcp dport {base_port}-{end} accept; sudo nft add rule inet filter input udp dport {base_port}-{end} accept"
            ),
        ),
        (
            "iptables",
            format!(
                "sudo iptables -A INPUT -p udp --dport 5353 -j ACCEPT && sudo iptables -A INPUT -p tcp --dport {base_port}:{end} -j ACCEPT && sudo iptables -A INPUT -p udp --dport {base_port}:{end} -j ACCEPT"
            ),
        ),
    ]
}

/// Picks the best matching firewall command for the current host (`ufw` -> `firewalld` -> `nft` -> `iptables`).
pub fn detected_firewall_command(base_port: u16) -> (&'static str, String) {
    let cmds = firewall_commands(base_port);
    let preferred = if which::which("ufw").is_ok() {
        "ufw"
    } else if which::which("firewall-cmd").is_ok() {
        "firewalld"
    } else if which::which("nft").is_ok() {
        "nftables"
    } else {
        "iptables"
    };
    cmds.into_iter()
        .find(|(name, _)| *name == preferred)
        .unwrap_or_else(|| ("ufw", String::new()))
}

fn check_airplay_ports_free(base_port: u16) -> KyoResult<()> {
    let end = base_port.saturating_add(2);
    for port in base_port..=end {
        if std::net::TcpListener::bind(("0.0.0.0", port)).is_err()
            || std::net::UdpSocket::bind(("0.0.0.0", port)).is_err()
        {
            return Err(KyoError::Device {
                code: "AIRPLAY_PORT_BUSY",
                udid: None,
                message: format!(
                    "Ports {base_port}-{end} are in use (e.g. uxplay.service). Run `systemctl --user stop uxplay` and retry."
                ),
            });
        }
    }
    Ok(())
}

/// Builds `uxplay` CLI arguments for `Ide`/`Mute` (live-mutable PulseAudio sink) or
/// `Iphone` (video-only `-as 0` so AirPlay stops claiming the host audio output).
pub fn build_uxplay_args(
    server_name: &str,
    base_port: u16,
    audio_mode: AirPlayAudioMode,
    vs_pipeline: &str,
) -> Vec<String> {
    let mut args = vec![
        "-n".to_owned(),
        server_name.to_owned(),
        "-nh".to_owned(),
        "-m".to_owned(),
        "02:4b:59:4f:49:44".to_owned(),
        "-p".to_owned(),
        base_port.to_string(),
        "-fps".to_owned(),
        "60".to_owned(),
        "-nohold".to_owned(),
        "-nofreeze".to_owned(),
        "-srgb".to_owned(),
        "no".to_owned(),
    ];
    match audio_mode {
        AirPlayAudioMode::Ide | AirPlayAudioMode::Mute => {
            let initial_mute = if audio_mode == AirPlayAudioMode::Mute {
                "true"
            } else {
                "false"
            };
            args.extend([
                "-al".to_owned(),
                "0.05".to_owned(),
                "-as".to_owned(),
                format!(
                    "pulsesink client-name={AIRPLAY_AUDIO_CLIENT_NAME} mute={initial_mute} buffer-time=40000 latency-time=10000"
                ),
            ]);
        }
        AirPlayAudioMode::Iphone => {
            args.extend([
                "-vsync".to_owned(),
                "no".to_owned(),
                "-as".to_owned(),
                "0".to_owned(),
            ]);
        }
    }
    args.extend([
        "-vc".to_owned(),
        "videoconvert".to_owned(),
        "-vs".to_owned(),
        vs_pipeline.to_owned(),
    ]);
    args
}

/// Parses PulseAudio/PipeWire sink-input indices matching `client_name` or `pid`
/// from `pactl list sink-inputs`.
pub fn parse_sink_input_ids(pactl_output: &str, client_name: &str, pid: Option<u32>) -> Vec<u32> {
    let needle = client_name.to_ascii_lowercase();
    let pid_str = pid.map(|p| p.to_string());
    let mut ids = Vec::new();
    let mut current_id: Option<u32> = None;
    let mut matched = false;

    let flush = |id: &mut Option<u32>, is_match: &mut bool, out: &mut Vec<u32>| {
        if let Some(v) = id.take()
            && *is_match
        {
            out.push(v);
        }
        *is_match = false;
    };

    for line in pactl_output.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Sink Input #") {
            flush(&mut current_id, &mut matched, &mut ids);
            current_id = rest.trim().parse::<u32>().ok();
            continue;
        }
        if current_id.is_none() {
            continue;
        }
        if let Some((key, val)) = trimmed.split_once('=') {
            let k = key.trim();
            let v = val.trim().trim_matches('"');
            let name_match = (k == "application.name" || k == "node.name" || k == "client.name")
                && v.to_ascii_lowercase().contains(&needle);
            let pid_match =
                k == "application.process.id" && pid_str.as_deref().is_some_and(|p| p == v);
            if name_match || pid_match {
                matched = true;
            }
        }
    }
    flush(&mut current_id, &mut matched, &mut ids);
    ids
}

async fn apply_airplay_mute(muted: bool, pid: Option<u32>) -> bool {
    let Ok(pactl) = which::which("pactl") else {
        return false;
    };
    let Ok(out) = Command::new(&pactl)
        .args(["list", "sink-inputs"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .await
    else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let ids = parse_sink_input_ids(&text, AIRPLAY_AUDIO_CLIENT_NAME, pid);
    if ids.is_empty() {
        return false;
    }
    let flag = if muted { "1" } else { "0" };
    let mut applied = false;
    for id in ids {
        if Command::new(&pactl)
            .args(["set-sink-input-mute", &id.to_string(), flag])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await
            .is_ok_and(|st| st.success())
        {
            applied = true;
        }
    }
    applied
}

/// Checks whether the `uxplay` binary is installed in `PATH`.
pub fn is_uxplay_available() -> bool {
    which::which("uxplay").is_ok()
}

/// Parses `(packet_type, payload_length)` from a 62-byte GStreamer Data Protocol v1.0 header.
pub fn parse_gdp_header(hdr: &[u8; GDP_HEADER_LEN]) -> KyoResult<(u16, usize)> {
    if hdr[0] != 1 || hdr[1] != 0 {
        return Err(KyoError::Device {
            code: "AIRPLAY_BAD_GDP",
            udid: None,
            message: format!("Unexpected GDP version {}.{}", hdr[0], hdr[1]),
        });
    }
    let ptype = u16::from_be_bytes([hdr[4], hdr[5]]);
    let plen = u32::from_be_bytes([hdr[6], hdr[7], hdr[8], hdr[9]]) as usize;
    if plen > MAX_GDP_PAYLOAD {
        return Err(KyoError::Device {
            code: "AIRPLAY_BAD_GDP",
            udid: None,
            message: format!("GDP payload exceeds limit: {plen} bytes"),
        });
    }
    Ok((ptype, plen))
}

/// Extracts `(width, height)` from a GStreamer `video/x-raw` caps payload string.
pub fn parse_caps_dimensions(caps_text: &str) -> Option<(u32, u32)> {
    let parse_int = |key: &str| -> Option<u32> {
        let idx = caps_text.find(key)?;
        let rest = &caps_text[idx + key.len()..];
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        digits.parse::<u32>().ok()
    };
    let w = parse_int("width=(int)")?;
    let h = parse_int("height=(int)")?;
    (w > 0 && h > 0 && w <= 4096 && h <= 4096).then_some((w, h))
}

/// Spawns `uxplay` with a zero-buffer BGRA GDP sink connected to a local listener,
/// applies live PulseAudio/PipeWire mute updates from `mute_rx` without restarting,
/// and emits decoded frames onto `ev_tx` until `cancel` is triggered.
pub async fn run_airplay_receiver(
    server_name: &str,
    base_port: u16,
    audio_mode: AirPlayAudioMode,
    mut mute_rx: watch::Receiver<bool>,
    ev_tx: flume::Sender<WdaStreamEvent>,
    cancel: CancellationToken,
) -> KyoResult<()> {
    let uxplay_bin = which::which("uxplay").map_err(|_| KyoError::Device {
        code: "AIRPLAY_UXPLAY_MISSING",
        udid: None,
        message: "uxplay is not installed. Install uxplay + gst-plugins-base/good/libav first."
            .to_owned(),
    })?;
    check_airplay_ports_free(base_port)?;

    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .map_err(|e| KyoError::Device {
            code: "AIRPLAY_BIND_FAILED",
            udid: None,
            message: format!("Failed to bind local AirPlay frame socket: {e}"),
        })?;
    let port = listener.local_addr()?.port();

    let vs_pipeline = format!(
        "queue max-size-buffers=1 leaky=downstream ! video/x-raw,format=BGRA ! gdppay ! tcpclientsink host=127.0.0.1 port={port}"
    );
    let mut cmd = Command::new(uxplay_bin);
    cmd.args(build_uxplay_args(
        server_name,
        base_port,
        audio_mode,
        &vs_pipeline,
    ))
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::piped())
    .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);

    let mut child = cmd.spawn().map_err(|e| KyoError::Device {
        code: "AIRPLAY_SPAWN_FAILED",
        udid: None,
        message: format!("Failed to spawn uxplay: {e}"),
    })?;

    let child_pid = child.id();
    let _pid_guard = child_pid.map(AirPlayPidGuard::new);
    let mute_task = (audio_mode != AirPlayAudioMode::Iphone).then(|| {
        let mute_cancel = cancel.clone();
        tokio::spawn(async move {
            let mut applied_for_stream = false;
            let mut desired = *mute_rx.borrow();
            loop {
                if desired || applied_for_stream {
                    applied_for_stream = apply_airplay_mute(desired, child_pid).await;
                }
                if !applied_for_stream && desired {
                    // Retry briefly until PipeWire creates the sink-input once mirroring begins.
                    tokio::select! {
                        _ = mute_cancel.cancelled() => break,
                        changed = mute_rx.changed() => {
                            if changed.is_err() { break; }
                            desired = *mute_rx.borrow();
                        }
                        _ = tokio::time::sleep(Duration::from_millis(450)) => {}
                    }
                } else {
                    tokio::select! {
                        _ = mute_cancel.cancelled() => break,
                        changed = mute_rx.changed() => {
                            if changed.is_err() { break; }
                            desired = *mute_rx.borrow();
                            applied_for_stream = apply_airplay_mute(desired, child_pid).await;
                        }
                    }
                }
            }
        })
    });

    let stderr_opt = child.stderr.take();
    let stderr_task = stderr_opt.map(|mut err| {
        tokio::spawn(async move {
            let mut buf = Vec::new();
            let _ = err.read_to_end(&mut buf).await;
            String::from_utf8_lossy(&buf).trim().to_owned()
        })
    });

    // Accept one or more GStreamer TCP connections (e.g. if iPhone disconnects and mirrors again).
    let mut loop_err: Option<String> = None;
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            status = child.wait() => {
                if let Ok(st) = status && !st.success() {
                    let tail = if let Some(t) = stderr_task {
                        t.await.unwrap_or_default()
                    } else {
                        String::new()
                    };
                    loop_err = Some(if tail.is_empty() {
                        format!("uxplay exited with {st}")
                    } else {
                        format!("uxplay failed: {}", tail.lines().last().unwrap_or(&tail))
                    });
                }
                break;
            }
            accepted = listener.accept() => match accepted {
                Ok((mut stream, _)) => {
                    let mut dims: Option<(u32, u32)> = None;
                    let mut hdr = [0u8; GDP_HEADER_LEN];
                    let mut payload = Vec::new();
                    loop {
                        let read_res = tokio::select! {
                            _ = cancel.cancelled() => break,
                            r = stream.read_exact(&mut hdr) => r,
                        };
                        if read_res.is_err() {
                            break;
                        }
                        let Ok((ptype, plen)) = parse_gdp_header(&hdr) else {
                            break;
                        };
                        if payload.len() < plen {
                            payload.resize(plen, 0);
                        }
                        let body_res = tokio::select! {
                            _ = cancel.cancelled() => break,
                            r = stream.read_exact(&mut payload[..plen]) => r,
                        };
                        if body_res.is_err() {
                            break;
                        }
                        match ptype {
                            GDP_TYPE_CAPS => {
                                let text = String::from_utf8_lossy(&payload[..plen]);
                                if let Some(wh) = parse_caps_dimensions(&text) {
                                    dims = Some(wh);
                                }
                            }
                            GDP_TYPE_BUFFER => {
                                if let Some((w, h)) = dims {
                                    let expected = (w as usize) * (h as usize) * 4;
                                    if plen == expected {
                                        let _ = ev_tx.try_send(WdaStreamEvent::Frame {
                                            width: w,
                                            height: h,
                                            png_or_jpeg: Vec::new(),
                                            is_png: false,
                                            bgra: payload[..plen].to_vec(),
                                        });
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                Err(e) => {
                    loop_err = Some(format!("AirPlay socket error: {e}"));
                    break;
                }
            }
        }
    }

    if let Some(t) = mute_task {
        t.abort();
    }

    // Stop uxplay cleanly (SIGTERM its process group on Unix so child GStreamer threads exit).
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        signal_pid_group(pid, nix::sys::signal::Signal::SIGTERM);
    }
    let _ = tokio::time::timeout(Duration::from_millis(800), child.wait()).await;
    let _ = child.kill().await;
    drop(_pid_guard);

    if let Some(msg) = loop_err {
        return Err(KyoError::Device {
            code: "AIRPLAY_STOPPED",
            udid: None,
            message: msg,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_gdp_buffer_and_caps_headers() {
        let mut hdr = [0u8; GDP_HEADER_LEN];
        hdr[0] = 1;
        hdr[1] = 0;
        hdr[4..6].copy_from_slice(&GDP_TYPE_BUFFER.to_be_bytes());
        hdr[6..10].copy_from_slice(&3072u32.to_be_bytes());
        assert_eq!(parse_gdp_header(&hdr).expect("valid hdr"), (GDP_TYPE_BUFFER, 3072));

        let caps = "video/x-raw, format=(string)BGRA, width=(int)590, height=(int)1280, framerate=(fraction)60/1";
        assert_eq!(parse_caps_dimensions(caps), Some((590, 1280)));
        assert_eq!(parse_caps_dimensions("audio/x-raw"), None);
    }

    #[test]
    fn builds_firewall_commands_for_fixed_airplay_ports() {
        let cmds = firewall_commands(35000);
        assert!(
            cmds.iter()
                .any(|(n, c)| *n == "ufw" && c.contains("35000:35002/tcp") && c.contains("5353/udp"))
        );
        assert!(
            cmds.iter()
                .any(|(n, c)| *n == "firewalld" && c.contains("35000-35002/udp") && c.contains("mdns"))
        );
        assert!(
            cmds.iter()
                .any(|(n, c)| *n == "nftables" && c.contains("35000-35002"))
        );
        assert!(
            cmds.iter()
                .any(|(n, c)| *n == "iptables" && c.contains("35000:35002"))
        );
    }

    #[test]
    fn builds_uxplay_args_for_ide_mute_and_iphone_modes() {
        let iphone = build_uxplay_args("KyoIDE", 35000, AirPlayAudioMode::Iphone, "sink");
        assert!(iphone.windows(2).any(|w| w == ["-p", "35000"]));
        assert!(iphone.windows(2).any(|w| w == ["-fps", "60"]));
        assert!(iphone.windows(2).any(|w| w == ["-vsync", "no"]));
        assert!(iphone.windows(2).any(|w| w == ["-as", "0"]));

        let ide = build_uxplay_args("KyoIDE", 35000, AirPlayAudioMode::Ide, "sink");
        assert!(ide.windows(2).any(|w| w == ["-al", "0.05"]));
        assert!(!ide.windows(2).any(|w| w == ["-vsync", "no"]));
        assert!(ide.iter().any(|a| {
            a.contains("client-name=KyoIDE-AirPlay") && a.contains("mute=false")
        }));

        let muted = build_uxplay_args("KyoIDE", 35000, AirPlayAudioMode::Mute, "sink");
        assert!(muted.iter().any(|a| {
            a.contains("client-name=KyoIDE-AirPlay") && a.contains("mute=true")
        }));
    }

    #[test]
    fn parses_matching_pactl_sink_inputs_only() {
        let sample = "\
Sink Input #136
\tMute: no
\tProperties:
\t\tapplication.name = \"Discord\"
\t\tapplication.process.id = \"100\"
Sink Input #488
\tMute: no
\tProperties:
\t\tapplication.name = \"KyoIDE-AirPlay\"
\t\tapplication.process.id = \"999\"
Sink Input #501
\tMute: no
\tProperties:
\t\tapplication.name = \"uxplay\"
\t\tapplication.process.id = \"999\"
";
        assert_eq!(parse_sink_input_ids(sample, "KyoIDE-AirPlay", Some(999)), vec![488, 501]);
        assert_eq!(parse_sink_input_ids(sample, "KyoIDE-AirPlay", None), vec![488]);
    }

    #[test]
    fn tracks_and_clears_airplay_pid_registry() {
        register_airplay_pid(999_991);
        register_airplay_pid(999_991);
        {
            let guard = ACTIVE_AIRPLAY_PIDS.lock().expect("lock");
            assert_eq!(guard.iter().filter(|&&p| p == 999_991).count(), 1);
        }
        unregister_airplay_pid(999_991);
        let guard = ACTIVE_AIRPLAY_PIDS.lock().expect("lock");
        assert!(!guard.contains(&999_991));
    }
}
