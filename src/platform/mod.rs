pub mod environment;
pub mod path_translator;
pub mod process_supervisor;
#[cfg(unix)]
pub mod unix_env;
#[cfg(windows)]
pub mod windows_wsl_env;
pub mod wsl_bootstrap;

use std::sync::Arc;

use crate::platform::environment::BuildEnvironment;

/// Constructs the default `BuildEnvironment` for the current host OS.
pub fn default_build_environment(wsl_distro_name: &str) -> Arc<dyn BuildEnvironment> {
    #[cfg(unix)]
    {
        let _ = wsl_distro_name;
        Arc::new(unix_env::HostUnixEnvironment::new())
    }
    #[cfg(windows)]
    {
        Arc::new(windows_wsl_env::WindowsWslEnvironment::new(wsl_distro_name))
    }
}
