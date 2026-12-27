use std::collections::BTreeMap;
use std::fs;

use serde::Deserialize;
use tokio_util::sync::CancellationToken;

use crate::error::{KyoError, KyoResult};
use crate::types::{HostPath, LogEntry};
use crate::vm::ssh_client::{SshBuildClient, shell_quote};

/// Default Bazel version and SHA-256 matching KyoGram / Telegram-iOS `versions.json`.
pub const BAZEL_DEFAULT_VERSION: &str = "9.2.0";
pub const BAZEL_DEFAULT_DARWIN_X86_64_SHA256: &str =
    "14c9bcb01303b38192e0e2895051c1bcf19bf89d7e416f5aeeeb48b6b624cfbf";

pub const GUEST_PATH_PREFIX: &str =
    "export PATH=\"$HOME/.local/bin:$HOME/bin:/opt/homebrew/bin:/usr/local/bin:$PATH\"";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BazelInstallSpec {
    pub version: String,
    pub sha256: Option<String>,
    pub arch: &'static str,
}

impl Default for BazelInstallSpec {
    fn default() -> Self {
        Self {
            version: BAZEL_DEFAULT_VERSION.to_owned(),
            sha256: Some(BAZEL_DEFAULT_DARWIN_X86_64_SHA256.to_owned()),
            arch: "darwin-x86_64",
        }
    }
}

#[derive(Debug, Deserialize)]
struct VersionsJson {
    bazel: Option<String>,
    bazel_darwin_x86_64_sha256: Option<String>,
}

/// Resolves the target Bazel version and optional darwin-x86_64 SHA-256 from
/// `<project_root>/versions.json` (used by Telegram-iOS / KyoGram), falling back
/// to `BAZEL_DEFAULT_VERSION`.
pub fn resolve_bazel_spec(project_root: Option<&HostPath>) -> BazelInstallSpec {
    if let Some(root) = project_root {
        let versions_path = root.join("versions.json");
        if let Ok(raw) = fs::read_to_string(versions_path.as_path())
            && let Ok(parsed) = serde_json::from_str::<VersionsJson>(&raw)
            && let Some(bazel_field) = parsed.bazel
        {
            let version = bazel_field
                .split(':')
                .next()
                .unwrap_or("")
                .trim()
                .to_owned();
            if !version.is_empty()
                && version
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_')
            {
                let sha256 = parsed
                    .bazel_darwin_x86_64_sha256
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit()));
                return BazelInstallSpec {
                    version,
                    sha256,
                    arch: "darwin-x86_64",
                };
            }
        }
    }
    BazelInstallSpec::default()
}

/// Builds an idempotent, sudo-free POSIX command that downloads Bazel into
/// `~/.local/bin/bazel`, checks SHA-256 when pinned, updates zsh PATH, and
/// prints `bazel --version`.
pub fn build_guest_bazel_install_command(spec: &BazelInstallSpec) -> String {
    let url = format!(
        "https://github.com/bazelbuild/bazel/releases/download/{}/bazel-{}-{}",
        spec.version, spec.version, spec.arch
    );
    let quoted_url = shell_quote(&url);
    let verify_clause = match spec.sha256.as_deref() {
        Some(sha) => {
            let quoted_sha = shell_quote(sha);
            format!(
                "ACTUAL=$(shasum -a 256 \"$TMP\" | awk '{{print $1}}'); [ \"$ACTUAL\" = {quoted_sha} ] || {{ echo \"SHA-256 mismatch: $ACTUAL\" >&2; rm -f \"$TMP\"; exit 1; }}; "
            )
        }
        None => String::new(),
    };
    format!(
        "mkdir -p \"$HOME/.local/bin\" && TMP=\"$HOME/.local/bin/bazel.tmp.$$\" && curl -fL --retry 3 --connect-timeout 20 -o \"$TMP\" {quoted_url} && {verify_clause}chmod +x \"$TMP\" && mv -f \"$TMP\" \"$HOME/.local/bin/bazel\" && for RC in \"$HOME/.zprofile\" \"$HOME/.zshrc\"; do touch \"$RC\"; grep -qF '.local/bin' \"$RC\" || printf '\\nexport PATH=\"$HOME/.local/bin:$PATH\"\\n' >> \"$RC\"; done && \"$HOME/.local/bin/bazel\" --version"
    )
}

/// Probes whether `bazel` or `bazelisk` is installed inside the guest macOS VM
/// and returns its reported version string (e.g. `"bazel 9.2.0"`).
pub async fn check_bazel_in_vm(
    ssh: &SshBuildClient,
    log_tx: flume::Sender<LogEntry>,
    cancel: CancellationToken,
) -> KyoResult<Option<String>> {
    let cmd = format!(
        "{GUEST_PATH_PREFIX}; BIN=$(command -v bazel || command -v bazelisk || true); if [ -z \"$BIN\" ]; then exit 0; fi; \"$BIN\" --version"
    );
    let env = BTreeMap::new();
    let res = ssh.exec_streaming(&cmd, None, &env, log_tx, cancel).await?;
    if res.exit_code != 0 {
        return Ok(None);
    }
    let ver = res
        .stdout_tail
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty() && l.to_ascii_lowercase().contains("bazel"))
        .map(ToOwned::to_owned);
    Ok(ver)
}

/// Installs Bazel into `~/.local/bin/bazel` inside the guest macOS VM over SSH.
pub async fn install_bazel_in_vm(
    ssh: &SshBuildClient,
    spec: &BazelInstallSpec,
    progress_tx: flume::Sender<String>,
    log_tx: flume::Sender<LogEntry>,
    cancel: CancellationToken,
) -> KyoResult<String> {
    let _ = progress_tx
        .send_async("Connecting to macOS VM over SSH...".to_owned())
        .await;
    ssh.probe_connect().await?;

    let _ = progress_tx
        .send_async(format!(
            "Downloading & installing Bazel {} ({}) over SSH...",
            spec.version, spec.arch
        ))
        .await;
    let cmd = build_guest_bazel_install_command(spec);
    let env = BTreeMap::new();
    let res = ssh.exec_streaming(&cmd, None, &env, log_tx, cancel).await?;
    if res.exit_code != 0 {
        return Err(KyoError::Vm {
            code: "BAZEL_INSTALL_FAILED",
            message: format!(
                "Bazel install exited with code {}. Check VM console for details.",
                res.exit_code
            ),
        });
    }
    let version = res
        .stdout_tail
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty() && l.to_ascii_lowercase().contains("bazel"))
        .unwrap_or(&spec.version)
        .to_owned();
    let _ = progress_tx
        .send_async(format!("Installed {version} in ~/.local/bin/bazel."))
        .await;
    Ok(version)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_safe_bazel_install_command_with_sha256() {
        let cmd = build_guest_bazel_install_command(&BazelInstallSpec::default());
        assert!(cmd.contains("bazel-9.2.0-darwin-x86_64"));
        assert!(cmd.contains(BAZEL_DEFAULT_DARWIN_X86_64_SHA256));
        assert!(cmd.contains("$HOME/.local/bin/bazel"));
        assert!(cmd.contains("shasum -a 256"));
    }

    #[test]
    fn resolves_bazel_spec_from_versions_json() {
        let dir = tempfile::tempdir().expect("tmp");
        let sha = "a".repeat(64);
        fs::write(
            dir.path().join("versions.json"),
            format!(r#"{{"bazel":"9.1.0:deadbeef","bazel_darwin_x86_64_sha256":"{sha}"}}"#),
        )
        .expect("w");
        let spec = resolve_bazel_spec(Some(&HostPath(dir.path().to_path_buf())));
        assert_eq!(spec.version, "9.1.0");
        assert_eq!(spec.sha256.as_deref(), Some(sha.as_str()));
    }
}
