use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::SystemTime;

use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::error::{KyoError, KyoResult};
use crate::types::{HostPath, LogEntry, VmPath};
use crate::vm::ssh_client::{SshBuildClient, shell_quote};

/// Xcode 26 is the last major generation running natively on x86_64 macOS hosts
/// (Xcode 27 dropped native Intel host support).
pub const APPLE_XCODE_DOWNLOAD_URL: &str = "https://developer.apple.com/download/all/?q=Xcode%2026";

/// Generates a compact, idempotent single-line command for the guest macOS Terminal
/// that installs KyoIDE's Ed25519 public key (comment stripped to minimize USB-HID typing)
/// and starts `sshd` via `launchctl` without requiring Full Disk Access.
pub fn build_guest_ssh_bootstrap_command(pubkey: &str) -> String {
    let mut parts = pubkey.split_whitespace();
    let compact_key = match (parts.next(), parts.next()) {
        (Some(alg), Some(data)) => format!("{alg} {data}"),
        _ => pubkey.trim().to_owned(),
    };
    let quoted = shell_quote(&compact_key);
    format!(
        "K={quoted};mkdir -p ~/.ssh;grep -qxF \"$K\" ~/.ssh/authorized_keys 2>/dev/null||echo \"$K\">>~/.ssh/authorized_keys;chmod 700 ~/.ssh;chmod 600 ~/.ssh/authorized_keys;sudo launchctl load -w /System/Library/LaunchDaemons/ssh.plist"
    )
}

/// Opens `url` in the user's real default web browser so Apple ID sign-in, 2FA,
/// passkeys, and downloads happen directly in their browser (never touching passwords).
pub fn open_system_browser(url: &str) -> KyoResult<()> {
    #[cfg(target_os = "macos")]
    let status = Command::new("open").arg(url).status();
    #[cfg(target_os = "linux")]
    let status = Command::new("xdg-open").arg(url).status();
    #[cfg(windows)]
    let status = Command::new("cmd").args(["/c", "start", "", url]).status();

    let st = status.map_err(|e| KyoError::Platform {
        code: "BROWSER_OPEN_FAILED",
        message: format!("Failed to open browser: {e}"),
    })?;
    if !st.success() {
        return Err(KyoError::Platform {
            code: "BROWSER_OPEN_FAILED",
            message: format!("Browser launcher exited with status {st}"),
        });
    }
    Ok(())
}

pub fn default_download_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(user_dirs) = directories::UserDirs::new() {
        if let Some(dl) = user_dirs.download_dir() {
            dirs.push(dl.to_path_buf());
        }
        let home = user_dirs.home_dir();
        for rel in ["Downloads", "Загрузки"] {
            let p = home.join(rel);
            if !dirs.contains(&p) {
                dirs.push(p);
            }
        }
    }
    dirs
}

/// Finds the best completed `Xcode*.xip` archive across `roots`, ignoring
/// partial-download files and preferring Universal / Xcode 26 over arm64-only Xcode 27.
pub fn find_downloaded_xcode_xip(roots: &[PathBuf]) -> Option<HostPath> {
    let mut best: Option<(u8, SystemTime, PathBuf)> = None;
    for dir in roots {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let name = path
                .file_name()
                .map(|s| s.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            if !name.starts_with("xcode") || !name.ends_with(".xip") {
                continue;
            }
            let rank = if name.contains("universal") || name.contains("26.") || name.contains("26_")
            {
                0
            } else if name.contains("27.") || name.contains("27_") {
                2
            } else {
                1
            };
            let mtime = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            let better = best
                .as_ref()
                .is_none_or(|(r, t, _)| rank < *r || (rank == *r && mtime > *t));
            if better {
                best = Some((rank, mtime, path));
            }
        }
    }
    best.map(|(_, _, p)| HostPath(p))
}

/// Streams a local `Xcode*.xip` into the guest macOS 27 VM over SFTP, verifies SSH,
/// expands it with macOS's native `xip --expand`, moves `Xcode.app` to `/Applications`,
/// cleans up the `.xip`, and runs first-launch checks.
pub async fn install_xcode_xip_in_vm(
    ssh: &SshBuildClient,
    local_xip: &HostPath,
    ssh_user: &str,
    progress_tx: flume::Sender<String>,
    log_tx: flume::Sender<LogEntry>,
    cancel: CancellationToken,
) -> KyoResult<String> {
    let _ = progress_tx
        .send_async("Connecting to macOS VM over SSH...".to_owned())
        .await;
    ssh.probe_connect().await?;

    let remote_dir = format!("/Users/{ssh_user}/Downloads");
    let remote_xip = format!("{remote_dir}/Xcode.xip");
    ssh.upload_file_streaming(local_xip, &remote_xip, progress_tx.clone(), cancel.clone())
        .await?;

    let _ = progress_tx
        .send_async("Expanding Xcode.xip inside macOS (this takes several minutes)...".to_owned())
        .await;
    let expand_cmd = concat!(
        "xip --expand Xcode.xip && ",
        "if [ -d /Applications/Xcode.app ]; then rm -rf /Applications/Xcode.app; fi && ",
        "mv Xcode.app /Applications/Xcode.app && ",
        "rm -f Xcode.xip && ",
        "xcode-select -s /Applications/Xcode.app/Contents/Developer 2>/dev/null || true && ",
        "if ! /Applications/Xcode.app/Contents/Developer/usr/bin/xcodebuild -version; then ",
        "rm -rf /Applications/Xcode.app; exit 42; fi"
    );
    let env = BTreeMap::new();
    let res = ssh
        .exec_streaming(
            expand_cmd,
            Some(&VmPath(remote_dir)),
            &env,
            log_tx,
            cancel,
        )
        .await?;
    if res.exit_code == 42 {
        return Err(KyoError::Vm {
            code: "XCODE_ARCH_UNSUPPORTED",
            message: "This Xcode build is arm64-only and cannot run on x86_64 macOS (e.g. Xcode 27). Removed /Applications/Xcode.app — select Xcode 26 Universal (.xip)."
                .to_owned(),
        });
    }
    if res.exit_code != 0 {
        return Err(KyoError::Vm {
            code: "XCODE_INSTALL_FAILED",
            message: format!(
                "Xcode install exited with code {}. If /Applications requires sudo, run `sudo mv ~/Downloads/Xcode.app /Applications/` in the VM.",
                res.exit_code
            ),
        });
    }
    let version = res
        .stdout_tail
        .lines()
        .rev()
        .find(|l| l.contains("Xcode"))
        .unwrap_or("Xcode installed")
        .trim()
        .to_owned();
    let _ = progress_tx.send_async(format!("Installed {version}")).await;
    Ok(version)
}

/// Optional SDKs, simulator runtimes, and standalone components exposed by Xcode 26+.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum XcodeComponentId {
    MacOsSdk,
    MetalToolchain,
    Ios,
    WatchOs,
    TvOs,
    VisionOs,
}

impl XcodeComponentId {
    pub const ALL: [Self; 6] = [
        Self::MacOsSdk,
        Self::MetalToolchain,
        Self::Ios,
        Self::WatchOs,
        Self::TvOs,
        Self::VisionOs,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::MacOsSdk => "macOS SDK",
            Self::MetalToolchain => "Metal Toolchain",
            Self::Ios => "iOS",
            Self::WatchOs => "watchOS",
            Self::TvOs => "tvOS",
            Self::VisionOs => "visionOS",
        }
    }

    pub fn subtitle(self) -> &'static str {
        match self {
            Self::MacOsSdk => "Bundled inside Xcode.app (macosx)",
            Self::MetalToolchain => "Standalone Metal compiler component (required for shaders / Bazel)",
            Self::Ios => "iOS SDK & Simulator runtime",
            Self::WatchOs => "watchOS SDK & Simulator runtime",
            Self::TvOs => "tvOS SDK & Simulator runtime",
            Self::VisionOs => "visionOS SDK & Simulator runtime",
        }
    }

    /// Returns the `xcodebuild` CLI arguments to download and install this item,
    /// or `None` if bundled inside `Xcode.app`.
    pub fn download_args(self) -> Option<&'static str> {
        match self {
            Self::MacOsSdk => None,
            Self::MetalToolchain => Some("-downloadComponent MetalToolchain"),
            Self::Ios => Some("-downloadPlatform iOS"),
            Self::WatchOs => Some("-downloadPlatform watchOS"),
            Self::TvOs => Some("-downloadPlatform tvOS"),
            Self::VisionOs => Some("-downloadPlatform visionOS"),
        }
    }

    fn sdk_prefixes(self) -> &'static [&'static str] {
        match self {
            Self::MacOsSdk => &["macosx"],
            Self::MetalToolchain => &[],
            Self::Ios => &["iphoneos"],
            Self::WatchOs => &["watchos"],
            Self::TvOs => &["appletvos"],
            Self::VisionOs => &["xros"],
        }
    }

    fn sim_prefixes(self) -> &'static [&'static str] {
        match self {
            Self::MacOsSdk | Self::MetalToolchain => &[],
            Self::Ios => &["iphonesimulator"],
            Self::WatchOs => &["watchsimulator"],
            Self::TvOs => &["appletvsimulator"],
            Self::VisionOs => &["xrsimulator"],
        }
    }

    fn runtime_platform_name(self) -> Option<&'static str> {
        match self {
            Self::Ios => Some("iOS"),
            Self::WatchOs => Some("watchOS"),
            Self::TvOs => Some("tvOS"),
            Self::VisionOs => Some("visionOS"),
            Self::MacOsSdk | Self::MetalToolchain => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum XcodeInstallState {
    Installed { detail: String },
    SdkOnly { sdk_version: String },
    NotInstalled,
}

impl XcodeInstallState {
    pub fn is_downloadable(&self) -> bool {
        !matches!(self, Self::Installed { .. })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XcodeComponentStatus {
    pub id: XcodeComponentId,
    pub state: XcodeInstallState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtraSdkInfo {
    pub name: String,
    pub identifier: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MobileAssetStatus {
    #[default]
    Unknown,
    Available,
    DisabledInVm,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct XcodeCatalog {
    pub xcode_version: Option<String>,
    pub items: Vec<XcodeComponentStatus>,
    pub extra_sdks: Vec<ExtraSdkInfo>,
    pub mobile_asset_status: MobileAssetStatus,
}

const PROBE_MARK_XCODE: &str = "===KYO_XCODE===";
const PROBE_MARK_SDKS: &str = "===KYO_SDKS===";
const PROBE_MARK_METAL: &str = "===KYO_METAL===";
const PROBE_MARK_METAL_FS: &str = "===KYO_METAL_FS===";
const PROBE_MARK_RUNTIMES: &str = "===KYO_RUNTIMES===";
const PROBE_MARK_MOBILEASSET: &str = "===KYO_MOBILEASSET===";

/// Shell script inspecting Xcode version, installed SDKs, Metal Toolchain status
/// (both via MobileAsset and via `xcrun metal --version` fallback for VMs where
/// `mobileassetd` is disabled), Simulator runtimes, and `mobileassetd` state.
/// Uses single-quoted markers so `zsh` never treats `===...` as `EQUALS` expansion.
pub fn build_probe_components_command() -> &'static str {
    concat!(
        "DEV=\"${DEVELOPER_DIR:-$(xcode-select -p 2>/dev/null || echo /Applications/Xcode.app/Contents/Developer)}\"; ",
        "export DEVELOPER_DIR=\"$DEV\"; ",
        "printf '%s\\n' '===KYO_XCODE==='; ",
        "\"$DEV/usr/bin/xcodebuild\" -version 2>/dev/null || true; ",
        "printf '%s\\n' '===KYO_SDKS==='; ",
        "\"$DEV/usr/bin/xcodebuild\" -showsdks 2>/dev/null || true; ",
        "printf '%s\\n' '===KYO_METAL==='; ",
        "\"$DEV/usr/bin/xcodebuild\" -showComponent MetalToolchain 2>/dev/null || true; ",
        "printf '%s\\n' '===KYO_METAL_FS==='; ",
        "if xcrun metal --version >/dev/null 2>&1; then ",
        "echo 'METAL_OK=1'; ",
        "xcrun metal --version 2>&1 | head -n 1 || true; ",
        "plutil -extract Identifier raw \"$DEV/Toolchains/Metal.xctoolchain/ToolchainInfo.plist\" 2>/dev/null || true; ",
        "else echo 'METAL_OK=0'; fi; ",
        "printf '%s\\n' '===KYO_RUNTIMES==='; ",
        "xcrun simctl runtime list -j 2>/dev/null || true; ",
        "printf '%s\\n' '===KYO_MOBILEASSET==='; ",
        "if launchctl print system/com.apple.mobileassetd >/dev/null 2>&1; then echo 'running'; ",
        "elif [ -f /System/Library/LaunchDaemons/com.apple.mobileassetd.plist.off ]; then echo 'disabled_off'; ",
        "elif [ -f /System/Library/LaunchDaemons/com.apple.mobileassetd.plist ]; then echo 'stopped'; ",
        "else echo 'disabled_off'; fi"
    )
}

fn split_probe_section<'a>(raw: &'a str, marker: &str, next_markers: &[&str]) -> &'a str {
    let Some(start_idx) = raw.find(marker) else {
        return "";
    };
    let rest = &raw[start_idx + marker.len()..];
    let end = next_markers
        .iter()
        .filter_map(|m| rest.find(m))
        .min()
        .unwrap_or(rest.len());
    rest[..end].trim()
}

fn parse_sdks_section(section: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in section.lines() {
        let Some((_, after)) = line.split_once("-sdk ") else {
            continue;
        };
        let sdk_id = after.split_whitespace().next().unwrap_or("").trim();
        if sdk_id.is_empty() {
            continue;
        }
        let display = line
            .split("-sdk ")
            .next()
            .unwrap_or("")
            .trim()
            .to_owned();
        out.push((display, sdk_id.to_owned()));
    }
    out
}

fn parse_metal_status(metal_sec: &str, metal_fs_sec: &str) -> XcodeInstallState {
    let lower = metal_sec.to_ascii_lowercase();
    let installed = lower
        .lines()
        .any(|l| l.trim().starts_with("status:") && l.contains("installed") && !l.contains("not installed"));
    if installed {
        let build_ver = metal_sec
            .lines()
            .find_map(|l| {
                let trimmed = l.trim();
                trimmed
                    .strip_prefix("Build Version:")
                    .or_else(|| trimmed.strip_prefix("build version:"))
                    .map(|v| v.trim().to_owned())
            })
            .filter(|v| !v.is_empty());
        return XcodeInstallState::Installed {
            detail: match build_ver {
                Some(v) => format!("Installed ({v})"),
                None => "Installed".to_owned(),
            },
        };
    }

    let fs_ok = metal_fs_sec.lines().any(|l| l.trim() == "METAL_OK=1");
    if fs_ok {
        let ver = metal_fs_sec
            .lines()
            .find_map(|l| {
                let trimmed = l.trim();
                trimmed
                    .strip_prefix("Apple metal version ")
                    .and_then(|rest| rest.split_whitespace().next())
                    .filter(|v| !v.is_empty())
                    .map(str::to_owned)
            })
            .or_else(|| {
                metal_fs_sec.lines().find_map(|l| {
                    let trimmed = l.trim();
                    trimmed
                        .strip_prefix("com.apple.dt.toolchain.Metal.")
                        .filter(|v| !v.is_empty())
                        .map(str::to_owned)
                })
            });
        return XcodeInstallState::Installed {
            detail: match ver {
                Some(v) => format!("Installed ({v})"),
                None => "Installed".to_owned(),
            },
        };
    }

    XcodeInstallState::NotInstalled
}

fn parse_mobile_asset_status(section: &str) -> MobileAssetStatus {
    match section.lines().map(str::trim).find(|l| !l.is_empty()) {
        Some("running" | "stopped") => MobileAssetStatus::Available,
        Some("disabled_off") => MobileAssetStatus::DisabledInVm,
        _ => MobileAssetStatus::Unknown,
    }
}

fn normalize_runtime_platform(entry: &Value) -> Option<&'static str> {
    if let Some(p) = entry.get("platform").and_then(Value::as_str) {
        let lower = p.to_ascii_lowercase();
        if lower.contains("ios") || lower.contains("iphone") {
            return Some("iOS");
        }
        if lower.contains("watch") {
            return Some("watchOS");
        }
        if lower.contains("tv") {
            return Some("tvOS");
        }
        if lower.contains("vision") || lower.contains("xr") {
            return Some("visionOS");
        }
    }
    if let Some(pid) = entry.get("platformIdentifier").and_then(Value::as_str) {
        let lower = pid.to_ascii_lowercase();
        if lower.contains("iphonesimulator") {
            return Some("iOS");
        }
        if lower.contains("watchsimulator") {
            return Some("watchOS");
        }
        if lower.contains("appletvsimulator") {
            return Some("tvOS");
        }
        if lower.contains("xrsimulator") {
            return Some("visionOS");
        }
    }
    if let Some(rid) = entry.get("runtimeIdentifier").and_then(Value::as_str) {
        let lower = rid.to_ascii_lowercase();
        if lower.contains(".ios-") {
            return Some("iOS");
        }
        if lower.contains(".watchos-") {
            return Some("watchOS");
        }
        if lower.contains(".tvos-") {
            return Some("tvOS");
        }
        if lower.contains(".xros-") || lower.contains(".visionos-") {
            return Some("visionOS");
        }
    }
    None
}

fn parse_ready_runtimes(section: &str) -> Vec<(String, String)> {
    let Ok(val) = serde_json::from_str::<Value>(section) else {
        return Vec::new();
    };
    let Some(obj) = val.as_object() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in obj.values() {
        let state = entry.get("state").and_then(Value::as_str).unwrap_or("");
        let version = entry.get("version").and_then(Value::as_str).unwrap_or("");
        let Some(platform) = normalize_runtime_platform(entry) else {
            continue;
        };
        if !version.is_empty()
            && (state.eq_ignore_ascii_case("Ready")
                || entry.get("isAvailable").and_then(Value::as_bool) == Some(true))
        {
            out.push((platform.to_owned(), version.to_owned()));
        }
    }
    out
}

/// Parses the combined output of [`build_probe_components_command`] into a typed catalog.
pub fn parse_xcode_catalog(raw: &str) -> XcodeCatalog {
    let xcode_sec = split_probe_section(
        raw,
        PROBE_MARK_XCODE,
        &[
            PROBE_MARK_SDKS,
            PROBE_MARK_METAL,
            PROBE_MARK_METAL_FS,
            PROBE_MARK_RUNTIMES,
            PROBE_MARK_MOBILEASSET,
        ],
    );
    let sdks_sec = split_probe_section(
        raw,
        PROBE_MARK_SDKS,
        &[
            PROBE_MARK_METAL,
            PROBE_MARK_METAL_FS,
            PROBE_MARK_RUNTIMES,
            PROBE_MARK_MOBILEASSET,
        ],
    );
    let metal_sec = split_probe_section(
        raw,
        PROBE_MARK_METAL,
        &[PROBE_MARK_METAL_FS, PROBE_MARK_RUNTIMES, PROBE_MARK_MOBILEASSET],
    );
    let metal_fs_sec = split_probe_section(
        raw,
        PROBE_MARK_METAL_FS,
        &[PROBE_MARK_RUNTIMES, PROBE_MARK_MOBILEASSET],
    );
    let rt_sec = split_probe_section(raw, PROBE_MARK_RUNTIMES, &[PROBE_MARK_MOBILEASSET]);
    let mobile_asset_sec = split_probe_section(raw, PROBE_MARK_MOBILEASSET, &[]);

    let xcode_version = xcode_sec
        .lines()
        .find(|l| l.trim().starts_with("Xcode"))
        .map(|l| l.trim().to_owned());

    let sdks = parse_sdks_section(sdks_sec);
    let runtimes = parse_ready_runtimes(rt_sec);

    let known_prefixes: Vec<&str> = XcodeComponentId::ALL
        .iter()
        .flat_map(|id| id.sdk_prefixes().iter().chain(id.sim_prefixes().iter()).copied())
        .collect();

    let mut extra_sdks: Vec<ExtraSdkInfo> = Vec::new();
    for (name, identifier) in &sdks {
        let lower = identifier.to_ascii_lowercase();
        if !known_prefixes.iter().any(|p| lower.starts_with(p))
            && !extra_sdks.iter().any(|s| s.identifier == *identifier)
        {
            extra_sdks.push(ExtraSdkInfo {
                name: if name.is_empty() {
                    identifier.clone()
                } else {
                    name.clone()
                },
                identifier: identifier.clone(),
            });
        }
    }

    let mut items = Vec::with_capacity(XcodeComponentId::ALL.len());
    for id in XcodeComponentId::ALL {
        let state = match id {
            XcodeComponentId::MacOsSdk => {
                let matched = sdks
                    .iter()
                    .find(|(_, sdk_id)| sdk_id.to_ascii_lowercase().starts_with("macosx"));
                match matched {
                    Some((name, _)) => XcodeInstallState::Installed {
                        detail: format!("Bundled · {name}"),
                    },
                    None => XcodeInstallState::NotInstalled,
                }
            }
            XcodeComponentId::MetalToolchain => parse_metal_status(metal_sec, metal_fs_sec),
            other => {
                let sdk_match = sdks.iter().find(|(_, sdk_id)| {
                    let lower = sdk_id.to_ascii_lowercase();
                    other.sdk_prefixes().iter().any(|p| lower.starts_with(p))
                });
                let rt_name = other.runtime_platform_name().unwrap_or("");
                let rt_versions: Vec<&str> = runtimes
                    .iter()
                    .filter(|(plat, _)| plat.eq_ignore_ascii_case(rt_name))
                    .map(|(_, ver)| ver.as_str())
                    .collect();
                match (sdk_match, rt_versions.is_empty()) {
                    (Some((sdk_name, _)), false) => XcodeInstallState::Installed {
                        detail: format!("{sdk_name} · Sim {}", rt_versions.join(", ")),
                    },
                    (None, false) => XcodeInstallState::Installed {
                        detail: format!("Sim {}", rt_versions.join(", ")),
                    },
                    (Some((sdk_name, _)), true) => XcodeInstallState::SdkOnly {
                        sdk_version: sdk_name.clone(),
                    },
                    (None, true) => XcodeInstallState::NotInstalled,
                }
            }
        };
        items.push(XcodeComponentStatus { id, state });
    }

    let mobile_asset_status = parse_mobile_asset_status(mobile_asset_sec);

    XcodeCatalog {
        xcode_version,
        items,
        extra_sdks,
        mobile_asset_status,
    }
}

/// Probes Xcode's installed SDKs, Metal Toolchain, and simulator runtimes inside the VM.
pub async fn probe_xcode_components(
    ssh: &SshBuildClient,
    cancel: CancellationToken,
) -> KyoResult<XcodeCatalog> {
    let (log_tx, _) = flume::bounded::<LogEntry>(1);
    let env = BTreeMap::new();
    let res = ssh
        .exec_streaming(build_probe_components_command(), None, &env, log_tx, cancel)
        .await?;
    if res.exit_code != 0 || !res.stdout_tail.contains(PROBE_MARK_XCODE) {
        return Err(KyoError::Vm {
            code: "XCODE_PROBE_FAILED",
            message: format!(
                "Failed to query Xcode SDKs (exit code {}): {}",
                res.exit_code,
                res.stderr_tail.lines().last().unwrap_or("unexpected output")
            ),
        });
    }
    Ok(parse_xcode_catalog(&res.stdout_tail))
}

fn extract_xcodebuild_error_line(stderr: &str, stdout: &str) -> Option<String> {
    let line = stderr
        .lines()
        .chain(stdout.lines())
        .map(str::trim)
        .find(|l| l.to_ascii_lowercase().contains("xcodebuild: error:"))
        .or_else(|| {
            stderr
                .lines()
                .chain(stdout.lines())
                .map(str::trim)
                .rev()
                .find(|l| !l.is_empty() && l.to_ascii_lowercase().contains("error"))
        })?;
    Some(line.chars().take(220).collect::<String>())
}

fn format_component_install_error(
    label: &str,
    exit_code: i32,
    stderr_tail: &str,
    stdout_tail: &str,
) -> KyoError {
    let combined = format!("{stderr_tail}\n{stdout_tail}").to_ascii_lowercase();
    if combined.contains("have not agreed to the xcode license")
        || combined.contains("xcodebuild -license")
    {
        return KyoError::Vm {
            code: "XCODE_LICENSE_REQUIRED",
            message: "Accept the Xcode license in Anathema SSH before installing SDKs or components."
                .to_owned(),
        };
    }
    if combined.contains("failed fetching catalog for assettype") {
        return KyoError::Vm {
            code: "XCODE_COMPONENT_INSTALL_FAILED",
            message: format!(
                "Failed to install {label} (exit code {exit_code}): macOS MobileAsset (com.apple.mobileassetd) is disabled or unreachable in the VM, so xcodebuild cannot fetch the catalog."
            ),
        };
    }
    let message = match extract_xcodebuild_error_line(stderr_tail, stdout_tail) {
        Some(detail) => format!("Failed to install {label} (exit code {exit_code}): {detail}"),
        None => format!(
            "Failed to install {label} (exit code {exit_code}). Check the VM console tab for details."
        ),
    };
    KyoError::Vm {
        code: "XCODE_COMPONENT_INSTALL_FAILED",
        message,
    }
}

/// Downloads and installs the selected Xcode SDKs/components sequentially over SSH.
pub async fn install_xcode_components_in_vm(
    ssh: &SshBuildClient,
    components: &[XcodeComponentId],
    progress_tx: flume::Sender<String>,
    log_tx: flume::Sender<LogEntry>,
    cancel: CancellationToken,
) -> KyoResult<Vec<XcodeComponentId>> {
    let queue: Vec<XcodeComponentId> = components
        .iter()
        .copied()
        .filter(|id| id.download_args().is_some())
        .collect();
    if queue.is_empty() {
        return Ok(Vec::new());
    }

    let _ = progress_tx
        .send_async("Connecting to macOS VM over SSH...".to_owned())
        .await;
    ssh.probe_connect().await?;

    let env = BTreeMap::new();
    let mut installed = Vec::with_capacity(queue.len());
    let total = queue.len();
    for (idx, id) in queue.into_iter().enumerate() {
        if cancel.is_cancelled() {
            return Err(KyoError::Cancelled);
        }
        let Some(dl_args) = id.download_args() else {
            continue;
        };
        let label = id.label();
        let _ = progress_tx
            .send_async(format!("[{}/{total}] Downloading {label}...", idx + 1))
            .await;
        let cmd = format!(
            "DEV=\"${{DEVELOPER_DIR:-$(xcode-select -p 2>/dev/null || echo /Applications/Xcode.app/Contents/Developer)}}\"; export DEVELOPER_DIR=\"$DEV\"; \"$DEV/usr/bin/xcodebuild\" {dl_args}"
        );
        let res = ssh
            .exec_streaming(&cmd, None, &env, log_tx.clone(), cancel.clone())
            .await?;
        if res.exit_code != 0 {
            return Err(format_component_install_error(
                label,
                res.exit_code,
                &res.stderr_tail,
                &res.stdout_tail,
            ));
        }
        installed.push(id);
    }
    let _ = progress_tx
        .send_async(format!("Installed {} component(s).", installed.len()))
        .await;
    Ok(installed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_safe_guest_ssh_bootstrap_command() {
        let cmd = build_guest_ssh_bootstrap_command("ssh-ed25519 AAAA kyoide-anathema");
        assert!(cmd.contains("authorized_keys"));
        assert!(cmd.contains("launchctl load -w /System/Library/LaunchDaemons/ssh.plist"));
        assert!(cmd.contains("K='ssh-ed25519 AAAA'"));
        assert!(!cmd.contains("kyoide-anathema"));
        assert!(cmd.contains("grep -qxF"));
        assert!(cmd.contains("chmod 700 ~/.ssh"));
        assert!(cmd.contains("chmod 600 ~/.ssh/authorized_keys"));
    }

    #[test]
    fn detects_completed_xcode_xip_and_ignores_partial_downloads() {
        let dir = tempfile::tempdir().expect("tmp");
        fs::write(dir.path().join("Xcode_26.0.xip.crdownload"), b"part").expect("w");
        fs::write(dir.path().join("Xcode_26.0.xip.part"), b"part").expect("w");
        assert!(find_downloaded_xcode_xip(&[dir.path().to_path_buf()]).is_none());

        let ok = dir.path().join("Xcode_26.0.xip");
        fs::write(&ok, b"xip").expect("w");
        assert_eq!(
            find_downloaded_xcode_xip(&[dir.path().to_path_buf()]),
            Some(HostPath(ok))
        );
    }

    #[test]
    fn parses_xcode_catalog_sdks_metal_and_runtimes() {
        let raw = r#"
===KYO_XCODE===
Xcode 26.2
Build version 17C52
===KYO_SDKS===
DriverKit SDKs:
	DriverKit 25.2              -sdk driverkit25.2

iOS SDKs:
	iOS 26.2                    -sdk iphoneos26.2

iOS Simulator SDKs:
	Simulator - iOS 26.2        -sdk iphonesimulator26.2

macOS SDKs:
	macOS 26.2                  -sdk macosx26.2
===KYO_METAL===
Asset Path: /System/Library/AssetsV2/com_apple_MobileAsset_MetalToolchain/abc
Build Version: 17C48
Status: installed
===KYO_RUNTIMES===
{
  "RT-1": {
    "platform": "iOS",
    "version": "26.2",
    "state": "Ready"
  }
}
"#;
        let cat = parse_xcode_catalog(raw);
        assert_eq!(cat.xcode_version.as_deref(), Some("Xcode 26.2"));
        assert_eq!(cat.extra_sdks.len(), 1);
        assert_eq!(cat.extra_sdks[0].identifier, "driverkit25.2");

        let find = |id: XcodeComponentId| {
            cat.items
                .iter()
                .find(|i| i.id == id)
                .expect("item present")
                .state
                .clone()
        };
        assert!(matches!(find(XcodeComponentId::MacOsSdk), XcodeInstallState::Installed { .. }));
        assert_eq!(
            find(XcodeComponentId::MetalToolchain),
            XcodeInstallState::Installed {
                detail: "Installed (17C48)".to_owned()
            }
        );
        assert!(matches!(find(XcodeComponentId::Ios), XcodeInstallState::Installed { .. }));
        assert_eq!(find(XcodeComponentId::WatchOs), XcodeInstallState::NotInstalled);
        assert_eq!(find(XcodeComponentId::VisionOs), XcodeInstallState::NotInstalled);
    }

    #[test]
    fn marks_sdk_only_and_missing_metal_as_downloadable() {
        let raw = r#"
===KYO_XCODE===
Xcode 26.2
===KYO_SDKS===
iOS SDKs:
	iOS 26.2                    -sdk iphoneos26.2
macOS SDKs:
	macOS 26.2                  -sdk macosx26.2
===KYO_METAL===
Status: not installed
===KYO_RUNTIMES===
{}
"#;
        let cat = parse_xcode_catalog(raw);
        let ios = cat.items.iter().find(|i| i.id == XcodeComponentId::Ios).expect("ios");
        assert_eq!(
            ios.state,
            XcodeInstallState::SdkOnly {
                sdk_version: "iOS 26.2".to_owned()
            }
        );
        assert!(ios.state.is_downloadable());

        let metal = cat
            .items
            .iter()
            .find(|i| i.id == XcodeComponentId::MetalToolchain)
            .expect("metal");
        assert_eq!(metal.state, XcodeInstallState::NotInstalled);
        assert!(metal.state.is_downloadable());
    }

    #[test]
    fn parses_real_xcode_26_simctl_platform_identifier_and_quotes_probe_markers() {
        let cmd = build_probe_components_command();
        assert!(!cmd.contains("echo ==="));
        assert!(cmd.contains("printf '%s\\n' '===KYO_XCODE==='"));
        let raw = r#"
===KYO_XCODE===
Xcode 26.6
Build version 17F113
===KYO_SDKS===
iOS SDKs:
	iOS 26.5                      	-sdk iphoneos26.5
macOS SDKs:
	macOS 26.5                    	-sdk macosx26.5
	macOS 26.5                    	-sdk macosx26.5
===KYO_METAL===
xcodebuild: error: No downloaded assets found: com.apple.MobileAsset.MetalToolchain
===KYO_RUNTIMES===
{
  "C8282852": {
    "platformIdentifier": "com.apple.platform.iphonesimulator",
    "runtimeIdentifier": "com.apple.CoreSimulator.SimRuntime.iOS-26-5",
    "state": "Ready",
    "version": "26.5"
  }
}
"#;
        let cat = parse_xcode_catalog(raw);
        let ios = cat.items.iter().find(|i| i.id == XcodeComponentId::Ios).expect("ios");
        assert_eq!(
            ios.state,
            XcodeInstallState::Installed {
                detail: "iOS 26.5 · Sim 26.5".to_owned()
            }
        );
        let macos = cat.items.iter().find(|i| i.id == XcodeComponentId::MacOsSdk).expect("macos");
        assert_eq!(
            macos.state,
            XcodeInstallState::Installed {
                detail: "Bundled · macOS 26.5".to_owned()
            }
        );
        assert!(XcodeComponentId::MacOsSdk.download_args().is_none());
        assert_eq!(
            XcodeComponentId::MetalToolchain.download_args(),
            Some("-downloadComponent MetalToolchain")
        );
    }

    #[test]
    fn detects_standalone_metal_toolchain_and_disabled_mobileasset() {
        let raw = r#"
===KYO_XCODE===
Xcode 26.6
Build version 17F113
===KYO_SDKS===
iOS SDKs:
	iOS 26.5                      	-sdk iphoneos26.5
macOS SDKs:
	macOS 26.5                    	-sdk macosx26.5
===KYO_METAL===
xcodebuild: error: No downloaded assets found: Failed querying assets for assetType (com.apple.MobileAsset.MetalToolchain)
===KYO_METAL_FS===
METAL_OK=1
Apple metal version 32023.883 (metalfe-32023.883)
com.apple.dt.toolchain.Metal.32023.883
===KYO_RUNTIMES===
{}
===KYO_MOBILEASSET===
disabled_off
"#;
        let cat = parse_xcode_catalog(raw);
        let metal = cat
            .items
            .iter()
            .find(|i| i.id == XcodeComponentId::MetalToolchain)
            .expect("metal");
        assert_eq!(
            metal.state,
            XcodeInstallState::Installed {
                detail: "Installed (32023.883)".to_owned()
            }
        );
        assert_eq!(cat.mobile_asset_status, MobileAssetStatus::DisabledInVm);
    }

    #[test]
    fn handles_missing_metal_toolchain_and_available_mobileasset() {
        let raw = r#"
===KYO_XCODE===
Xcode 26.6
===KYO_SDKS===
===KYO_METAL===
===KYO_METAL_FS===
METAL_OK=0
===KYO_RUNTIMES===
{}
===KYO_MOBILEASSET===
stopped
"#;
        let cat = parse_xcode_catalog(raw);
        let metal = cat
            .items
            .iter()
            .find(|i| i.id == XcodeComponentId::MetalToolchain)
            .expect("metal");
        assert_eq!(metal.state, XcodeInstallState::NotInstalled);
        assert_eq!(cat.mobile_asset_status, MobileAssetStatus::Available);

        assert_eq!(
            parse_mobile_asset_status("running\n"),
            MobileAssetStatus::Available
        );
        assert_eq!(parse_mobile_asset_status(""), MobileAssetStatus::Unknown);
    }

    #[test]
    fn formats_component_install_errors_with_actionable_hint() {
        let err = format_component_install_error(
            "Metal Toolchain",
            70,
            "xcodebuild: error: Failed fetching catalog for assetType (com.apple.MobileAsset.MetalToolchain), serverParameters ({\n    RequestedBuild = 17F109;\n})",
            "",
        );
        assert!(err.to_string().contains("com.apple.mobileassetd"));
        assert!(err.to_string().contains("exit code 70"));

        let err2 = format_component_install_error(
            "watchOS",
            65,
            "xcodebuild: error: Disk quota exceeded",
            "",
        );
        assert!(err2.to_string().contains("Disk quota exceeded"));
    }
}
