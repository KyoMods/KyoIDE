#[cfg(all(unix, feature = "czsign"))]
pub mod czsign_engine;
pub mod engine;
pub mod ipa_archive;
pub mod plist_patcher;
pub mod provisioning;
pub mod zsign_engine;

use std::sync::Arc;
use crate::config::models::SigningBackend;
use crate::types::HostPath;

/// Returns `true` when the in-process C++17 `CZsign` bridge is compiled into this binary.
pub const fn is_czsign_compiled() -> bool {
    cfg!(all(unix, feature = "czsign"))
}

/// Constructs the configured signing backend (`CZsign` in-process or `zsign` CLI).
pub fn default_signing_engine(
    backend: SigningBackend,
    zsign_path: Option<HostPath>,
) -> Arc<dyn engine::SigningEngine> {
    match backend {
        SigningBackend::Czsign => {
            #[cfg(all(unix, feature = "czsign"))]
            {
                Arc::new(czsign_engine::CzsignEngine::new(zsign_path))
            }
            #[cfg(not(all(unix, feature = "czsign")))]
            {
                Arc::new(zsign_engine::ZsignEngine::new(zsign_path))
            }
        }
        SigningBackend::Zsign => Arc::new(zsign_engine::ZsignEngine::new(zsign_path)),
    }
}
