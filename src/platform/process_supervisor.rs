use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::error::KyoResult;

/// Optional metadata used on Windows to terminate the guest Linux process group
/// inside WSL2 before closing the host Win32 Job Object.
#[derive(Debug, Clone)]
pub struct WslGuestTarget {
    pub distro_name: String,
    pub pgid_file: String,
}

/// Returns a safe POSIX script snippet executed via `sh -c <script> _ <pgid_file> <signal>`
/// that reads the recorded guest PGID, signals the process group, and optionally
/// removes the pid file on `KILL`.
pub fn wsl_guest_kill_script(remove_pid_file: bool) -> &'static str {
    if remove_pid_file {
        r#"P="$1"; S="$2"; if [ -f "$P" ]; then G=$(tr -d '[:space:]' < "$P"); case "$G" in ''|*[!0-9]*) ;; *) kill "-$S" "-$G" 2>/dev/null || true ;; esac; rm -f "$P"; fi"#
    } else {
        r#"P="$1"; S="$2"; if [ -f "$P" ]; then G=$(tr -d '[:space:]' < "$P"); case "$G" in ''|*[!0-9]*) ;; *) kill "-$S" "-$G" 2>/dev/null || true ;; esac; fi"#
    }
}

/// Cross-platform handle responsible for terminating an entire spawned process tree.
/// - Unix/Linux: `setsid()` on spawn + `killpg(pgid, SIGTERM)` -> wait -> `SIGKILL`.
/// - Windows: WSL2 guest PGID `TERM` -> wait -> `KILL` (if attached) + Win32 Job Object
///   (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`).
pub struct ProcessSupervisorHandle {
    #[cfg(unix)]
    pgid: i32,
    #[cfg(windows)]
    job_handle: isize,
    #[cfg(windows)]
    wsl_target: Option<WslGuestTarget>,
    killed: AtomicBool,
}

impl ProcessSupervisorHandle {
    #[cfg(unix)]
    pub fn from_unix_pgid(pgid: i32) -> Self {
        Self {
            pgid,
            killed: AtomicBool::new(false),
        }
    }

    #[cfg(windows)]
    pub fn from_windows_job(job_handle: isize) -> Self {
        Self {
            job_handle,
            wsl_target: None,
            killed: AtomicBool::new(false),
        }
    }

    #[cfg(windows)]
    pub fn with_wsl_guest(job_handle: isize, distro_name: String, pgid_file: String) -> Self {
        Self {
            job_handle,
            wsl_target: Some(WslGuestTarget {
                distro_name,
                pgid_file,
            }),
            killed: AtomicBool::new(false),
        }
    }

    pub async fn terminate_tree(&self, grace: Duration) -> KyoResult<()> {
        if self.killed.swap(true, Ordering::SeqCst) {
            return Ok(());
        }

        #[cfg(unix)]
        {
            use nix::sys::signal::{Signal, killpg};
            use nix::unistd::Pid;

            if self.pgid > 0 {
                let pgid = Pid::from_raw(self.pgid);
                let _ = killpg(pgid, Signal::SIGTERM);
                tokio::time::sleep(grace).await;
                let _ = killpg(pgid, Signal::SIGKILL);
            }
            Ok(())
        }

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            use windows::Win32::Foundation::HANDLE;
            use windows::Win32::System::JobObjects::TerminateJobObject;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;

            if let Some(ref wsl) = self.wsl_target {
                let _ = tokio::process::Command::new("wsl.exe")
                    .creation_flags(CREATE_NO_WINDOW)
                    .args([
                        "-d",
                        &wsl.distro_name,
                        "--",
                        "sh",
                        "-c",
                        wsl_guest_kill_script(false),
                        "_",
                        &wsl.pgid_file,
                        "TERM",
                    ])
                    .status()
                    .await;
                tokio::time::sleep(grace).await;
                let _ = tokio::process::Command::new("wsl.exe")
                    .creation_flags(CREATE_NO_WINDOW)
                    .args([
                        "-d",
                        &wsl.distro_name,
                        "--",
                        "sh",
                        "-c",
                        wsl_guest_kill_script(true),
                        "_",
                        &wsl.pgid_file,
                        "KILL",
                    ])
                    .status()
                    .await;
            }
            if self.job_handle != 0 {
                unsafe {
                    let _ = TerminateJobObject(HANDLE(self.job_handle as *mut _), 1);
                }
            }
            Ok(())
        }
    }
}

#[cfg(windows)]
impl Drop for ProcessSupervisorHandle {
    fn drop(&mut self) {
        use windows::Win32::Foundation::{CloseHandle, HANDLE};
        if self.job_handle != 0 {
            unsafe {
                let _ = CloseHandle(HANDLE(self.job_handle as *mut _));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guest_kill_script_validates_numeric_pgid_and_handles_cleanup() {
        let term = wsl_guest_kill_script(false);
        let kill = wsl_guest_kill_script(true);
        assert!(term.contains("kill \"-$S\" \"-$G\""));
        assert!(!term.contains("rm -f"));
        assert!(kill.contains("rm -f \"$P\""));
        assert!(kill.contains("''|*[!0-9]*"));
    }
}
