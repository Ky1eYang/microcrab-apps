//! Startup-only local backend assembly. Projects retain access metadata while
//! every session shares this execution namespace and its concurrency controls.
use crate::config::Config;
use microcrab_host_api::Host;
use microcrab_host_local::{LocalHost, ResourceLimits};
use microcrab_session::Error;
use std::sync::Arc;

/// Assemble the server's local Host after configuration paths are resolved.
/// Filesystem access relies on OS ACLs and universal path/symlink checks;
/// filesystem-only assembly preserves the server's process-disabled policy
/// without probing interpreters.
pub fn startup_local_host(config: &Config) -> Result<Arc<dyn Host>, Error> {
    let host = LocalHost::new_filesystem(&config.startup_dir, ResourceLimits::default())
        .map_err(|_| Error::config("startup Host unavailable"))?;
    Ok(Arc::new(host))
}
