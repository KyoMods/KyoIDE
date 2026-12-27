use std::os::windows::process::CommandExt;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};

use crate::error::{KyoError, KyoResult};
use crate::platform::environment::{
    BuildEnvironment, CommandSpec, EnvCapabilities, ExitSummary, OutputLine, RawProcess,
    SpawnedProcess,
};
use crate::platform::path_translator::{PathTranslator, WslPathTranslator};
use crate::platform::process_supervisor::ProcessSupervisorHandle;
use crate::types::EnvPath;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub struct WindowsWslEnvironment {
    pub distro_name: String,
    pub translator: WslPathTranslator,
    pub wrapper_script_env_path: EnvPath,
}

impl WindowsWslEnvironment {
    pub fn new(distro_name: impl Into<String>) -> Self {
        let distro = distro_name.into();
        Self {
            translator: WslPathTranslator::new(distro.clone()),
            distro_name: distro,
            wrapper_script_env_path: EnvPath("/usr/local/lib/kyoide/wsl-exec-wrapper.sh".to_owned()),
        }
    }

    fn build_wsl_command(&self, spec: &CommandSpec) -> Command {
        let mut cmd = Command::new("wsl.exe");
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd.arg("-d").arg(&self.distro_name);
        if let Some(cwd) = &spec.cwd {
            cmd.arg("--cd").arg(cwd.as_str());
        }
        cmd.arg("--");
        cmd.arg(&spec.program);
        cmd.args(&spec.args);
        cmd
    }

    /// Launches the guest command via `wsl-exec-wrapper.sh` (or an equivalent inline
    /// `setsid` fallback if the script has not been deployed into the distro yet) so
    /// KyoIDE can reliably signal and kill the entire guest PGID inside WSL2.
    fn build_wrapped_wsl_command(&self, spec: &CommandSpec, pgid_file: &str) -> Command {
        let mut cmd = Command::new("wsl.exe");
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd.arg("-d").arg(&self.distro_name);
        if let Some(cwd) = &spec.cwd {
            cmd.arg("--cd").arg(cwd.as_str());
        }
        cmd.args([
            "--",
            "sh",
            "-c",
            r#"W="$1"; P="$2"; shift 2; if [ -x "$W" ]; then exec "$W" "$P" "$@"; fi; mkdir -p "$(dirname "$P")"; printf '%s\n' "$$" > "$P"; if command -v setsid >/dev/null 2>&1; then exec setsid "$@"; else exec "$@"; fi"#,
            "_",
            self.wrapper_script_env_path.as_str(),
            pgid_file,
        ]);
        cmd.arg(&spec.program);
        cmd.args(&spec.args);
        cmd
    }
}

fn create_kill_on_close_job(child_handle: HANDLE) -> isize {
    unsafe {
        let Ok(job) = CreateJobObjectW(None, None) else {
            return 0;
        };
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let _ = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const _,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        let _ = AssignProcessToJobObject(job, child_handle);
        job.0 as isize
    }
}

#[async_trait]
impl BuildEnvironment for WindowsWslEnvironment {
    fn translator(&self) -> &dyn PathTranslator {
        &self.translator
    }

    fn is_wsl(&self) -> bool {
        true
    }

    async fn probe_capabilities(&self, cancel: CancellationToken) -> KyoResult<EnvCapabilities> {
        let script = r#"
kvm=0; [ -e /dev/kvm ] && kvm=1
kvmw=0; [ -r /dev/kvm ] && [ -w /dev/kvm ] && kvmw=1
xtool=0; command -v xtool >/dev/null 2>&1 && xtool=1
swift=0; command -v swift >/dev/null 2>&1 && swift=1
lsp=0; command -v sourcekit-lsp >/dev/null 2>&1 && lsp=1
bazel=0; (command -v bazel >/dev/null 2>&1 || command -v bazelisk >/dev/null 2>&1) && bazel=1
qemu=0; command -v qemu-system-x86_64 >/dev/null 2>&1 && qemu=1
theos=0; { [ -n "$THEOS" ] && [ -d "$THEOS" ]; } || [ -d "$HOME/theos" ] && theos=1
ip=$(hostname -I 2>/dev/null | awk '{print $1}')
printf "kvm=%s\nkvmw=%s\nxtool=%s\nswift=%s\nlsp=%s\nbazel=%s\nqemu=%s\ntheos=%s\nip=%s\n" \
  "$kvm" "$kvmw" "$xtool" "$swift" "$lsp" "$bazel" "$qemu" "$theos" "$ip"
"#;
        let spec = CommandSpec::new("sh").arg("-c").arg(script);
        let (code, stdout, _stderr) = self
            .run_capture(spec, Duration::from_secs(10), cancel)
            .await?;
        if code != 0 {
            return Err(KyoError::Wsl {
                code: "WSL_PROBE_FAILED",
                message: format!("WSL2 probe exited with code {code}"),
                remediation: Some(format!(
                    "Verify distro '{}' exists (`wsl -l -v`).",
                    self.distro_name
                )),
            });
        }

        let mut caps = EnvCapabilities {
            os_label: format!("windows-wsl2:{}", self.distro_name),
            has_zsign: which::which("zsign.exe").is_ok() || which::which("zsign").is_ok(),
            ..EnvCapabilities::default()
        };
        for line in stdout.lines() {
            if let Some((k, v)) = line.split_once('=') {
                let on = v.trim() == "1";
                match k {
                    "kvm" => caps.has_kvm = on,
                    "kvmw" => caps.kvm_writable = on,
                    "xtool" => caps.has_xtool = on,
                    "swift" => caps.has_swift = on,
                    "lsp" => caps.has_sourcekit_lsp = on,
                    "bazel" => caps.has_bazel = on,
                    "qemu" => caps.has_qemu = on,
                    "theos" => caps.has_theos = on,
                    "ip" if !v.trim().is_empty() => caps.wsl_ip = Some(v.trim().to_owned()),
                    _ => {}
                }
            }
        }
        Ok(caps)
    }

    async fn run_capture(
        &self,
        spec: CommandSpec,
        timeout: Duration,
        cancel: CancellationToken,
    ) -> KyoResult<(i32, String, String)> {
        let mut cmd = self.build_wsl_command(&spec);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let output = tokio::select! {
            _ = cancel.cancelled() => return Err(KyoError::Cancelled),
            res = tokio::time::timeout(timeout, cmd.output()) => match res {
                Ok(Ok(out)) => out,
                Ok(Err(e)) => return Err(KyoError::Wsl {
                    code: "WSL_SPAWN_FAILED",
                    message: format!("{}: {e}", spec.redacted_display()),
                    remediation: Some("Verify WSL2 is installed (`wsl --status`).".to_owned()),
                }),
                Err(_) => return Err(KyoError::Wsl {
                    code: "WSL_TIMEOUT",
                    message: format!("WSL command timed out after {:?}", timeout),
                    remediation: None,
                }),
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
        let pgid_file = format!("/tmp/kyoide-pgid-{}.pid", uuid::Uuid::new_v4());
        let mut cmd = self.build_wrapped_wsl_command(&spec, &pgid_file);
        cmd.stdin(if spec.stdin_piped {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

        let mut child = cmd.spawn().map_err(|e| KyoError::Wsl {
            code: "WSL_SPAWN_FAILED",
            message: format!("{}: {e}", spec.redacted_display()),
            remediation: Some("Verify WSL2 is installed and distro is imported.".to_owned()),
        })?;

        let raw_handle = child
            .raw_handle()
            .map(|h| HANDLE(h as *mut _))
            .unwrap_or(HANDLE(std::ptr::null_mut()));
        let job = create_kill_on_close_job(raw_handle);
        let supervisor = Arc::new(ProcessSupervisorHandle::with_wsl_guest(
            job,
            self.distro_name.clone(),
            pgid_file,
        ));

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

        let pgid_file = format!("/tmp/kyoide-pgid-{}.pid", uuid::Uuid::new_v4());
        let mut cmd = self.build_wrapped_wsl_command(&spec, &pgid_file);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd.spawn().map_err(|e| KyoError::Wsl {
            code: "WSL_SPAWN_FAILED",
            message: format!("{}: {e}", spec.redacted_display()),
            remediation: Some("Verify WSL2 is installed and distro is imported.".to_owned()),
        })?;

        let raw_handle = child
            .raw_handle()
            .map(|h| HANDLE(h as *mut _))
            .unwrap_or(HANDLE(std::ptr::null_mut()));
        let job = create_kill_on_close_job(raw_handle);
        let supervisor = Arc::new(ProcessSupervisorHandle::with_wsl_guest(
            job,
            self.distro_name.clone(),
            pgid_file,
        ));

        let stdin = child.stdin.take().ok_or_else(|| KyoError::Wsl {
            code: "WSL_NO_STDIN",
            message: "child stdin pipe missing".to_owned(),
            remediation: None,
        })?;
        let stdout = child.stdout.take().ok_or_else(|| KyoError::Wsl {
            code: "WSL_NO_STDOUT",
            message: "child stdout pipe missing".to_owned(),
            remediation: None,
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

    async fn file_exists(&self, path: &EnvPath, cancel: CancellationToken) -> KyoResult<bool> {
        let spec = CommandSpec::new("test").arg("-e").arg(path.as_str());
        let (code, _, _) = self
            .run_capture(spec, Duration::from_secs(5), cancel)
            .await?;
        Ok(code == 0)
    }

    async fn env_home_dir(&self, cancel: CancellationToken) -> KyoResult<EnvPath> {
        let spec = CommandSpec::new("sh").arg("-c").arg("printf '%s' \"$HOME\"");
        let (code, stdout, _) = self
            .run_capture(spec, Duration::from_secs(5), cancel)
            .await?;
        if code != 0 || stdout.is_empty() {
            return Err(KyoError::Wsl {
                code: "WSL_NO_HOME",
                message: "Unable to resolve $HOME inside WSL2 distro".to_owned(),
                remediation: None,
            });
        }
        Ok(EnvPath(stdout))
    }
}
