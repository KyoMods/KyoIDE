use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Path on the host OS (Linux `/` or Windows `C:\...`).
/// Used by FileTree, Editor, zsign, idevice, and Keyring.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct HostPath(pub PathBuf);

impl HostPath {
    pub fn as_path(&self) -> &Path {
        &self.0
    }

    pub fn join(&self, rel: impl AsRef<Path>) -> Self {
        Self(self.0.join(rel))
    }

    pub fn to_lossy_string(&self) -> String {
        self.0.to_string_lossy().into_owned()
    }
}

impl From<PathBuf> for HostPath {
    fn from(value: PathBuf) -> Self {
        Self(value)
    }
}

/// POSIX path inside BuildEnvironment (matches HostPath on Linux, WSL2 path on Windows).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EnvPath(pub String);

impl EnvPath {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// POSIX path inside the guest macOS 27 VM (Anathema).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct VmPath(pub String);

impl VmPath {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DeviceId(pub String);

impl DeviceId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CertId(pub Uuid);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ProfileId(pub Uuid);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TaskId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum BuildProfile {
    #[default]
    Xtool,
    Theos,
    AnathemaVm,
    Bazel,
}

impl BuildProfile {
    pub const ALL: [BuildProfile; 4] = [
        BuildProfile::Xtool,
        BuildProfile::Theos,
        BuildProfile::AnathemaVm,
        BuildProfile::Bazel,
    ];

    pub fn label(self) -> &'static str {
        match self {
            BuildProfile::Xtool => "xtool (Swift)",
            BuildProfile::Theos => "Theos (Tweak)",
            BuildProfile::AnathemaVm => "Anathema VM (Xcode)",
            BuildProfile::Bazel => "Bazel",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum BuildConfiguration {
    #[default]
    Debug,
    Release,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum ProjectKind {
    Xtool,
    Theos,
    Xcode,
    Bazel,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LogStreamKind {
    BuildStdout,
    BuildStderr,
    Syslog,
    VmSerial,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum LogLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
    Fault,
}

impl LogLevel {
    pub fn short_label(self) -> &'static str {
        match self {
            LogLevel::Trace => "TRC",
            LogLevel::Debug => "DBG",
            LogLevel::Info => "INF",
            LogLevel::Warn => "WRN",
            LogLevel::Error => "ERR",
            LogLevel::Fault => "FLT",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogEntry {
    pub seq: u64,
    pub timestamp_ms: i64,
    pub stream: LogStreamKind,
    pub level: LogLevel,
    pub process: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildPhase {
    Idle,
    CheckingEnvironment,
    EnsuringVm,
    SyncingProjectToVm,
    Compiling { profile: BuildProfile },
    Signing { tool: &'static str },
    InjectingTweak { dylib: HostPath },
    Deploying { device_name: String },
    Launching { bundle_id: String },
    Succeeded { elapsed_ms: u64 },
    Failed { message: String },
    Cancelled,
}

impl BuildPhase {
    pub fn label(&self) -> String {
        match self {
            Self::Idle => "Idle".to_owned(),
            Self::CheckingEnvironment => "Checking env...".to_owned(),
            Self::EnsuringVm => "Starting VM...".to_owned(),
            Self::SyncingProjectToVm => "Syncing to VM...".to_owned(),
            Self::Compiling { profile } => format!("Building ({})", profile.label()),
            Self::Signing { tool } => format!("Signing ({tool})"),
            Self::InjectingTweak { .. } => "Injecting tweak...".to_owned(),
            Self::Deploying { device_name } => format!("Deploying to {device_name}"),
            Self::Launching { bundle_id } => format!("Launching {bundle_id}"),
            Self::Succeeded { elapsed_ms } => format!("Succeeded ({elapsed_ms} ms)"),
            Self::Failed { message } => format!("Failed: {message}"),
            Self::Cancelled => "Cancelled".to_owned(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Success,
    Warning,
    Error,
}

#[derive(Debug, Clone)]
pub struct ToastMessage {
    pub id: u64,
    pub kind: ToastKind,
    pub title: String,
    pub detail: Option<String>,
}
