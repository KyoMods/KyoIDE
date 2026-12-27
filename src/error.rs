use thiserror::Error;

pub type KyoResult<T> = Result<T, KyoError>;

#[derive(Debug, Error)]
pub enum KyoError {
    #[error("[{code}] Platform error: {message}")]
    Platform { code: &'static str, message: String },

    #[error("[{code}] WSL2 error: {message}")]
    Wsl {
        code: &'static str,
        message: String,
        remediation: Option<String>,
    },

    #[error("[{code}] Build failed: {message}")]
    Build {
        code: &'static str,
        message: String,
        exit_code: Option<i32>,
    },

    #[error("[{code}] Signing failed (zsign): {message}")]
    Signing { code: &'static str, message: String },

    #[error("[{code}] Device error ({udid:?}): {message}")]
    Device {
        code: &'static str,
        udid: Option<String>,
        message: String,
    },

    #[error("[{code}] VM error: {message}")]
    Vm { code: &'static str, message: String },

    #[error("[{code}] LSP error: {message}")]
    Lsp { code: &'static str, message: String },

    #[error("[{code}] Secret store error: {message}")]
    Secret { code: &'static str, message: String },

    #[error("[{code}] Config error: {message}")]
    Config { code: &'static str, message: String },

    #[error("[{code}] Path traversal or unsafe archive entry rejected: {path}")]
    UnsafePath { code: &'static str, path: String },

    #[error("Operation cancelled")]
    Cancelled,

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

impl KyoError {
    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled)
    }

    /// Actionable remediation hint for toasts and error dialogs.
    pub fn remediation_hint(&self) -> Option<&str> {
        match self {
            Self::Wsl { remediation, .. } => remediation.as_deref(),
            Self::Device {
                code: "DEV_USBMUX_UNAVAILABLE",
                ..
            } => Some(
                "Linux: sudo systemctl start usbmuxd. Windows: install Apple Devices / iTunes (Apple Mobile Device Service).",
            ),
            Self::Device {
                code: "DEV_DDI_MISSING",
                ..
            } => Some(
                "Enable Developer Mode on iPhone (Settings -> Privacy & Security -> Developer Mode).",
            ),
            Self::Vm {
                code: "VM_NO_KVM", ..
            } => Some(
                "Linux: verify /dev/kvm permissions and kvm group. Windows 11: set nestedVirtualization=true in .wslconfig and run `wsl --shutdown`.",
            ),
            _ => None,
        }
    }
}
