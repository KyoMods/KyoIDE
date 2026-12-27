use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use crate::error::KyoResult;
use crate::platform::environment::BuildEnvironment;
use crate::types::{BuildConfiguration, BuildPhase, BuildProfile, HostPath, LogEntry, ProjectKind};
use crate::vm::controller::VmController;

#[derive(Debug, Clone)]
pub struct ProjectManifest {
    pub root: HostPath,
    pub name: String,
    pub kind: ProjectKind,
    pub default_profile: BuildProfile,
    pub bundle_id: Option<String>,
    pub targets: Vec<String>,
    pub entry_file: Option<HostPath>,
    pub has_storyboard_or_xib: bool,
}

#[derive(Debug, Clone)]
pub enum TheosDeployMode {
    JailbrokenDeb {
        use_rootless_scheme: bool,
        respring_command: Option<String>,
    },
    JailedSideloadInject {
        target_ipa: HostPath,
        weak_load: bool,
        dylib_name_override: Option<String>,
    },
}

#[derive(Debug, Clone)]
pub struct BuildRequest {
    pub manifest: ProjectManifest,
    pub profile: BuildProfile,
    pub configuration: BuildConfiguration,
    pub target: Option<String>,
    pub output_dir: HostPath,
    pub theos_mode: Option<TheosDeployMode>,
    pub bazel_remote_in_vm: bool,
    pub extra_args: Vec<String>,
}

#[derive(Debug, Clone)]
pub enum BuildArtifact {
    Ipa { path: HostPath, bundle_id: Option<String> },
    AppBundle { path: HostPath, bundle_id: Option<String> },
    Deb { path: HostPath, package_id: Option<String> },
    Dylib { path: HostPath, inject_plan: TheosDeployMode },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagnosticSeverity {
    Error,
    Warning,
    Note,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCompilerDiagnostic {
    pub path: Option<HostPath>,
    pub line: Option<u32>,
    pub column: Option<u32>,
    pub severity: DiagnosticSeverity,
    pub message: String,
    pub raw: String,
}

pub struct BuildContext<'a> {
    pub env: &'a dyn BuildEnvironment,
    pub vm: &'a dyn VmController,
    pub log_tx: flume::Sender<LogEntry>,
    pub diag_tx: flume::Sender<ParsedCompilerDiagnostic>,
    pub phase_tx: flume::Sender<BuildPhase>,
    pub cancel: CancellationToken,
}

#[async_trait]
pub trait BuildBackend: Send + Sync {
    fn profile(&self) -> BuildProfile;
    fn display_name(&self) -> &'static str;
    async fn check_ready(&self, ctx: &BuildContext<'_>, req: &BuildRequest) -> KyoResult<()>;
    async fn build(&self, ctx: &BuildContext<'_>, req: &BuildRequest) -> KyoResult<BuildArtifact>;
    async fn clean(&self, ctx: &BuildContext<'_>, req: &BuildRequest) -> KyoResult<()>;
}
