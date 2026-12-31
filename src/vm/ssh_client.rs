use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use russh::client;
use russh::keys::{self, ssh_key::PublicKey};
use russh_sftp::client::SftpSession;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::error::{KyoError, KyoResult};
use crate::types::{HostPath, LogEntry, LogLevel, LogStreamKind, VmPath};
use crate::vm::controller::RemoteExecOutput;

/// Appends `text` to `tail`, keeping at most `max_bytes` while always splitting on UTF-8 char boundaries.
fn append_tail(tail: &mut String, text: &str, max_bytes: usize, trim_to: usize) {
    tail.push_str(text);
    tail.push('\n');
    if tail.len() > max_bytes {
        let mut drain = tail.len().saturating_sub(trim_to);
        while drain < tail.len() && !tail.is_char_boundary(drain) {
            drain += 1;
        }
        tail.drain(..drain);
    }
}

fn is_important_cr_segment(seg: &str) -> bool {
    let clean = crate::build::diagnostic_parser::strip_ansi_codes(seg);
    let trimmed = clean.trim_start();
    trimmed.starts_with("INFO:")
        || trimmed.starts_with("ERROR:")
        || trimmed.starts_with("FATAL:")
        || trimmed.starts_with("WARNING:")
        || trimmed.starts_with("Target ")
        || trimmed.starts_with("Build ")
}

/// Drains complete lines separated by `\n` (normalizing `\r\n` and bare `\r` progress updates)
/// from `pending`, while preserving Bazel `INFO:`/`ERROR:` summary segments overwritten by `\r`.
fn drain_complete_lines(pending: &mut String) -> Vec<String> {
    let mut lines = Vec::new();
    while let Some(pos) = pending.find('\n') {
        let raw = pending[..pos].trim_end_matches('\r');
        if raw.contains('\r') {
            let segments: Vec<&str> = raw.split('\r').filter(|s| !s.is_empty()).collect();
            let last_idx = segments.len().saturating_sub(1);
            for (idx, seg) in segments.iter().enumerate() {
                if idx == last_idx || is_important_cr_segment(seg) {
                    lines.push((*seg).to_owned());
                }
            }
            if segments.is_empty() {
                lines.push(String::new());
            }
        } else {
            lines.push(raw.to_owned());
        }
        pending.drain(..=pos);
    }
    lines
}

const SYNC_EXCLUDES: &[&str] = &[
    ".git",
    "target",
    "DerivedData",
    ".build",
    "node_modules",
    ".DS_Store",
    ".kyoide/out",
];

/// Builds GNU/BSD tar arguments for syncing `local_dir` without excluding nested `bazel-*` source directories.
fn tar_sync_args(local_dir: &Path) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = vec!["-C".into(), local_dir.as_os_str().to_os_string()];
    for ex in SYNC_EXCLUDES {
        args.push(format!("--exclude={ex}").into());
    }
    // Anchor Bazel output symlinks to the workspace root so subdirs like `build-system/bazel-rules` survive sync.
    args.push("--anchored".into());
    args.push("--exclude=./bazel-*".into());
    args.push("-cf".into());
    args.push("-".into());
    args.push(".".into());
    args
}

/// Builds `rsync -a --delete` arguments compatible with both GNU rsync and macOS `openrsync`.
/// Preserves guest-side root `bazel-*` symlinks (no `--delete-excluded`) and nested `bazel-*` dirs.
fn rsync_sync_args(
    ssh_rsh: &str,
    local_dir: &Path,
    user: &str,
    host: &str,
    remote_dir: &str,
) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = vec!["-a".into(), "--delete".into()];
    for ex in SYNC_EXCLUDES {
        args.push(format!("--exclude={ex}").into());
    }
    // Leading `/` anchors bazel-* exclusively to workspace root so `build-system/bazel-rules`
    // is synced while guest `bazel-bin`/`bazel-out` output symlinks stay untouched.
    args.push("--exclude=/bazel-*".into());
    args.push("-e".into());
    args.push(ssh_rsh.into());

    let local_trimmed = local_dir.to_string_lossy();
    let local_src = format!("{}/", local_trimmed.trim_end_matches('/'));
    let remote_trimmed = format!("{}/", remote_dir.trim_end_matches('/'));
    // Modern rsync (>=3.2.4) uses `--secluded-args` by default and passes the remote
    // path directly over the rsync protocol rather than through the remote shell, so
    // wrapping it in literal shell quotes would create a directory containing `'`.
    let remote_dst = format!("{user}@{host}:{remote_trimmed}");

    args.push(local_src.into());
    args.push(remote_dst.into());
    args
}

/// Builds the remote cleanup + tar-extract command used when `rsync` is unavailable.
fn tar_remote_clean_extract_cmd(remote_dir: &str) -> String {
    let q = shell_quote(remote_dir);
    format!(
        "mkdir -p {q} && find {q} -mindepth 1 -maxdepth 1 ! -name 'bazel-*' ! -name '.git' ! -name 'target' ! -name 'DerivedData' ! -name '.build' ! -name 'node_modules' -exec rm -rf -- {{}} + && COPYFILE_DISABLE=1 tar -xf - -C {q}"
    )
}

/// Strictly quotes a string for safe inclusion inside a POSIX remote shell command.
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

struct TofuHostHandler {
    endpoint: String,
    known_hosts_path: PathBuf,
}

impl client::Handler for TofuHostHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKey,
    ) -> Result<bool, Self::Error> {
        let key_text = match server_public_key.to_openssh() {
            Ok(s) => s,
            Err(_) => return Ok(false),
        };
        let existing = fs::read_to_string(&self.known_hosts_path).unwrap_or_default();
        for line in existing.lines() {
            let trimmed = line.trim();
            if let Some((host, stored_key)) = trimmed.split_once(' ')
                && host == self.endpoint
            {
                return Ok(stored_key.trim() == key_text.trim());
            }
        }
        // First connection (TOFU): record endpoint key atomically.
        if let Some(parent) = self.known_hosts_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let mut updated = existing;
        if !updated.is_empty() && !updated.ends_with('\n') {
            updated.push('\n');
        }
        updated.push_str(&format!("{} {}\n", self.endpoint, key_text.trim()));
        let _ = fs::write(&self.known_hosts_path, updated);
        Ok(true)
    }
}

/// Persistent SSH/SFTP client to the guest macOS 27 Anathema VM using `russh 0.50`
/// with 15s keepalive, TOFU `known_hosts` verification, and automatic reconnect.
pub struct SshBuildClient {
    host: String,
    port: u16,
    user: String,
    key_path: HostPath,
    known_hosts_path: PathBuf,
    handle: Mutex<Option<Arc<client::Handle<TofuHostHandler>>>>,
    seq: AtomicU64,
}

impl SshBuildClient {
    pub fn new(
        host: impl Into<String>,
        port: u16,
        user: impl Into<String>,
        key_path: HostPath,
        known_hosts_path: PathBuf,
    ) -> Self {
        Self {
            host: host.into(),
            port,
            user: user.into(),
            key_path,
            known_hosts_path,
            handle: Mutex::new(None),
            seq: AtomicU64::new(1),
        }
    }

    pub fn endpoint(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }

    fn next_seq(&self) -> u64 {
        self.seq.fetch_add(1, Ordering::Relaxed)
    }

    pub async fn probe_connect(&self) -> KyoResult<()> {
        let _ = self.connect_or_reuse().await?;
        Ok(())
    }

    async fn connect_or_reuse(&self) -> KyoResult<Arc<client::Handle<TofuHostHandler>>> {
        let mut guard = self.handle.lock().await;
        if let Some(existing) = guard.as_ref()
            && !existing.is_closed()
        {
            return Ok(Arc::clone(existing));
        }

        if !self.key_path.as_path().exists() {
            return Err(KyoError::Vm {
                code: "VM_SSH_KEY_MISSING",
                message: format!("Ed25519 key not found: {}", self.key_path.to_lossy_string()),
            });
        }

        let cfg = Arc::new(client::Config {
            keepalive_interval: Some(Duration::from_secs(15)),
            inactivity_timeout: Some(Duration::from_secs(300)),
            ..client::Config::default()
        });
        let handler = TofuHostHandler {
            endpoint: self.endpoint(),
            known_hosts_path: self.known_hosts_path.clone(),
        };
        let mut session = client::connect(cfg, (self.host.as_str(), self.port), handler)
            .await
            .map_err(|e| KyoError::Vm {
                code: "VM_SSH_CONNECT_FAILED",
                message: format!("{}: {e}", self.endpoint()),
            })?;

        let key_pair = keys::load_secret_key(self.key_path.as_path(), None).map_err(|e| {
            KyoError::Vm {
                code: "VM_SSH_KEY_INVALID",
                message: e.to_string(),
            }
        })?;
        let ok = session
            .authenticate_publickey(
                &self.user,
                keys::PrivateKeyWithHashAlg::new(Arc::new(key_pair), None),
            )
            .await
            .map_err(|e| KyoError::Vm {
                code: "VM_SSH_AUTH_FAILED",
                message: e.to_string(),
            })?
            .success();
        if !ok {
            return Err(KyoError::Vm {
                code: "VM_SSH_AUTH_REJECTED",
                message: format!("SSH key rejected for {}@{}", self.user, self.endpoint()),
            });
        }

        let arc = Arc::new(session);
        *guard = Some(Arc::clone(&arc));
        Ok(arc)
    }

    pub async fn disconnect(&self) {
        let _ = self.handle.lock().await.take();
    }

    pub async fn exec_streaming(
        &self,
        cmd: &str,
        cwd: Option<&VmPath>,
        env: &BTreeMap<String, String>,
        log_tx: flume::Sender<LogEntry>,
        cancel: CancellationToken,
    ) -> KyoResult<RemoteExecOutput> {
        let session = self.connect_or_reuse().await?;
        let mut ch = session.channel_open_session().await.map_err(|e| KyoError::Vm {
            code: "VM_SSH_CHANNEL_FAILED",
            message: e.to_string(),
        })?;

        let mut full_cmd = String::new();
        if let Some(dir) = cwd {
            full_cmd.push_str(&format!("cd {} && ", shell_quote(dir.as_str())));
        }
        for (k, v) in env {
            if k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                full_cmd.push_str(&format!("export {k}={}; ", shell_quote(v)));
            }
        }
        full_cmd.push_str(cmd);

        ch.exec(true, full_cmd).await.map_err(|e| KyoError::Vm {
            code: "VM_SSH_EXEC_FAILED",
            message: e.to_string(),
        })?;

        let mut stdout_tail = String::new();
        let mut stderr_tail = String::new();
        let mut stdout_pending = String::new();
        let mut stderr_pending = String::new();
        let mut exit_code: i32 = -1;
        loop {
            tokio::select! {
                _ = cancel.cancelled() => {
                    let _ = ch.close().await;
                    return Err(KyoError::Cancelled);
                }
                msg = ch.wait() => match msg {
                    Some(russh::ChannelMsg::Data { data }) => {
                        stdout_pending.push_str(&String::from_utf8_lossy(&data));
                        for line in drain_complete_lines(&mut stdout_pending) {
                            append_tail(&mut stdout_tail, &line, 16_384, 12_288);
                            let entry = LogEntry {
                                seq: self.next_seq(),
                                timestamp_ms: chrono::Utc::now().timestamp_millis(),
                                stream: LogStreamKind::VmSerial,
                                level: LogLevel::Info,
                                process: Some("anathema".to_owned()),
                                message: line,
                            };
                            if let Err(flume::TrySendError::Full(retry)) = log_tx.try_send(entry) {
                                tokio::task::yield_now().await;
                                let _ = log_tx.try_send(retry);
                            }
                        }
                    }
                    Some(russh::ChannelMsg::ExtendedData { data, .. }) => {
                        stderr_pending.push_str(&String::from_utf8_lossy(&data));
                        for line in drain_complete_lines(&mut stderr_pending) {
                            append_tail(&mut stderr_tail, &line, 16_384, 12_288);
                            let entry = LogEntry {
                                seq: self.next_seq(),
                                timestamp_ms: chrono::Utc::now().timestamp_millis(),
                                stream: LogStreamKind::BuildStderr,
                                level: LogLevel::Warn,
                                process: Some("anathema".to_owned()),
                                message: line,
                            };
                            if let Err(flume::TrySendError::Full(retry)) = log_tx.try_send(entry) {
                                tokio::task::yield_now().await;
                                let _ = log_tx.try_send(retry);
                            }
                        }
                    }
                    Some(russh::ChannelMsg::ExitStatus { exit_status }) => {
                        exit_code = exit_status as i32;
                    }
                    None => break,
                    _ => {}
                }
            }
        }
        let rem_out = stdout_pending.trim_matches(['\r', '\n']);
        if !rem_out.is_empty() {
            append_tail(&mut stdout_tail, rem_out, 16_384, 12_288);
            let _ = log_tx.try_send(LogEntry {
                seq: self.next_seq(),
                timestamp_ms: chrono::Utc::now().timestamp_millis(),
                stream: LogStreamKind::VmSerial,
                level: LogLevel::Info,
                process: Some("anathema".to_owned()),
                message: rem_out.to_owned(),
            });
        }
        let rem_err = stderr_pending.trim_matches(['\r', '\n']);
        if !rem_err.is_empty() {
            append_tail(&mut stderr_tail, rem_err, 16_384, 12_288);
            let _ = log_tx.try_send(LogEntry {
                seq: self.next_seq(),
                timestamp_ms: chrono::Utc::now().timestamp_millis(),
                stream: LogStreamKind::BuildStderr,
                level: LogLevel::Warn,
                process: Some("anathema".to_owned()),
                message: rem_err.to_owned(),
            });
        }

        Ok(RemoteExecOutput {
            exit_code,
            stdout_tail,
            stderr_tail,
        })
    }

    /// Executes a command over the pooled SSH session and captures raw stdout bytes
    /// (bounded to `max_bytes`) along with a trimmed stderr tail.
    pub async fn exec_capture_bytes(
        &self,
        cmd: &str,
        max_bytes: usize,
        cancel: CancellationToken,
    ) -> KyoResult<(i32, Vec<u8>, String)> {
        let session = self.connect_or_reuse().await?;
        let mut ch = session.channel_open_session().await.map_err(|e| KyoError::Vm {
            code: "VM_SSH_CHANNEL_FAILED",
            message: e.to_string(),
        })?;
        ch.exec(true, cmd).await.map_err(|e| KyoError::Vm {
            code: "VM_SSH_EXEC_FAILED",
            message: e.to_string(),
        })?;

        let mut stdout = Vec::new();
        let mut stderr_tail = String::new();
        let mut exit_code: i32 = -1;
        loop {
            tokio::select! {
                _ = cancel.cancelled() => {
                    let _ = ch.close().await;
                    return Err(KyoError::Cancelled);
                }
                msg = ch.wait() => match msg {
                    Some(russh::ChannelMsg::Data { data }) => {
                        if stdout.len() + data.len() > max_bytes {
                            let _ = ch.close().await;
                            return Err(KyoError::Vm {
                                code: "VM_SSH_OUTPUT_TOO_LARGE",
                                message: format!("Remote output exceeded {max_bytes} bytes"),
                            });
                        }
                        stdout.extend_from_slice(&data);
                    }
                    Some(russh::ChannelMsg::ExtendedData { data, .. }) => {
                        append_tail(&mut stderr_tail, &String::from_utf8_lossy(&data), 4096, 3072);
                    }
                    Some(russh::ChannelMsg::ExitStatus { exit_status }) => {
                        exit_code = exit_status as i32;
                    }
                    None => break,
                    _ => {}
                }
            }
        }
        Ok((exit_code, stdout, stderr_tail))
    }

    async fn open_sftp(&self) -> KyoResult<SftpSession> {
        let session = self.connect_or_reuse().await?;
        let ch = session.channel_open_session().await.map_err(|e| KyoError::Vm {
            code: "VM_SFTP_CHANNEL_FAILED",
            message: e.to_string(),
        })?;
        ch.request_subsystem(true, "sftp")
            .await
            .map_err(|e| KyoError::Vm {
                code: "VM_SFTP_SUBSYSTEM_FAILED",
                message: e.to_string(),
            })?;
        SftpSession::new(ch.into_stream())
            .await
            .map_err(|e| KyoError::Vm {
                code: "VM_SFTP_INIT_FAILED",
                message: e.to_string(),
            })
    }

    pub async fn upload_dir(
        &self,
        local_dir: &HostPath,
        remote_dir: &VmPath,
        cancel: CancellationToken,
    ) -> KyoResult<()> {
        if let (Ok(rsync_bin), Ok(ssh_bin)) = (which::which("rsync"), which::which("ssh")) {
            match self
                .upload_dir_via_rsync(rsync_bin, ssh_bin.clone(), local_dir, remote_dir, cancel.clone())
                .await
            {
                Ok(()) => return Ok(()),
                Err(KyoError::Cancelled) => return Err(KyoError::Cancelled),
                Err(err) => {
                    tracing::warn!(%err, "rsync workspace sync failed; falling back to clean tar sync");
                }
            }
        }
        if let (Ok(ssh_bin), Ok(tar_bin)) = (which::which("ssh"), which::which("tar")) {
            return self
                .upload_dir_via_openssh(ssh_bin, tar_bin, local_dir, remote_dir, cancel)
                .await;
        }
        let sftp = self.open_sftp().await?;
        ensure_remote_dir(&sftp, remote_dir.as_str()).await?;
        upload_dir_inner(
            &sftp,
            local_dir.as_path(),
            local_dir.as_path(),
            remote_dir.as_str(),
            &cancel,
        )
        .await
    }

    async fn upload_dir_via_rsync(
        &self,
        rsync_bin: PathBuf,
        ssh_bin: PathBuf,
        local_dir: &HostPath,
        remote_dir: &VmPath,
        cancel: CancellationToken,
    ) -> KyoResult<()> {
        use std::process::Stdio;
        use tokio::process::Command;

        let openssh_kh = self
            .known_hosts_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("openssh_known_hosts");
        if let Some(parent) = openssh_kh.parent() {
            let _ = tokio::fs::create_dir_all(parent).await;
        }

        // Ensure remote destination directory exists using the pooled SSH session (~2 ms).
        let mkdir_cmd = format!("mkdir -p {}", shell_quote(remote_dir.as_str()));
        let (mk_code, _, mk_err) = self
            .exec_capture_bytes(&mkdir_cmd, 4096, cancel.clone())
            .await?;
        if mk_code != 0 {
            return Err(KyoError::Vm {
                code: "VM_SSH_SYNC_FAILED",
                message: format!(
                    "Failed to create remote workspace {} (exit {mk_code}): {}",
                    remote_dir.as_str(),
                    mk_err.trim()
                ),
            });
        }

        let ssh_rsh = format!(
            "{} -o BatchMode=yes -o ConnectTimeout=10 -o ServerAliveInterval=15 -o ServerAliveCountMax=4 -o StrictHostKeyChecking=accept-new -o IdentitiesOnly=yes -o UserKnownHostsFile={} -i {} -p {}",
            shell_quote(&ssh_bin.to_string_lossy()),
            shell_quote(&openssh_kh.to_string_lossy()),
            shell_quote(&self.key_path.to_lossy_string()),
            self.port
        );
        let args = rsync_sync_args(
            &ssh_rsh,
            local_dir.as_path(),
            &self.user,
            &self.host,
            remote_dir.as_str(),
        );

        let mut cmd = Command::new(rsync_bin);
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd.spawn().map_err(|e| KyoError::Vm {
            code: "VM_RSYNC_FAILED",
            message: format!("Failed to spawn rsync: {e}"),
        })?;
        let stderr_task = child.stderr.take().map(|mut err| {
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                while let Ok(n) = err.read(&mut tmp).await {
                    if n == 0 {
                        break;
                    }
                    if buf.len() < 8192 {
                        let keep = (8192 - buf.len()).min(n);
                        buf.extend_from_slice(&tmp[..keep]);
                    }
                }
                String::from_utf8_lossy(&buf).trim().to_owned()
            })
        });

        let status = tokio::select! {
            _ = cancel.cancelled() => {
                let _ = child.kill().await;
                return Err(KyoError::Cancelled);
            }
            res = child.wait() => res.map_err(|e| KyoError::Vm {
                code: "VM_RSYNC_FAILED",
                message: e.to_string(),
            })?,
        };
        if !status.success() {
            let msg = match stderr_task {
                Some(t) => t.await.unwrap_or_default(),
                None => String::new(),
            };
            return Err(KyoError::Vm {
                code: "VM_RSYNC_FAILED",
                message: if msg.is_empty() {
                    format!("rsync exited with {status}")
                } else {
                    format!("rsync exited with {status}: {msg}")
                },
            });
        }
        Ok(())
    }

    async fn upload_dir_via_openssh(
        &self,
        ssh_bin: PathBuf,
        tar_bin: PathBuf,
        local_dir: &HostPath,
        remote_dir: &VmPath,
        cancel: CancellationToken,
    ) -> KyoResult<()> {
        use std::process::Stdio;
        use tokio::process::Command;

        let openssh_kh = self
            .known_hosts_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("openssh_known_hosts");
        if let Some(parent) = openssh_kh.parent() {
            let _ = tokio::fs::create_dir_all(parent).await;
        }

        let remote_cmd = tar_remote_clean_extract_cmd(remote_dir.as_str());

        let mut ssh_cmd = Command::new(ssh_bin);
        ssh_cmd
            .args([
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=10",
                "-o",
                "ServerAliveInterval=15",
                "-o",
                "ServerAliveCountMax=4",
                "-o",
                "StrictHostKeyChecking=accept-new",
                "-o",
                "IdentitiesOnly=yes",
                "-o",
            ])
            .arg(format!("UserKnownHostsFile={}", openssh_kh.to_string_lossy()))
            .arg("-i")
            .arg(self.key_path.as_path())
            .arg("-p")
            .arg(self.port.to_string())
            .arg(format!("{}@{}", self.user, self.host))
            .arg(remote_cmd)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut ssh_child = ssh_cmd.spawn().map_err(|e| KyoError::Vm {
            code: "VM_SSH_SYNC_FAILED",
            message: format!("Failed to spawn ssh: {e}"),
        })?;
        let mut ssh_stdin = ssh_child.stdin.take().ok_or_else(|| KyoError::Vm {
            code: "VM_SSH_SYNC_FAILED",
            message: "ssh stdin pipe unavailable".to_owned(),
        })?;
        let ssh_stderr = ssh_child.stderr.take().map(|mut err| {
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                while let Ok(n) = err.read(&mut tmp).await {
                    if n == 0 {
                        break;
                    }
                    if buf.len() < 8192 {
                        let keep = (8192 - buf.len()).min(n);
                        buf.extend_from_slice(&tmp[..keep]);
                    }
                }
                String::from_utf8_lossy(&buf).trim().to_owned()
            })
        });

        let mut tar_cmd = Command::new(tar_bin);
        tar_cmd
            .args(tar_sync_args(local_dir.as_path()))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut tar_child = tar_cmd.spawn().map_err(|e| KyoError::Vm {
            code: "VM_TAR_FAILED",
            message: format!("Failed to spawn tar: {e}"),
        })?;
        let mut tar_stdout = tar_child.stdout.take().ok_or_else(|| KyoError::Vm {
            code: "VM_TAR_FAILED",
            message: "tar stdout pipe unavailable".to_owned(),
        })?;
        let tar_stderr = tar_child.stderr.take().map(|mut err| {
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                while let Ok(n) = err.read(&mut tmp).await {
                    if n == 0 {
                        break;
                    }
                    if buf.len() < 4096 {
                        let keep = (4096 - buf.len()).min(n);
                        buf.extend_from_slice(&tmp[..keep]);
                    }
                }
                String::from_utf8_lossy(&buf).trim().to_owned()
            })
        });

        let mut buf = vec![0u8; 256 * 1024];
        loop {
            if cancel.is_cancelled() {
                let _ = tar_child.kill().await;
                let _ = ssh_child.kill().await;
                return Err(KyoError::Cancelled);
            }
            let n = tar_stdout.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            if let Err(e) = ssh_stdin.write_all(&buf[..n]).await {
                let _ = tar_child.kill().await;
                let _ = ssh_child.wait().await;
                let err_msg = match ssh_stderr {
                    Some(t) => t.await.unwrap_or_default(),
                    None => String::new(),
                };
                return Err(KyoError::Vm {
                    code: "VM_SSH_SYNC_FAILED",
                    message: if err_msg.is_empty() {
                        e.to_string()
                    } else {
                        format!("{e}: {err_msg}")
                    },
                });
            }
        }
        ssh_stdin.flush().await?;
        drop(ssh_stdin);

        let tar_status = tar_child.wait().await.map_err(|e| KyoError::Vm {
            code: "VM_TAR_FAILED",
            message: e.to_string(),
        })?;
        let ssh_status = tokio::select! {
            _ = cancel.cancelled() => {
                let _ = ssh_child.kill().await;
                return Err(KyoError::Cancelled);
            }
            res = ssh_child.wait() => res.map_err(|e| KyoError::Vm {
                code: "VM_SSH_SYNC_FAILED",
                message: e.to_string(),
            })?,
        };
        if !tar_status.success() {
            let msg = match tar_stderr {
                Some(t) => t.await.unwrap_or_default(),
                None => String::new(),
            };
            return Err(KyoError::Vm {
                code: "VM_TAR_FAILED",
                message: if msg.is_empty() {
                    format!("tar exited with {tar_status}")
                } else {
                    format!("tar exited with {tar_status}: {msg}")
                },
            });
        }
        if !ssh_status.success() {
            let msg = match ssh_stderr {
                Some(t) => t.await.unwrap_or_default(),
                None => String::new(),
            };
            return Err(KyoError::Vm {
                code: "VM_SSH_SYNC_FAILED",
                message: if msg.is_empty() {
                    format!("ssh tar extract exited with {ssh_status}")
                } else {
                    format!("ssh tar extract exited with {ssh_status}: {msg}")
                },
            });
        }
        Ok(())
    }

    /// Streams a large local file (e.g. a multi-GB `Xcode.xip`) to `remote_path`.
    /// Prefers system OpenSSH (`ssh` stdin pipe) to bypass `russh 0.50`'s hardcoded
    /// 1 GiB `rekey_write_limit` stall and achieve full loopback throughput; falls
    /// back to bounded 256 KiB SFTP writes if `ssh` is not installed.
    pub async fn upload_file_streaming(
        &self,
        local_file: &HostPath,
        remote_path: &str,
        progress_tx: flume::Sender<String>,
        cancel: CancellationToken,
    ) -> KyoResult<()> {
        if let Ok(ssh_bin) = which::which("ssh") {
            return self
                .upload_file_via_openssh(ssh_bin, local_file, remote_path, progress_tx, cancel)
                .await;
        }
        self.upload_file_via_sftp(local_file, remote_path, progress_tx, cancel)
            .await
    }

    async fn upload_file_via_openssh(
        &self,
        ssh_bin: PathBuf,
        local_file: &HostPath,
        remote_path: &str,
        progress_tx: flume::Sender<String>,
        cancel: CancellationToken,
    ) -> KyoResult<()> {
        use std::process::Stdio;
        use tokio::process::Command;

        let meta = tokio::fs::metadata(local_file.as_path()).await?;
        let total = meta.len().max(1);
        let total_gb = (total as f64) / (1024.0 * 1024.0 * 1024.0);

        let openssh_kh = self
            .known_hosts_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("openssh_known_hosts");
        if let Some(parent) = openssh_kh.parent() {
            let _ = tokio::fs::create_dir_all(parent).await;
        }

        let remote_cmd = match remote_path.rsplit_once('/') {
            Some((parent, _)) if !parent.is_empty() => {
                format!(
                    "mkdir -p {} && cat > {}",
                    shell_quote(parent),
                    shell_quote(remote_path)
                )
            }
            _ => format!("cat > {}", shell_quote(remote_path)),
        };

        let mut cmd = Command::new(ssh_bin);
        cmd.args([
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=10",
            "-o",
            "ServerAliveInterval=15",
            "-o",
            "ServerAliveCountMax=4",
            "-o",
            "StrictHostKeyChecking=accept-new",
            "-o",
            "IdentitiesOnly=yes",
            "-o",
        ])
        .arg(format!("UserKnownHostsFile={}", openssh_kh.to_string_lossy()))
        .arg("-i")
        .arg(self.key_path.as_path())
        .arg("-p")
        .arg(self.port.to_string())
        .arg(format!("{}@{}", self.user, self.host))
        .arg(remote_cmd)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

        let mut child = cmd.spawn().map_err(|e| KyoError::Vm {
            code: "VM_SSH_UPLOAD_FAILED",
            message: format!("Failed to spawn ssh: {e}"),
        })?;
        let mut stdin = child.stdin.take().ok_or_else(|| KyoError::Vm {
            code: "VM_SSH_UPLOAD_FAILED",
            message: "ssh stdin pipe unavailable".to_owned(),
        })?;
        let stderr_task = child.stderr.take().map(|mut err| {
            tokio::spawn(async move {
                let mut captured = Vec::new();
                let mut tmp = [0u8; 4096];
                while let Ok(n) = err.read(&mut tmp).await {
                    if n == 0 {
                        break;
                    }
                    if captured.len() < 8192 {
                        let keep = (8192 - captured.len()).min(n);
                        captured.extend_from_slice(&tmp[..keep]);
                    }
                }
                String::from_utf8_lossy(&captured).trim().to_owned()
            })
        });

        let mut src = tokio::fs::File::open(local_file.as_path()).await?;
        let mut buf = vec![0u8; 256 * 1024];
        let mut sent: u64 = 0;
        let started = std::time::Instant::now();
        let mut last_report = started;

        loop {
            if cancel.is_cancelled() {
                let _ = child.kill().await;
                return Err(KyoError::Cancelled);
            }
            let n = src.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            if let Err(e) = stdin.write_all(&buf[..n]).await {
                let _ = child.wait().await;
                let stderr_msg = match stderr_task {
                    Some(t) => t.await.unwrap_or_default(),
                    None => String::new(),
                };
                return Err(KyoError::Vm {
                    code: "VM_SSH_UPLOAD_FAILED",
                    message: if stderr_msg.is_empty() {
                        e.to_string()
                    } else {
                        format!("{e}: {stderr_msg}")
                    },
                });
            }
            sent += n as u64;
            if last_report.elapsed() >= Duration::from_millis(450) {
                let sent_gb = (sent as f64) / (1024.0 * 1024.0 * 1024.0);
                let pct = ((sent as f64 / total as f64) * 100.0).min(100.0);
                let mb_s = (sent as f64 / (1024.0 * 1024.0))
                    / started.elapsed().as_secs_f64().max(0.001);
                let _ = progress_tx.try_send(format!(
                    "Uploading Xcode.xip — {sent_gb:.2} / {total_gb:.2} GB ({pct:.0}%, {mb_s:.1} MB/s)"
                ));
                last_report = std::time::Instant::now();
            }
        }
        stdin.flush().await?;
        drop(stdin);

        let status = tokio::select! {
            _ = cancel.cancelled() => {
                let _ = child.kill().await;
                return Err(KyoError::Cancelled);
            }
            res = child.wait() => res.map_err(|e| KyoError::Vm {
                code: "VM_SSH_UPLOAD_FAILED",
                message: e.to_string(),
            })?,
        };
        let stderr_msg = match stderr_task {
            Some(t) => t.await.unwrap_or_default(),
            None => String::new(),
        };
        if !status.success() {
            return Err(KyoError::Vm {
                code: "VM_SSH_UPLOAD_FAILED",
                message: if stderr_msg.is_empty() {
                    format!("ssh upload exited with {status}")
                } else {
                    format!("ssh upload exited with {status}: {stderr_msg}")
                },
            });
        }
        let _ = progress_tx.try_send(format!("Uploaded Xcode.xip ({total_gb:.2} GB)."));
        Ok(())
    }

    async fn upload_file_via_sftp(
        &self,
        local_file: &HostPath,
        remote_path: &str,
        progress_tx: flume::Sender<String>,
        cancel: CancellationToken,
    ) -> KyoResult<()> {
        let meta = tokio::fs::metadata(local_file.as_path()).await?;
        let total = meta.len().max(1);
        let total_gb = (total as f64) / (1024.0 * 1024.0 * 1024.0);

        let sftp = self.open_sftp().await?;
        if let Some((parent, _)) = remote_path.rsplit_once('/')
            && !parent.is_empty()
        {
            ensure_remote_dir(&sftp, parent).await?;
        }
        let mut remote = sftp.create(remote_path).await.map_err(|e| KyoError::Vm {
            code: "VM_SFTP_UPLOAD_FAILED",
            message: format!("{remote_path}: {e}"),
        })?;
        let mut src = tokio::fs::File::open(local_file.as_path()).await?;
        let mut buf = vec![0u8; 256 * 1024];
        let mut sent: u64 = 0;
        let mut last_report = std::time::Instant::now();

        loop {
            if cancel.is_cancelled() {
                return Err(KyoError::Cancelled);
            }
            let n = src.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            remote
                .write_all(&buf[..n])
                .await
                .map_err(|e| KyoError::Vm {
                    code: "VM_SFTP_UPLOAD_FAILED",
                    message: e.to_string(),
                })?;
            sent += n as u64;
            if last_report.elapsed() >= Duration::from_millis(450) {
                let sent_gb = (sent as f64) / (1024.0 * 1024.0 * 1024.0);
                let pct = ((sent as f64 / total as f64) * 100.0).min(100.0);
                let _ = progress_tx.try_send(format!(
                    "Uploading Xcode.xip — {sent_gb:.2} / {total_gb:.2} GB ({pct:.0}%)"
                ));
                last_report = std::time::Instant::now();
            }
        }
        remote.shutdown().await.map_err(|e| KyoError::Vm {
            code: "VM_SFTP_UPLOAD_FAILED",
            message: e.to_string(),
        })?;
        let _ = progress_tx.try_send(format!("Uploaded Xcode.xip ({total_gb:.2} GB)."));
        Ok(())
    }

    pub async fn download_path(
        &self,
        remote_path: &VmPath,
        local_dest: &HostPath,
        cancel: CancellationToken,
    ) -> KyoResult<()> {
        if cancel.is_cancelled() {
            return Err(KyoError::Cancelled);
        }
        let sftp = self.open_sftp().await?;
        let meta = sftp
            .metadata(remote_path.as_str())
            .await
            .map_err(|e| KyoError::Vm {
                code: "VM_SFTP_STAT_FAILED",
                message: format!("{}: {e}", remote_path.as_str()),
            })?;
        if meta.is_dir() {
            download_dir_inner(&sftp, remote_path.as_str(), local_dest.as_path(), &cancel).await
        } else {
            if let Some(parent) = local_dest.as_path().parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            // Stream large IPA artifacts over OpenSSH to avoid russh 0.50's 1 GiB rekey stall and OOM.
            if let Ok(ssh_bin) = which::which("ssh") {
                return self
                    .download_file_via_openssh(ssh_bin, remote_path, local_dest, cancel)
                    .await;
            }
            download_file_streaming_sftp(&sftp, remote_path.as_str(), local_dest.as_path(), &cancel)
                .await
        }
    }

    async fn download_file_via_openssh(
        &self,
        ssh_bin: PathBuf,
        remote_path: &VmPath,
        local_dest: &HostPath,
        cancel: CancellationToken,
    ) -> KyoResult<()> {
        use std::process::Stdio;
        use tokio::process::Command;

        let openssh_kh = self
            .known_hosts_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("openssh_known_hosts");
        let mut cmd = Command::new(ssh_bin);
        cmd.args([
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=10",
            "-o",
            "ServerAliveInterval=15",
            "-o",
            "ServerAliveCountMax=4",
            "-o",
            "StrictHostKeyChecking=accept-new",
            "-o",
            "IdentitiesOnly=yes",
            "-o",
        ])
        .arg(format!("UserKnownHostsFile={}", openssh_kh.to_string_lossy()))
        .arg("-i")
        .arg(self.key_path.as_path())
        .arg("-p")
        .arg(self.port.to_string())
        .arg(format!("{}@{}", self.user, self.host))
        .arg(format!("cat {}", shell_quote(remote_path.as_str())))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

        let mut child = cmd.spawn().map_err(|e| KyoError::Vm {
            code: "VM_SSH_DOWNLOAD_FAILED",
            message: format!("Failed to spawn ssh: {e}"),
        })?;
        let mut stdout = child.stdout.take().ok_or_else(|| KyoError::Vm {
            code: "VM_SSH_DOWNLOAD_FAILED",
            message: "ssh stdout pipe unavailable".to_owned(),
        })?;
        let stderr_task = child.stderr.take().map(|mut err| {
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                while let Ok(n) = err.read(&mut tmp).await {
                    if n == 0 {
                        break;
                    }
                    if buf.len() < 4096 {
                        let keep = (4096 - buf.len()).min(n);
                        buf.extend_from_slice(&tmp[..keep]);
                    }
                }
                String::from_utf8_lossy(&buf).trim().to_owned()
            })
        });

        let mut dst = tokio::fs::File::create(local_dest.as_path()).await?;
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            if cancel.is_cancelled() {
                let _ = child.kill().await;
                let _ = tokio::fs::remove_file(local_dest.as_path()).await;
                return Err(KyoError::Cancelled);
            }
            let n = stdout.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            dst.write_all(&buf[..n]).await?;
        }
        dst.flush().await?;
        let status = child.wait().await.map_err(|e| KyoError::Vm {
            code: "VM_SSH_DOWNLOAD_FAILED",
            message: e.to_string(),
        })?;
        if !status.success() {
            let _ = tokio::fs::remove_file(local_dest.as_path()).await;
            let err_msg = match stderr_task {
                Some(t) => t.await.unwrap_or_default(),
                None => String::new(),
            };
            return Err(KyoError::Vm {
                code: "VM_SSH_DOWNLOAD_FAILED",
                message: if err_msg.is_empty() {
                    format!("ssh download exited with {status}")
                } else {
                    format!("ssh download exited with {status}: {err_msg}")
                },
            });
        }
        Ok(())
    }
}

fn should_skip_sync(name: &str) -> bool {
    matches!(
        name,
        ".git" | "target" | "DerivedData" | ".build" | "node_modules" | ".DS_Store"
    )
}

async fn ensure_remote_dir(sftp: &SftpSession, remote: &str) -> KyoResult<()> {
    let mut acc = String::new();
    for part in remote.split('/').filter(|p| !p.is_empty()) {
        acc.push('/');
        acc.push_str(part);
        if sftp.metadata(&acc).await.is_err() {
            let _ = sftp.create_dir(&acc).await;
        }
    }
    Ok(())
}

fn upload_dir_inner<'a>(
    sftp: &'a SftpSession,
    root: &'a Path,
    current: &'a Path,
    remote_root: &'a str,
    cancel: &'a CancellationToken,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = KyoResult<()>> + Send + 'a>> {
    Box::pin(async move {
        let mut rd = tokio::fs::read_dir(current).await?;
        while let Some(entry) = rd.next_entry().await? {
            if cancel.is_cancelled() {
                return Err(KyoError::Cancelled);
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if should_skip_sync(&name) {
                continue;
            }
            let path = entry.path();
            let rel = path.strip_prefix(root).map_err(|e| KyoError::Vm {
                code: "VM_SYNC_REL_PATH",
                message: e.to_string(),
            })?;
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            if rel_str == ".kyoide/out" || rel_str.starts_with(".kyoide/out/") {
                continue;
            }
            let remote_path = format!("{}/{}", remote_root.trim_end_matches('/'), rel_str);
            let meta = entry.metadata().await?;
            if meta.is_dir() {
                let _ = sftp.create_dir(&remote_path).await;
                upload_dir_inner(sftp, root, &path, remote_root, cancel).await?;
            } else if meta.is_file() {
                let bytes = tokio::fs::read(&path).await?;
                let mut f = sftp.create(&remote_path).await.map_err(|e| KyoError::Vm {
                    code: "VM_SFTP_UPLOAD_FAILED",
                    message: format!("{remote_path}: {e}"),
                })?;
                f.write_all(&bytes).await.map_err(|e| KyoError::Vm {
                    code: "VM_SFTP_UPLOAD_FAILED",
                    message: e.to_string(),
                })?;
                f.shutdown().await.map_err(|e| KyoError::Vm {
                    code: "VM_SFTP_UPLOAD_FAILED",
                    message: e.to_string(),
                })?;
            }
        }
        Ok(())
    })
}

async fn download_file_streaming_sftp(
    sftp: &SftpSession,
    remote_path: &str,
    local_dest: &Path,
    cancel: &CancellationToken,
) -> KyoResult<()> {
    let mut src = sftp.open(remote_path).await.map_err(|e| KyoError::Vm {
        code: "VM_SFTP_OPEN_FAILED",
        message: format!("{remote_path}: {e}"),
    })?;
    let mut dst = tokio::fs::File::create(local_dest).await?;
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        if cancel.is_cancelled() {
            let _ = tokio::fs::remove_file(local_dest).await;
            return Err(KyoError::Cancelled);
        }
        let n = src.read(&mut buf).await.map_err(|e| KyoError::Vm {
            code: "VM_SFTP_READ_FAILED",
            message: e.to_string(),
        })?;
        if n == 0 {
            break;
        }
        dst.write_all(&buf[..n]).await?;
    }
    dst.flush().await?;
    Ok(())
}

fn download_dir_inner<'a>(
    sftp: &'a SftpSession,
    remote_dir: &'a str,
    local_dir: &'a Path,
    cancel: &'a CancellationToken,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = KyoResult<()>> + Send + 'a>> {
    Box::pin(async move {
        tokio::fs::create_dir_all(local_dir).await?;
        let entries = sftp.read_dir(remote_dir).await.map_err(|e| KyoError::Vm {
            code: "VM_SFTP_READDIR_FAILED",
            message: format!("{remote_dir}: {e}"),
        })?;
        for entry in entries {
            if cancel.is_cancelled() {
                return Err(KyoError::Cancelled);
            }
            let name = entry.file_name();
            if name == "." || name == ".." {
                continue;
            }
            if name.contains('/') || name.contains('\\') || name == ".." {
                return Err(KyoError::UnsafePath {
                    code: "SFTP_TRAVERSAL",
                    path: name,
                });
            }
            let r_child = format!("{}/{}", remote_dir.trim_end_matches('/'), name);
            let l_child = local_dir.join(&name);
            if entry.file_type().is_dir() {
                download_dir_inner(sftp, &r_child, &l_child, cancel).await?;
            } else {
                download_file_streaming_sftp(sftp, &r_child, &l_child, cancel).await?;
            }
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_posix_shell_arguments_safely() {
        assert_eq!(shell_quote("MyApp"), "'MyApp'");
        assert_eq!(shell_quote("a'b; rm -rf /"), "'a'\\''b; rm -rf /'");
    }

    #[test]
    fn tar_sync_anchors_bazel_exclude_to_root() {
        let args: Vec<String> = tar_sync_args(Path::new("/work/App"))
            .into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(args.iter().any(|a| a == "--anchored"));
        assert!(args.iter().any(|a| a == "--exclude=./bazel-*"));
        assert!(!args.iter().any(|a| a == "--exclude=bazel-*"));
    }

    #[test]
    fn rsync_sync_deletes_stale_files_and_anchors_root_bazel_symlinks() {
        let args: Vec<String> = rsync_sync_args(
            "ssh -p 2222",
            Path::new("/work/KyoGram"),
            "nurssssky",
            "127.0.0.1",
            "/Users/nurssssky/KyoWorkspace/KyoGram",
        )
        .into_iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
        assert!(args.contains(&"-a".to_owned()));
        assert!(args.contains(&"--delete".to_owned()));
        assert!(!args.contains(&"--delete-excluded".to_owned()));
        assert!(args.contains(&"--exclude=/bazel-*".to_owned()));
        assert_eq!(args[args.len() - 2], "/work/KyoGram/");
        assert_eq!(
            args[args.len() - 1],
            "nurssssky@127.0.0.1:/Users/nurssssky/KyoWorkspace/KyoGram/"
        );

        let tar_clean = tar_remote_clean_extract_cmd("/Users/nurssssky/KyoWorkspace/KyoGram");
        assert!(tar_clean.contains("! -name 'bazel-*'"));
        assert!(tar_clean.contains("rm -rf --"));
        assert!(tar_clean.contains("tar -xf - -C"));
    }

    #[test]
    fn drain_complete_lines_and_append_tail_preserve_utf8() {
        let mut pending = "alpha\r\nstep 1\rstep 2\npart".to_owned();
        let lines = drain_complete_lines(&mut pending);
        assert_eq!(lines, vec!["alpha", "step 2"]);
        assert_eq!(pending, "part");

        let mut bazel = "INFO: 12186 processes: 9400 disk cache hit, 2786 local.\r[12,186 / 12,186] done\n".to_owned();
        let bazel_lines = drain_complete_lines(&mut bazel);
        assert_eq!(
            bazel_lines,
            vec![
                "INFO: 12186 processes: 9400 disk cache hit, 2786 local.",
                "[12,186 / 12,186] done"
            ]
        );

        let mut tail = String::new();
        for _ in 0..20 {
            append_tail(&mut tail, "ошибка компиляции 🔧", 64, 32);
        }
        assert!(tail.len() <= 64);
    }
}
