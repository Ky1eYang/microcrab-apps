//! Axum application assembly. The manager owns live Sessions; sockets only own
//! subscriptions. No request-body/authorization-URI tracing layer is installed.
pub(crate) mod aot_cache;
pub mod auth;
pub mod config;
mod deployment;
pub mod host;
mod instance;
#[cfg(feature = "storage-sqlite")]
pub use instance::{DeploymentProfile, ManagedLaunchConfig, ManagedRuntime};
pub use instance::{ManagedPaths, prepare_instance, prepare_instance_paths};
pub mod manager;
mod noop;
pub(crate) mod project;
#[allow(clippy::result_large_err)]
// Axum Response (128 B) is the standard handler rejection boundary.
pub(crate) mod route;
pub mod stdio_daemon;
pub mod storage;
pub(crate) mod wal;
pub(crate) mod wire_error;

use axum::Router;
use std::sync::Arc;

pub struct Application {
    pub auth: auth::Auth,
    pub manager: Arc<manager::Manager>,
}
#[cfg(feature = "storage-sqlite")]
pub async fn managed_application(
    config: ManagedLaunchConfig,
) -> Result<(Router, Arc<ManagedRuntime>), Box<dyn std::error::Error>> {
    let runtime = ManagedRuntime::start(config).await?;
    let router = route::setup::managed_router(runtime.clone());
    Ok((router, runtime))
}

pub async fn application(
    config: config::Config,
) -> Result<(Router, Arc<Application>), Box<dyn std::error::Error>> {
    assemble_application(ServerStartup::acquire(config)?, None, None).await
}

/// Assemble for an already-bound listener. The development issuer uses this
/// trusted address rather than request headers or an unresolved configured port.
pub async fn application_at(
    config: config::Config,
    address: std::net::SocketAddr,
) -> Result<(Router, Arc<Application>), Box<dyn std::error::Error>> {
    ServerStartup::acquire(config)?
        .application_at(address)
        .await
}

/// Assemble an application with a caller-owned backend shared by all sessions.
/// The embedding application owns backend namespace and private-path policy.
pub async fn application_with_host(
    config: config::Config,
    host: Arc<dyn microcrab_host_api::Host>,
) -> Result<(Router, Arc<Application>), Box<dyn std::error::Error>> {
    assemble_application(ServerStartup::acquire(config)?, Some(host), None).await
}

/// Hold one declarative data-root lease from before logging through Manager
/// handoff. The configuration cannot be swapped while the lease is held.
pub struct ServerStartup {
    config: config::Config,
    deployment: deployment::DeploymentGuard,
}

impl ServerStartup {
    pub fn acquire(config: config::Config) -> Result<Self, Box<dyn std::error::Error>> {
        config.validate_frame_bytes()?;
        let deployment = deployment::DeploymentGuard::acquire_ownership(&config.data_dir)?;
        Ok(Self { config, deployment })
    }

    pub fn config(&self) -> &config::Config {
        &self.config
    }

    pub async fn application_at(
        self,
        address: std::net::SocketAddr,
    ) -> Result<(Router, Arc<Application>), Box<dyn std::error::Error>> {
        assemble_application(self, None, Some(address)).await
    }
}

async fn assemble_application(
    startup: ServerStartup,
    host: Option<Arc<dyn microcrab_host_api::Host>>,
    address: Option<std::net::SocketAddr>,
) -> Result<(Router, Arc<Application>), Box<dyn std::error::Error>> {
    let ServerStartup { config, deployment } = startup;
    deployment.pin_namespace(&config.data_dir, &config.startup_dir)?;
    #[cfg(not(test))]
    match aot_cache::FsAotCacheStore::open(&config.data_dir, aot_cache::DEFAULT_MAX_CACHE_BYTES) {
        Ok(store) => {
            microcrab_session::runtime::wasm::install_aot_cache(Arc::new(store));
        }
        Err(error) => {
            tracing::warn!(%error, "continuing without persistent Wasmtime AOT cache");
        }
    }
    let authentication = auth::Auth::for_listener(config.auth.clone(), address).await?;
    authentication.load_browser_sessions(&config.data_dir)?;
    let manager = manager::Manager::for_application(config.clone(), host, deployment).await?;
    #[cfg(not(test))]
    manager.start_model_metadata();
    let state = Arc::new(Application {
        auth: authentication.clone(),
        manager,
    });
    let router = route::router(state.clone(), &config.frontend_dir);
    Ok((router, state))
}
