use tokio_util::sync::CancellationToken;

use crate::error::KyoResult;
use crate::types::{HostPath, VmPath};
use crate::vm::controller::SharedDirTransport;
use crate::vm::ssh_client::SshBuildClient;

/// Synchronizes a host project directory into the guest macOS 27 workspace using
/// the configured `SharedDirTransport`.
/// Defaults to `SftpTarSync` (pure-Rust SFTP sync over `russh`) unless guest
/// `virtiofs` or `9p` support is explicitly enabled.
pub async fn sync_project(
    transport: SharedDirTransport,
    guest_workspace_root: &VmPath,
    project_host_dir: &HostPath,
    project_name: &str,
    ssh: &SshBuildClient,
    cancel: CancellationToken,
) -> KyoResult<VmPath> {
    let safe_name: String = project_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let guest_dir = VmPath(format!(
        "{}/{}",
        guest_workspace_root.as_str().trim_end_matches('/'),
        if safe_name.is_empty() {
            "Project"
        } else {
            &safe_name
        }
    ));

    match transport {
        SharedDirTransport::VirtioFs | SharedDirTransport::Plan9 => Ok(guest_dir),
        SharedDirTransport::SftpTarSync => {
            ssh.upload_dir(project_host_dir, &guest_dir, cancel).await?;
            Ok(guest_dir)
        }
    }
}
