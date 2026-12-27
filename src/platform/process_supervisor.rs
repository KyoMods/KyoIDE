use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::error::KyoResult;

/// Cross-platform handle responsible for terminating an entire spawned process tree.
/// - Unix/Linux: `setsid()` on spawn + `killpg(pgid, SIGTERM)` -> wait -> `SIGKILL`.
/// - Windows: Win32 Job Object (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) + optional WSL guest PGID kill.
pub struct ProcessSupervisorHandle {
    #[cfg(unix)]
    pgid: i32,
    #[cfg(windows)]
    job_handle: isize,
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
            let _ = grace;
            use windows::Win32::Foundation::HANDLE;
            use windows::Win32::System::JobObjects::TerminateJobObject;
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
