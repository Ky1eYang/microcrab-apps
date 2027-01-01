//! Managed instance storage, first-visit setup, resource readiness, and administration runtime.
use crate::config::ConfigError;
use std::path::Path;

#[cfg(all(test, feature = "storage-sqlite"))]
mod agent_tests;
#[cfg(feature = "storage-sqlite")]
pub(crate) mod agents;
#[cfg(all(test, feature = "storage-sqlite"))]
mod console_tests;
#[cfg(all(test, feature = "storage-sqlite"))]
mod ops_tests;
#[cfg(all(test, feature = "storage-sqlite"))]
mod outage_tests;
#[cfg(all(test, feature = "storage-sqlite"))]
mod provider_tests;
#[cfg(feature = "storage-sqlite")]
pub(crate) mod resources;
#[cfg(feature = "storage-sqlite")]
pub(crate) mod runtime;
#[cfg(feature = "storage-sqlite")]
pub(crate) mod secrets;
#[cfg(all(test, feature = "storage-sqlite"))]
mod setup_tests;
#[cfg(feature = "storage-sqlite")]
pub(crate) mod store;
#[cfg(all(test, feature = "storage-sqlite"))]
mod test_support;

#[cfg(feature = "storage-sqlite")]
pub use resources::DeploymentProfile;
#[cfg(feature = "storage-sqlite")]
pub use runtime::ManagedLaunchConfig;
#[cfg(feature = "storage-sqlite")]
pub use runtime::ManagedRuntime;

#[cfg(feature = "storage-sqlite")]
pub use store::ManagedPaths;

#[cfg(not(feature = "storage-sqlite"))]
#[derive(Debug, Clone)]
pub struct ManagedPaths {
    pub work_dir: std::path::PathBuf,
    pub data_dir: Option<std::path::PathBuf>,
    pub frontend_dir: Option<std::path::PathBuf>,
}

/// Non-listening preparation. Never read a provider, open a business adapter or
/// write a Host namespace marker. Callers cannot use the result as a login grant.
pub fn prepare_instance(work_dir: Option<&Path>) -> Result<&'static str, ConfigError> {
    prepare_instance_paths(&ManagedPaths {
        work_dir: work_dir.unwrap_or(Path::new(".")).to_path_buf(),
        data_dir: None,
        frontend_dir: None,
    })
}

/// Non-listening preparation with optional split `data_dir` / `frontend_dir` overrides
/// (e.g. `/data/.microcrab` and `/opt/microcrab/public` inside containers).
pub fn prepare_instance_paths(paths: &ManagedPaths) -> Result<&'static str, ConfigError> {
    #[cfg(feature = "storage-sqlite")]
    {
        store::prepare(paths)
    }
    #[cfg(not(feature = "storage-sqlite"))]
    {
        let _ = paths;
        Err(ConfigError::new("instance", "storage_sqlite_required"))
    }
}
