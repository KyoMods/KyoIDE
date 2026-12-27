use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use crate::error::KyoResult;
use crate::platform::path_translator::PathTranslator;
use crate::platform::process_supervisor::ProcessSupervisorHandle;
use crate::types::EnvPath;

#[derive(Debug, Clone)]
pub struct CommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: Option<EnvPath>,
    pub env: BTreeMap<String, String>,
    pub env_remove: Vec<String>,
    pub stdin_piped: bool,
    /// Indices into `args` whose values must be redacted as `"***"` in logs.
    pub secret_arg_indices: Vec<usize>,
}

impl CommandSpec {
    pub fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            cwd: None,
            env: BTreeMap::new(),
            env_remove: Vec::new(),
            stdin_piped: false,
            secret_arg_indices: Vec::new(),
        }
    }

    pub fn arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    pub fn redacted_display(&self) -> String {
        let mut parts = Vec::with_capacity(self.args.len() + 1);
        parts.push(self.program.clone());
        for (idx, arg) in self.args.iter().enumerate() {
            if self.secret_arg_indices.contains(&idx) {
                parts.push("***".to_owned());
            } else if arg.contains(' ') || arg.contains('\t') {
                parts.push(format!("\"{arg}\""));
            } else {
                parts.push(arg.clone());
            }
        }
        parts.join(" ")
    }
}

#[derive(Debug, Clone)]
pub enum OutputLine {
    Stdout(String),
    Stderr(String),
}

#[derive(Debug, Clone)]
pub struct ExitSummary {
    pub exit_code: Option<i32>,
    pub duration: Duration,
    pub was_cancelled: bool,
}

#[derive(Debug, Clone, Default)]
pub struct EnvCapabilities {
    pub os_label: String,
    pub has_kvm: bool,
    pub kvm_writable: bool,
    pub has_zsign: bool,
    pub has_xtool: bool,
    pub has_theos: bool,
    pub has_swift: bool,
    pub has_sourcekit_lsp: bool,
    pub has_bazel: bool,
    pub has_qemu: bool,
    pub wsl_ip: Option<String>,
}

pub struct SpawnedProcess {
    pub output_rx: tokio::sync::mpsc::Receiver<OutputLine>,
    pub wait_handle: tokio::task::JoinHandle<KyoResult<ExitSummary>>,
    pub stdin: Option<tokio::process::ChildStdin>,
    pub supervisor: Arc<ProcessSupervisorHandle>,
}

/// Unbuffered byte-stream child process used for binary/framed protocols such as
/// JSON-RPC `Content-Length` (`sourcekit-lsp`).
pub struct RawProcess {
    pub stdin: tokio::process::ChildStdin,
    pub stdout: tokio::process::ChildStdout,
    pub stderr_rx: tokio::sync::mpsc::Receiver<String>,
    pub wait_handle: tokio::task::JoinHandle<KyoResult<ExitSummary>>,
    pub supervisor: Arc<ProcessSupervisorHandle>,
}

#[async_trait]
pub trait BuildEnvironment: Send + Sync {
    fn translator(&self) -> &dyn PathTranslator;
    fn is_wsl(&self) -> bool;

    async fn probe_capabilities(&self, cancel: CancellationToken) -> KyoResult<EnvCapabilities>;

    async fn run_capture(
        &self,
        spec: CommandSpec,
        timeout: Duration,
        cancel: CancellationToken,
    ) -> KyoResult<(i32, String, String)>;

    async fn spawn_streaming(
        &self,
        spec: CommandSpec,
        cancel: CancellationToken,
    ) -> KyoResult<SpawnedProcess>;

    /// Spawns a child process preserving exact raw stdout bytes (no line splitting).
    async fn spawn_raw(
        &self,
        spec: CommandSpec,
        cancel: CancellationToken,
    ) -> KyoResult<RawProcess>;

    async fn file_exists(&self, path: &EnvPath, cancel: CancellationToken) -> KyoResult<bool>;

    async fn env_home_dir(&self, cancel: CancellationToken) -> KyoResult<EnvPath>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_secret_arguments() {
        let mut spec = CommandSpec::new("zsign")
            .arg("-k")
            .arg("/tmp/cert.p12")
            .arg("-p")
            .arg("super-secret-password")
            .arg("-o")
            .arg("/tmp/out.ipa");
        spec.secret_arg_indices.push(3);

        let display = spec.redacted_display();
        assert!(!display.contains("super-secret-password"));
        assert!(display.contains("-p ***"));
    }
}
