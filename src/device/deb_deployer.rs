use std::sync::Arc;
use std::time::Duration;

use russh::client;
use russh::keys::{self, ssh_key::PublicKey};
use russh_sftp::client::SftpSession;
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

use crate::error::{KyoError, KyoResult};
use crate::types::HostPath;

#[derive(Debug, Clone)]
pub struct SshDebConfig {
    pub user: String,
    pub password: Option<String>,
    pub private_key: Option<HostPath>,
}

impl Default for SshDebConfig {
    fn default() -> Self {
        Self {
            user: "root".to_owned(),
            password: None,
            private_key: None,
        }
    }
}

struct AcceptHostHandler;

impl client::Handler for AcceptHostHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        _server_public_key: &PublicKey,
    ) -> Result<bool, Self::Error> {
        // Loopback USB SSH tunnel targets the physically attached device.
        Ok(true)
    }
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Uploads a `.deb` package over SFTP (`russh 0.50` + `russh-sftp`), runs
/// `dpkg -i` on the jailbroken device, and optionally runs `respring_command`.
pub async fn deploy_deb_over_ssh(
    host: &str,
    port: u16,
    cfg: &SshDebConfig,
    deb_path: &HostPath,
    respring_command: Option<&str>,
    cancel: CancellationToken,
) -> KyoResult<()> {
    if cancel.is_cancelled() {
        return Err(KyoError::Cancelled);
    }

    let ssh_cfg = Arc::new(client::Config {
        inactivity_timeout: Some(Duration::from_secs(30)),
        ..client::Config::default()
    });
    let mut session = client::connect(ssh_cfg, (host, port), AcceptHostHandler)
        .await
        .map_err(|e| KyoError::Device {
            code: "SSH_CONNECT_FAILED",
            udid: None,
            message: format!("{host}:{port}: {e}"),
        })?;

    let authenticated = if let Some(ref key_path) = cfg.private_key {
        let key_pair = keys::load_secret_key(key_path.as_path(), None).map_err(|e| {
            KyoError::Device {
                code: "SSH_KEY_FAILED",
                udid: None,
                message: e.to_string(),
            }
        })?;
        session
            .authenticate_publickey(
                &cfg.user,
                keys::PrivateKeyWithHashAlg::new(Arc::new(key_pair), None),
            )
            .await
            .map_err(|e| KyoError::Device {
                code: "SSH_AUTH_FAILED",
                udid: None,
                message: e.to_string(),
            })?
            .success()
    } else if let Some(ref pwd) = cfg.password {
        session
            .authenticate_password(&cfg.user, pwd)
            .await
            .map_err(|e| KyoError::Device {
                code: "SSH_AUTH_FAILED",
                udid: None,
                message: e.to_string(),
            })?
            .success()
    } else {
        return Err(KyoError::Device {
            code: "SSH_NO_CREDENTIALS",
            udid: None,
            message: "Configure SSH key or password for jailbroken device deploy.".to_owned(),
        });
    };

    if !authenticated {
        return Err(KyoError::Device {
            code: "SSH_AUTH_REJECTED",
            udid: None,
            message: format!("SSH authentication rejected for user '{}'", cfg.user),
        });
    }

    let file_name = deb_path
        .as_path()
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "package.deb".to_owned());
    let remote_deb = format!("/tmp/{file_name}");

    let sftp_channel = session.channel_open_session().await.map_err(|e| KyoError::Device {
        code: "SSH_CHANNEL_FAILED",
        udid: None,
        message: e.to_string(),
    })?;
    sftp_channel
        .request_subsystem(true, "sftp")
        .await
        .map_err(|e| KyoError::Device {
            code: "SFTP_SUBSYSTEM_FAILED",
            udid: None,
            message: e.to_string(),
        })?;
    let sftp = SftpSession::new(sftp_channel.into_stream())
        .await
        .map_err(|e| KyoError::Device {
            code: "SFTP_INIT_FAILED",
            udid: None,
            message: e.to_string(),
        })?;

    let deb_bytes = tokio::fs::read(deb_path.as_path()).await?;
    let mut remote_file = sftp.create(&remote_deb).await.map_err(|e| KyoError::Device {
        code: "SFTP_UPLOAD_FAILED",
        udid: None,
        message: format!("{remote_deb}: {e}"),
    })?;
    remote_file
        .write_all(&deb_bytes)
        .await
        .map_err(|e| KyoError::Device {
            code: "SFTP_UPLOAD_FAILED",
            udid: None,
            message: e.to_string(),
        })?;
    remote_file.shutdown().await.map_err(|e| KyoError::Device {
        code: "SFTP_UPLOAD_FAILED",
        udid: None,
        message: e.to_string(),
    })?;
    drop(sftp);

    let mut install_cmd = format!("dpkg -i {}", shell_quote(&remote_deb));
    if let Some(respring) = respring_command.filter(|s| !s.trim().is_empty()) {
        install_cmd.push_str(" && ");
        install_cmd.push_str(respring.trim());
    }

    let mut exec_ch = session.channel_open_session().await.map_err(|e| KyoError::Device {
        code: "SSH_EXEC_FAILED",
        udid: None,
        message: e.to_string(),
    })?;
    exec_ch.exec(true, install_cmd).await.map_err(|e| KyoError::Device {
        code: "SSH_EXEC_FAILED",
        udid: None,
        message: e.to_string(),
    })?;

    let mut exit_code: Option<u32> = None;
    loop {
        tokio::select! {
            _ = cancel.cancelled() => return Err(KyoError::Cancelled),
            msg = exec_ch.wait() => match msg {
                Some(russh::ChannelMsg::ExitStatus { exit_status }) => exit_code = Some(exit_status),
                None => break,
                _ => {}
            }
        }
    }

    if exit_code != Some(0) {
        return Err(KyoError::Device {
            code: "DEB_INSTALL_FAILED",
            udid: None,
            message: format!("dpkg exited with status {exit_code:?}"),
        });
    }
    Ok(())
}
