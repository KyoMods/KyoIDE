use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::SystemTime;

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
}
