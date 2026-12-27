use std::fs::OpenOptions;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::error::{KyoError, KyoResult};
use crate::platform::environment::{
    BuildEnvironment, CommandSpec, EnvCapabilities, ExitSummary, OutputLine, RawProcess,
    SpawnedProcess,
};
use crate::platform::path_translator::{IdentityTranslator, PathTranslator};
use crate::platform::process_supervisor::ProcessSupervisorHandle;
use crate::types::EnvPath;

#[derive(Debug, Default)]
pub struct HostUnixEnvironment {
    translator: IdentityTranslator,
}

impl HostUnixEnvironment {
    pub fn new() -> Self {
        Self::default()
    }
}

fn check_kvm() -> (bool, bool) {
    let kvm = Path::new("/dev/kvm");
    if !kvm.exists() {
        return (false, false);
    }
    let writable = OpenOptions::new().read(true).write(true).open(kvm).is_ok();
    (true, writable)
}

#[async_trait]
impl BuildEnvironment for HostUnixEnvironment {
    fn translator(&self) -> &dyn PathTranslator {
        &self.translator
    }

    fn is_wsl(&self) -> bool {
        false
    }

    async fn probe_capabilities(&self, cancel: CancellationToken) -> KyoResult<EnvCapabilities> {
        if cancel.is_cancelled() {
            return Err(KyoError::Cancelled);
        }
        let (has_kvm, kvm_writable) = check_kvm();
        let has_theos = std::env::var_os("THEOS")
            .map(std::path::PathBuf::from)
            .is_some_and(|p| p.exists())
            || std::env::var_os("HOME")
                .map(|h| std::path::PathBuf::from(h).join("theos"))
                .is_some_and(|p| p.exists());

        Ok(EnvCapabilities {
            os_label: "linux-host".to_owned(),
            has_kvm,
            kvm_writable,
            has_zsign: which::which("zsign").is_ok(),
            has_xtool: which::which("xtool").is_ok(),
            has_theos,
            has_swift: which::which("swift").is_ok(),
            has_sourcekit_lsp: which::which("sourcekit-lsp").is_ok(),
            has_bazel: which::which("bazel").is_ok() || which::which("bazelisk").is_ok(),
            has_qemu: which::which("qemu-system-x86_64").is_ok(),
            wsl_ip: None,
        })
    }

    async fn run_capture(
        &self,
        spec: CommandSpec,
        timeout: Duration,
        cancel: CancellationToken,
    ) -> KyoResult<(i32, String, String)> {
        let mut cmd = Command::new(&spec.program);
        cmd.args(&spec.args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(cwd) = &spec.cwd {
            cmd.current_dir(cwd.as_str());
        }
        for key in &spec.env_remove {
            cmd.env_remove(key);
        }
        for (k, v) in &spec.env {
            cmd.env(k, v);
        }

        let fut = cmd.output();
        let output = tokio::select! {
            _ = cancel.cancelled() => return Err(KyoError::Cancelled),
            res = tokio::time::timeout(timeout, fut) => {
                match res {
                    Ok(Ok(out)) => out,
                    Ok(Err(e)) => return Err(KyoError::Platform {
                        code: "PROC_SPAWN_FAILED",
                        message: format!("{}: {e}", spec.redacted_display()),
                    }),
                    Err(_) => return Err(KyoError::Platform {
                        code: "PROC_TIMEOUT",
                        message: format!("Command timed out after {:?}: {}", timeout, spec.redacted_display()),
                    }),
                }
            }
        };

        Ok((
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ))
    }

    async fn spawn_streaming(
        &self,
        spec: CommandSpec,
        cancel: CancellationToken,
    ) -> KyoResult<SpawnedProcess> {
        if cancel.is_cancelled() {
            return Err(KyoError::Cancelled);
        }

        let mut cmd = Command::new(&spec.program);
        cmd.args(&spec.args)
            .stdin(if spec.stdin_piped {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        if let Some(cwd) = &spec.cwd {
            cmd.current_dir(cwd.as_str());
        }
        for key in &spec.env_remove {
            cmd.env_remove(key);
        }
        for (k, v) in &spec.env {
            cmd.env(k, v);
        }

        // Put child in its own process group so `killpg` kills the entire tree.
        unsafe {
            cmd.pre_exec(|| {
                nix::unistd::setsid()
                    .map(|_| ())
                    .map_err(std::io::Error::from)
            });
        }

        let mut child = cmd.spawn().map_err(|e| KyoError::Platform {
            code: "PROC_SPAWN_FAILED",
            message: format!("{}: {e}", spec.redacted_display()),
        })?;

        let pid = child.id().unwrap_or(0) as i32;
        let supervisor = Arc::new(ProcessSupervisorHandle::from_unix_pgid(pid));
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        let (tx, rx) = tokio::sync::mpsc::channel(1024);

        if let Some(out) = stdout {
            let tx_out = tx.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(out).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if tx_out.send(OutputLine::Stdout(line)).await.is_err() {
                        break;
                    }
                }
            });
        }
        if let Some(err) = stderr {
            let tx_err = tx;
            tokio::spawn(async move {
                let mut lines = BufReader::new(err).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if tx_err.send(OutputLine::Stderr(line)).await.is_err() {
                        break;
                    }
                }
            });
        }

        let sup_wait = Arc::clone(&supervisor);
        let started = Instant::now();
        let wait_handle = tokio::spawn(async move {
            tokio::select! {
                _ = cancel.cancelled() => {
                    let _ = sup_wait.terminate_tree(Duration::from_secs(2)).await;
                    let _ = child.wait().await;
                    Ok(ExitSummary {
                        exit_code: None,
                        duration: started.elapsed(),
                        was_cancelled: true,
                    })
                }
                status = child.wait() => {
                    let status = status?;
                    Ok(ExitSummary {
                        exit_code: status.code(),
                        duration: started.elapsed(),
                        was_cancelled: false,
                    })
                }
            }
        });

        Ok(SpawnedProcess {
            output_rx: rx,
            wait_handle,
            stdin,
            supervisor,
        })
    }

    async fn spawn_raw(
        &self,
        spec: CommandSpec,
        cancel: CancellationToken,
    ) -> KyoResult<RawProcess> {
        if cancel.is_cancelled() {
            return Err(KyoError::Cancelled);
        }

        let mut cmd = Command::new(&spec.program);
        cmd.args(&spec.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        if let Some(cwd) = &spec.cwd {
            cmd.current_dir(cwd.as_str());
        }
        for key in &spec.env_remove {
            cmd.env_remove(key);
        }
        for (k, v) in &spec.env {
            cmd.env(k, v);
        }

        unsafe {
            cmd.pre_exec(|| {
                nix::unistd::setsid()
                    .map(|_| ())
                    .map_err(std::io::Error::from)
            });
        }

        let mut child = cmd.spawn().map_err(|e| KyoError::Platform {
            code: "PROC_SPAWN_FAILED",
            message: format!("{}: {e}", spec.redacted_display()),
        })?;

        let pid = child.id().unwrap_or(0) as i32;
        let supervisor = Arc::new(ProcessSupervisorHandle::from_unix_pgid(pid));
        let stdin = child.stdin.take().ok_or_else(|| KyoError::Platform {
            code: "PROC_NO_STDIN",
            message: "child stdin pipe missing".to_owned(),
        })?;
        let stdout = child.stdout.take().ok_or_else(|| KyoError::Platform {
            code: "PROC_NO_STDOUT",
            message: "child stdout pipe missing".to_owned(),
        })?;
        let stderr = child.stderr.take();

        let (stderr_tx, stderr_rx) = tokio::sync::mpsc::channel(256);
        if let Some(err) = stderr {
            tokio::spawn(async move {
                let mut lines = BufReader::new(err).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if stderr_tx.send(line).await.is_err() {
                        break;
                    }
                }
            });
        }

        let sup_wait = Arc::clone(&supervisor);
        let started = Instant::now();
        let wait_handle = tokio::spawn(async move {
            tokio::select! {
                _ = cancel.cancelled() => {
                    let _ = sup_wait.terminate_tree(Duration::from_secs(2)).await;
                    let _ = child.wait().await;
                    Ok(ExitSummary {
                        exit_code: None,
                        duration: started.elapsed(),
                        was_cancelled: true,
                    })
                }
                status = child.wait() => {
                    let status = status?;
                    Ok(ExitSummary {
                        exit_code: status.code(),
                        duration: started.elapsed(),
                        was_cancelled: false,
                    })
                }
            }
        });

        Ok(RawProcess {
            stdin,
            stdout,
            stderr_rx,
            wait_handle,
            supervisor,
        })
    }

    async fn file_exists(&self, path: &EnvPath, _cancel: CancellationToken) -> KyoResult<bool> {
        Ok(tokio::fs::try_exists(path.as_str()).await.unwrap_or(false))
    }

    async fn env_home_dir(&self, _cancel: CancellationToken) -> KyoResult<EnvPath> {
        let home = std::env::var("HOME").map_err(|_| KyoError::Platform {
            code: "ENV_NO_HOME",
            message: "HOME environment variable is not set".to_owned(),
        })?;
        Ok(EnvPath(home))
    }
}
