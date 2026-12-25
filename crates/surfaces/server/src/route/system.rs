//! System and discovery HTTP route descriptors.
//!
//! Provides feature capability discovery, caller identity reflection, and
//! model catalog listing.
use super::endpoint::Endpoint;
use crate::manager::commands;

/// System and server capability HTTP endpoints.
pub(crate) const ENDPOINTS: &[Endpoint] = &[
    // Query server capabilities, limits, and runtime feature flags.
    Endpoint::get("/api/v1/capabilities", commands::SERVER_CAPABILITIES),
    // Query current authenticated identity and principal subject.
    Endpoint::get("/api/v1/identity", commands::IDENTITY_CURRENT),
    // Query configured model providers and models.
    Endpoint::get("/api/v1/models", commands::MODEL_LIST),
    Endpoint::get("/api/v1/models/metadata", commands::MODEL_METADATA_GET),
    Endpoint::post(
        "/api/v1/models/metadata/refresh",
        commands::MODEL_METADATA_REFRESH,
    ),
    Endpoint::get(
        "/api/v1/host/ssh/config-hosts",
        commands::HOST_SSH_CONFIG_HOSTS,
    ),
    Endpoint::post("/api/v1/host/ssh/keygen", commands::HOST_SSH_KEYGEN),
    Endpoint::delete(
        "/api/v1/host/ssh/known-hosts",
        commands::HOST_SSH_KNOWN_HOSTS_REMOVE,
    ),
    Endpoint::post(
        "/api/v1/host/ssh/vault/profiles",
        commands::HOST_SSH_VAULT_SAVE_PROFILE,
    ),
    Endpoint::delete(
        "/api/v1/host/ssh/vault/profiles",
        commands::HOST_SSH_VAULT_DELETE_PROFILE,
    ),
    Endpoint::delete(
        "/api/v1/host/ssh/vault/keys",
        commands::HOST_SSH_VAULT_DELETE_KEY,
    ),
];
