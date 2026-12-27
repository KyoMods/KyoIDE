use std::fs::File;
use std::io::Read;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::error::{KyoError, KyoResult};
use crate::types::HostPath;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WslHealthReport {
    pub wsl_installed: bool,
    pub wsl_version: Option<String>,
    pub wsl_is_v2_default: bool,
    pub distro_present: bool,
    pub distro_name: String,
    pub wslconfig_path: HostPath,
    pub nested_virtualization_enabled: bool,
    pub localhost_forwarding_enabled: bool,
    pub configured_memory_gb: Option<u32>,
    pub configured_processors: Option<u32>,
    pub kvm_present_in_wsl: bool,
    pub kvm_writable_in_wsl: bool,
}

#[derive(Debug, Clone)]
pub struct WslConfigPatch {
    pub nested_virtualization: bool,
    pub localhost_forwarding: bool,
    pub memory_gb: Option<u32>,
    pub processors: Option<u32>,
}

#[async_trait]
pub trait WslBootstrapService: Send + Sync {
    async fn inspect(&self, distro_name: &str) -> KyoResult<WslHealthReport>;
    async fn patch_wslconfig(&self, patch: &WslConfigPatch) -> KyoResult<HostPath>;
    async fn import_distro(
        &self,
        distro_name: &str,
        install_dir: &HostPath,
        rootfs_archive: &HostPath,
        expected_sha256: Option<&str>,
        progress_tx: flume::Sender<String>,
        cancel: CancellationToken,
    ) -> KyoResult<()>;
    async fn shutdown_wsl(&self) -> KyoResult<()>;
}

/// Idempotently patches the `[wsl2]` section of a `.wslconfig` INI string while
/// preserving unrelated sections and keys. Used by the Windows bootstrap wizard (Phase 5).
pub fn patch_wslconfig_contents(existing: &str, patch: &WslConfigPatch) -> String {
    let mut lines: Vec<String> = existing.lines().map(ToOwned::to_owned).collect();
    let mut in_wsl2 = false;
    let mut saw_wsl2 = false;
    let mut set_nested = false;
    let mut set_localhost = false;
    let mut set_mem = patch.memory_gb.is_none();
    let mut set_procs = patch.processors.is_none();

    let mut out: Vec<String> = Vec::with_capacity(lines.len() + 6);
    for line in lines.drain(..) {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if in_wsl2 {
                push_missing_wsl2_keys(
                    &mut out,
                    patch,
                    &mut set_nested,
                    &mut set_localhost,
                    &mut set_mem,
                    &mut set_procs,
                );
            }
            in_wsl2 = trimmed.eq_ignore_ascii_case("[wsl2]");
            if in_wsl2 {
                saw_wsl2 = true;
            }
            out.push(line);
            continue;
        }
        if in_wsl2 && let Some((k, _)) = trimmed.split_once('=') {
            let key = k.trim();
            if key.eq_ignore_ascii_case("nestedVirtualization") {
                out.push(format!(
                    "nestedVirtualization={}",
                    patch.nested_virtualization
                ));
                set_nested = true;
                continue;
            }
            if key.eq_ignore_ascii_case("localhostForwarding") {
                out.push(format!(
                    "localhostForwarding={}",
                    patch.localhost_forwarding
                ));
                set_localhost = true;
                continue;
            }
            if key.eq_ignore_ascii_case("memory")
                && let Some(gb) = patch.memory_gb
            {
                out.push(format!("memory={gb}GB"));
                set_mem = true;
                continue;
            }
            if key.eq_ignore_ascii_case("processors")
                && let Some(procs) = patch.processors
            {
                out.push(format!("processors={procs}"));
                set_procs = true;
                continue;
            }
        }
        out.push(line);
    }

    if in_wsl2 {
        push_missing_wsl2_keys(
            &mut out,
            patch,
            &mut set_nested,
            &mut set_localhost,
            &mut set_mem,
            &mut set_procs,
        );
    } else if !saw_wsl2 {
        if !out.is_empty() && !out.last().is_some_and(|l| l.is_empty()) {
            out.push(String::new());
        }
        out.push("[wsl2]".to_owned());
        push_missing_wsl2_keys(
            &mut out,
            patch,
            &mut set_nested,
            &mut set_localhost,
            &mut set_mem,
            &mut set_procs,
        );
    }

    let mut result = out.join("\n");
    if !result.ends_with('\n') {
        result.push('\n');
    }
    result
}

fn push_missing_wsl2_keys(
    out: &mut Vec<String>,
    patch: &WslConfigPatch,
    set_nested: &mut bool,
    set_localhost: &mut bool,
    set_mem: &mut bool,
    set_procs: &mut bool,
) {
    if !*set_nested {
        out.push(format!(
            "nestedVirtualization={}",
            patch.nested_virtualization
        ));
        *set_nested = true;
    }
    if !*set_localhost {
        out.push(format!(
            "localhostForwarding={}",
            patch.localhost_forwarding
        ));
        *set_localhost = true;
    }
    if !*set_mem && let Some(gb) = patch.memory_gb {
        out.push(format!("memory={gb}GB"));
        *set_mem = true;
    }
    if !*set_procs && let Some(procs) = patch.processors {
        out.push(format!("processors={procs}"));
        *set_procs = true;
    }
}

/// Computes lowercase hex SHA-256 of `path` and verifies it matches `expected_hex`.
pub fn verify_file_sha256(path: &HostPath, expected_hex: &str) -> KyoResult<String> {
    let mut file = File::open(path.as_path())?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let actual = hex::encode(hasher.finalize());
    let expected = expected_hex.trim().to_ascii_lowercase();
    if !expected.is_empty() && actual != expected {
        return Err(KyoError::Wsl {
            code: "WSL_SHA256_MISMATCH",
            message: format!(
                "SHA-256 mismatch for {} (expected {expected}, got {actual})",
                path.to_lossy_string()
            ),
            remediation: Some("Re-download the WSL2 rootfs archive and verify its checksum.".to_owned()),
        });
    }
    Ok(actual)
}

/// Parses key=value flags inside `[wsl2]` from `.wslconfig`.
pub fn parse_wslconfig_flags(contents: &str) -> (bool, bool, Option<u32>, Option<u32>) {
    let mut in_wsl2 = false;
    let mut nested = false;
    let mut localhost = true; // WSL2 defaults localhostForwarding to true
    let mut mem_gb = None;
    let mut procs = None;
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_wsl2 = trimmed.eq_ignore_ascii_case("[wsl2]");
            continue;
        }
        if !in_wsl2 {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            let key = k.trim();
            let val = v.trim();
            if key.eq_ignore_ascii_case("nestedVirtualization") {
                nested = val.eq_ignore_ascii_case("true");
            } else if key.eq_ignore_ascii_case("localhostForwarding") {
                localhost = val.eq_ignore_ascii_case("true");
            } else if key.eq_ignore_ascii_case("memory") {
                mem_gb = val
                    .to_ascii_uppercase()
                    .trim_end_matches("GB")
                    .trim()
                    .parse::<u32>()
                    .ok();
            } else if key.eq_ignore_ascii_case("processors") {
                procs = val.parse::<u32>().ok();
            }
        }
    }
    (nested, localhost, mem_gb, procs)
}

/// Default `WslBootstrapService` implementation.
/// On Windows, runs headless `wsl.exe` (`CREATE_NO_WINDOW`) and patches `%USERPROFILE%\.wslconfig`.
/// On Linux, inspects native `/dev/kvm` cleanly so the wizard UI never crashes.
#[derive(Debug, Default)]
pub struct DefaultWslBootstrapService;

impl DefaultWslBootstrapService {
    pub fn new() -> Self {
        Self
    }

    fn default_wslconfig_path() -> HostPath {
        #[cfg(windows)]
        {
            let home = std::env::var_os("USERPROFILE")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| std::path::PathBuf::from("."));
            HostPath(home.join(".wslconfig"))
        }
        #[cfg(not(windows))]
        {
            let home = std::env::var_os("HOME")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| std::path::PathBuf::from("."));
            HostPath(home.join(".wslconfig"))
        }
    }
}

#[async_trait]
impl WslBootstrapService for DefaultWslBootstrapService {
    async fn inspect(&self, distro_name: &str) -> KyoResult<WslHealthReport> {
        let wslconfig_path = Self::default_wslconfig_path();
        #[cfg(not(windows))]
        {
            let kvm = std::path::Path::new("/dev/kvm");
            let kvm_present = kvm.exists();
            let kvm_writable = kvm_present
                && std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(kvm)
                    .is_ok();
            Ok(WslHealthReport {
                wsl_installed: false,
                wsl_version: None,
                wsl_is_v2_default: false,
                distro_present: false,
                distro_name: distro_name.to_owned(),
                wslconfig_path,
                nested_virtualization_enabled: false,
                localhost_forwarding_enabled: true,
                configured_memory_gb: None,
                configured_processors: None,
                kvm_present_in_wsl: kvm_present,
                kvm_writable_in_wsl: kvm_writable,
            })
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;

            let status_out = tokio::process::Command::new("wsl.exe")
                .creation_flags(CREATE_NO_WINDOW)
                .arg("--status")
                .output()
                .await;
            let wsl_installed = status_out.as_ref().is_ok_and(|o| o.status.success());
            let status_text = status_out
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .unwrap_or_default();
            let wsl_is_v2_default = status_text.contains('2');

            let list_out = tokio::process::Command::new("wsl.exe")
                .creation_flags(CREATE_NO_WINDOW)
                .args(["-l", "-q"])
                .output()
                .await;
            let distro_present = list_out
                .map(|o| {
                    let s = String::from_utf8_lossy(&o.stdout).replace('\0', "");
                    s.lines().any(|l| l.trim().eq_ignore_ascii_case(distro_name))
                })
                .unwrap_or(false);

            let cfg_text = std::fs::read_to_string(wslconfig_path.as_path()).unwrap_or_default();
            let (nested, localhost, mem, procs) = parse_wslconfig_flags(&cfg_text);

            let (kvm_present, kvm_writable) = if distro_present {
                let probe = tokio::process::Command::new("wsl.exe")
                    .creation_flags(CREATE_NO_WINDOW)
                    .args(["-d", distro_name, "--", "sh", "-c", "[ -e /dev/kvm ] && echo p; [ -r /dev/kvm ] && [ -w /dev/kvm ] && echo w"])
                    .output()
                    .await;
                let text = probe
                    .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                    .unwrap_or_default();
                (text.contains('p'), text.contains('w'))
            } else {
                (false, false)
            };

            Ok(WslHealthReport {
                wsl_installed,
                wsl_version: wsl_installed.then(|| "WSL2".to_owned()),
                wsl_is_v2_default,
                distro_present,
                distro_name: distro_name.to_owned(),
                wslconfig_path,
                nested_virtualization_enabled: nested,
                localhost_forwarding_enabled: localhost,
                configured_memory_gb: mem,
                configured_processors: procs,
                kvm_present_in_wsl: kvm_present,
                kvm_writable_in_wsl: kvm_writable,
            })
        }
    }

    async fn patch_wslconfig(&self, patch: &WslConfigPatch) -> KyoResult<HostPath> {
        let path = Self::default_wslconfig_path();
        let existing = std::fs::read_to_string(path.as_path()).unwrap_or_default();
        if path.as_path().exists() {
            let backup = path.as_path().with_extension("wslconfig.bak");
            let _ = std::fs::copy(path.as_path(), backup);
        }
        let patched = patch_wslconfig_contents(&existing, patch);
        if let Some(parent) = path.as_path().parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path.as_path(), patched)?;
        Ok(path)
    }

    async fn import_distro(
        &self,
        distro_name: &str,
        install_dir: &HostPath,
        rootfs_archive: &HostPath,
        expected_sha256: Option<&str>,
        progress_tx: flume::Sender<String>,
        cancel: CancellationToken,
    ) -> KyoResult<()> {
        if cancel.is_cancelled() {
            return Err(KyoError::Cancelled);
        }
        if let Some(expected) = expected_sha256.filter(|s| !s.trim().is_empty()) {
            let _ = progress_tx.send_async("Verifying SHA-256 checksum...".to_owned()).await;
            let archive = rootfs_archive.clone();
            let exp = expected.to_owned();
            tokio::task::spawn_blocking(move || verify_file_sha256(&archive, &exp))
                .await
                .map_err(|e| KyoError::Wsl {
                    code: "WSL_VERIFY_JOIN",
                    message: e.to_string(),
                    remediation: None,
                })??;
        }
        #[cfg(not(windows))]
        {
            let _ = (distro_name, install_dir);
            Err(KyoError::Wsl {
                code: "WSL_NOT_WINDOWS",
                message: "wsl --import is only available on Windows hosts.".to_owned(),
                remediation: Some("Linux uses native /dev/kvm without WSL2.".to_owned()),
            })
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;

            std::fs::create_dir_all(install_dir.as_path())?;
            let _ = progress_tx
                .send_async(format!("Importing {distro_name} into {}...", install_dir.to_lossy_string()))
                .await;
            let status = tokio::select! {
                _ = cancel.cancelled() => return Err(KyoError::Cancelled),
                res = tokio::process::Command::new("wsl.exe")
                    .creation_flags(CREATE_NO_WINDOW)
                    .arg("--import")
                    .arg(distro_name)
                    .arg(install_dir.as_path())
                    .arg(rootfs_archive.as_path())
                    .arg("--version")
                    .arg("2")
                    .status() => res?,
            };
            if !status.success() {
                return Err(KyoError::Wsl {
                    code: "WSL_IMPORT_FAILED",
                    message: format!("wsl --import exited with status {status}"),
                    remediation: Some("Ensure the rootfs tarball is valid and VirtualMachinePlatform is enabled.".to_owned()),
                });
            }
            let _ = progress_tx.send_async("Import complete.".to_owned()).await;
            Ok(())
        }
    }

    async fn shutdown_wsl(&self) -> KyoResult<()> {
        #[cfg(not(windows))]
        {
            Ok(())
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let status = tokio::process::Command::new("wsl.exe")
                .creation_flags(CREATE_NO_WINDOW)
                .arg("--shutdown")
                .status()
                .await?;
            if !status.success() {
                return Err(KyoError::Wsl {
                    code: "WSL_SHUTDOWN_FAILED",
                    message: format!("wsl --shutdown exited with status {status}"),
                    remediation: None,
                });
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patches_wslconfig_preserving_other_sections_and_keys() {
        let initial = "[experimental]\nautoMemoryReclaim=gradual\n\n[wsl2]\nswap=4GB\nnestedVirtualization=false\n";
        let patch = WslConfigPatch {
            nested_virtualization: true,
            localhost_forwarding: true,
            memory_gb: Some(16),
            processors: Some(8),
        };
        let patched = patch_wslconfig_contents(initial, &patch);
        assert!(patched.contains("autoMemoryReclaim=gradual"));
        assert!(patched.contains("swap=4GB"));
        assert!(patched.contains("nestedVirtualization=true"));
        assert!(patched.contains("localhostForwarding=true"));
        assert!(patched.contains("memory=16GB"));
        assert!(patched.contains("processors=8"));
        assert!(!patched.contains("nestedVirtualization=false"));
    }

    #[test]
    fn verifies_sha256_and_rejects_mismatch() {
        let mut tmp = tempfile::NamedTempFile::new().expect("tmp");
        std::io::Write::write_all(&mut tmp, b"kyo-wsl-rootfs").expect("write");
        let path = HostPath(tmp.path().to_path_buf());
        let actual = verify_file_sha256(&path, "").expect("compute");
        assert_eq!(actual.len(), 64);
        assert!(verify_file_sha256(&path, &actual).is_ok());
        assert!(verify_file_sha256(&path, "0000").is_err());
    }
}
