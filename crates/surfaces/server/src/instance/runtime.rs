//! Managed instance runtime coordinator decoupling `/api/v1/setup` and
//! pre-activation authentication from the business `Manager`.
use super::{
    resources::{DeploymentProfile, ReadinessReport, inspect_readiness},
    secrets::SecretKeyring,
    store::{
        InstanceSettingsRecord, InstanceStore, ManagedPaths, SetupDraftRecord, SharedProviderRecord,
    },
};
#[cfg(test)]
use crate::auth::AuthError;
use crate::{
    Application,
    auth::{self, Auth, AuthConfig, LocalAuthConfig, groups::OidcPolicyCandidate},
    config::{self, Config, ConfigError, PostgresConfig, Provider, Storage},
    manager::Manager,
    route,
};
use axum::Router;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
#[cfg(test)]
use std::sync::Mutex;
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, RwLock},
    time::{Instant, SystemTime, UNIX_EPOCH},
};
use zeroize::Zeroizing;

pub(crate) const JWT_SECRET_REF: &str = "instance:jwt_secret";
pub(crate) const OIDC_CLIENT_SECRET_REF: &str = "instance:oidc_client_secret";
pub(crate) const SETUP_PG_SECRET_REF: &str = "setup:postgres_url";
pub(crate) const SETUP_PROVIDER_SECRET_REF: &str = "setup:default_provider_api_key";

#[derive(Clone)]
pub struct ManagedLaunchConfig {
    pub paths: ManagedPaths,
    pub listen: String,
    pub public_origin: Option<String>,
    pub profile: DeploymentProfile,
    pub agent_sources: Vec<config::Agent>,
    pub host_override: Option<Arc<dyn microcrab_host_api::Host>>,
}

impl Default for ManagedLaunchConfig {
    fn default() -> Self {
        Self {
            paths: ManagedPaths {
                work_dir: PathBuf::from("."),
                data_dir: None,
                frontend_dir: None,
            },
            listen: "127.0.0.1:4096".into(),
            public_origin: None,
            profile: DeploymentProfile::default(),
            agent_sources: Vec::new(),
            host_override: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct StoredOidcConfig {
    pub issuer: String,
    pub client_id: String,
    #[serde(default)]
    pub token_endpoint_auth_method: auth::TokenAuthMethod,
    #[serde(default = "default_scopes")]
    pub scopes: Vec<String>,
    #[serde(default)]
    pub authorization_endpoint: Option<String>,
    #[serde(default)]
    pub token_endpoint: Option<String>,
    #[serde(default)]
    pub jwks_uri: Option<String>,
    #[serde(default)]
    pub allow_http_loopback: bool,
    pub claim_name: String,
    pub admin_groups: Vec<String>,
}

fn default_scopes() -> Vec<String> {
    vec!["openid".into(), "profile".into(), "email".into()]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "backend", rename_all = "snake_case")]
pub(crate) enum StorageTargetSpec {
    Sqlite {
        db_path: String,
    },
    File {
        root: String,
    },
    Postgres {
        schema: String,
        max_conns: usize,
        #[serde(default)]
        require_tls: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ProviderDraftSpec {
    pub provider_id: String,
    pub protocol: config::ProviderProtocol,
    #[serde(default)]
    pub auth: microcrab_generate_transport::AuthMode,
    pub endpoint: String,
    pub model: String,
    #[serde(default = "default_timeout")]
    pub timeout_ms: u64,
    #[serde(default)]
    pub max_request_bytes: Option<u64>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub google_function_response_media: bool,
}

fn default_timeout() -> u64 {
    60_000
}

pub(crate) struct DraftOidcPending {
    pub browser_token: String,
    pub draft_auth: Auth,
    pub config: StoredOidcConfig,
    pub client_secret: Option<Zeroizing<String>>,
    pub candidate: OidcPolicyCandidate,
}

#[derive(Default)]
struct SetupRateLimiter {
    window_start: Option<Instant>,
    count: u32,
}

impl SetupRateLimiter {
    fn check(&mut self, max_per_minute: u32) -> bool {
        let now = Instant::now();
        match self.window_start {
            Some(start) if now.duration_since(start).as_secs() < 60 => {
                if self.count >= max_per_minute {
                    return false;
                }
                self.count += 1;
                true
            }
            _ => {
                self.window_start = Some(now);
                self.count = 1;
                true
            }
        }
    }
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CrashPoint {
    BeforeExternalBind,
    AfterExternalBindBeforeReady,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum BusinessAvailability {
    #[default]
    NotReady,
    Ready,
    Degraded {
        code: String,
        message: String,
        retryable: bool,
        since_ms: i64,
    },
}

#[derive(Default)]
pub(crate) struct LiveState {
    pub auth: Option<Auth>,
    pub application: Option<Arc<Application>>,
    pub business_router: Option<Router>,
    pub business_state: BusinessAvailability,
    pub restart_required: bool,
    pub draft_oidc: Option<DraftOidcPending>,
    rate_limiter: SetupRateLimiter,
}

pub struct ManagedRuntime {
    pub(crate) store: Arc<InstanceStore>,
    pub(crate) keys: Arc<SecretKeyring>,
    pub(crate) launch: ManagedLaunchConfig,
    pub(crate) server_origin: String,
    pub(crate) setup_gate: tokio::sync::Mutex<()>,
    pub(crate) live: RwLock<LiveState>,
    pub(crate) live_providers: Arc<RwLock<Option<Arc<config::provider::ResolvedCatalog>>>>,
    pub(crate) live_agents: Arc<RwLock<Vec<config::Agent>>>,
    pub(crate) live_limit_ceilings: Arc<RwLock<microcrab_session::Limits>>,
    #[cfg(test)]
    pub(crate) crash_hook: Mutex<Option<CrashPoint>>,
}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

pub(crate) fn canonical_server_origin(listen: &str, public_origin: Option<&str>) -> String {
    if let Some(origin) = public_origin
        && auth::is_valid_http_origin(origin)
    {
        return origin.to_owned();
    }
    let addr: Result<std::net::SocketAddr, _> = listen.parse();
    match addr {
        Ok(sa) if sa.ip().is_unspecified() => format!("http://127.0.0.1:{}", sa.port()),
        Ok(sa) => format!("http://{sa}"),
        Err(_) => format!("http://{listen}"),
    }
}

pub(crate) fn default_storage_target_json(data_dir: &std::path::Path) -> String {
    let spec = StorageTargetSpec::Sqlite {
        db_path: data_dir
            .join("storage.sqlite")
            .to_string_lossy()
            .into_owned(),
    };
    serde_json::to_string(&spec).expect("StorageTargetSpec is always serializable")
}

pub(crate) fn hash_check_input(
    kind: &str,
    non_secret_json: &str,
    secret_bytes: Option<&[u8]>,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(kind.as_bytes());
    hasher.update(b"|");
    hasher.update(non_secret_json.as_bytes());
    hasher.update(b"|");
    if let Some(secret) = secret_bytes {
        hasher.update(secret);
    }
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub(crate) fn generate_jwt_secret() -> Result<Zeroizing<String>, ConfigError> {
    let mut raw = Zeroizing::new([0u8; 48]);
    getrandom::fill(&mut *raw).map_err(|_| ConfigError::new("setup", "entropy_unavailable"))?;
    use base64::Engine;
    Ok(Zeroizing::new(
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&*raw),
    ))
}

impl ManagedRuntime {
    pub async fn start(
        launch: ManagedLaunchConfig,
    ) -> Result<Arc<Self>, Box<dyn std::error::Error>> {
        let store = Arc::new(InstanceStore::open_or_create(&launch.paths)?);
        let keys = Arc::new(SecretKeyring::open_or_create(
            store.data_dir(),
            store.installation_id(),
        )?);
        let inst = store.current_installation()?;
        let persisted_origin = store
            .load_instance_settings()?
            .and_then(|s| s.public_origin);
        let server_origin = canonical_server_origin(
            &launch.listen,
            persisted_origin
                .as_deref()
                .or(launch.public_origin.as_deref()),
        );
        let report =
            inspect_readiness(store.frontend_dir(), &launch.agent_sources, &launch.profile);
        if report.resources.iter().any(|r| {
            r.kind == "web_entry" && r.status != super::resources::ResourceStatus::Verified
        }) {
            tracing::warn!(
                frontend_dir = %store.frontend_dir().display(),
                "managed startup: Web entry (index.html) is unavailable; the setup wizard may be unreachable"
            );
        }
        let runtime = Arc::new(Self {
            store,
            keys,
            launch,
            server_origin,
            setup_gate: tokio::sync::Mutex::new(()),
            live: RwLock::new(LiveState::default()),
            live_providers: Arc::new(RwLock::new(None)),
            live_agents: Arc::new(RwLock::new(Vec::new())),
            live_limit_ceilings: Arc::new(RwLock::new(config::settings::hard_limits())),
            #[cfg(test)]
            crash_hook: Mutex::new(None),
        });
        match inst.phase.as_str() {
            "draft" => {}
            "configuring" | "applying" => {
                let auth = runtime.reconstruct_auth().await?;
                runtime.live.write().unwrap_or_else(|e| e.into_inner()).auth = Some(auth);
            }
            "ready" => {
                let auth = runtime.reconstruct_auth().await?;
                match runtime.assemble_ready_application(auth.clone()).await {
                    Ok((application, business_router)) => {
                        let mut live = runtime.live.write().unwrap_or_else(|e| e.into_inner());
                        live.auth = Some(auth);
                        live.application = Some(application);
                        live.business_router = Some(business_router);
                        live.business_state = BusinessAvailability::Ready;
                    }
                    Err(e) => {
                        // Keep authenticated instance diagnostics reachable during business storage
                        // outages; never fall back to a synthetic Manager or an empty store.
                        tracing::warn!(error = %e, "managed startup entered degraded mode");
                        let msg = e.to_string();
                        let code = if msg.contains("missing_instance_settings")
                            || msg.contains("missing_active_binding")
                            || msg.contains("invalid_storage_target")
                            || msg.contains("invalid_shared_provider")
                            || msg.contains("cipher_init_failed")
                            || msg.contains("secret_")
                        {
                            "instance_config_invalid"
                        } else {
                            "business_storage_unavailable"
                        };
                        let user_message = if code == "instance_config_invalid" {
                            "Instance configuration is inconsistent or cannot be decrypted; restore verified instance metadata before restarting."
                        } else {
                            "Business storage is currently unavailable; inspect and repair connectivity in Instance Management."
                        };
                        let mut live = runtime.live.write().unwrap_or_else(|e| e.into_inner());
                        live.auth = Some(auth);
                        live.application = None;
                        live.business_router = None;
                        live.business_state = BusinessAvailability::Degraded {
                            code: code.into(),
                            message: user_message.into(),
                            retryable: code == "business_storage_unavailable",
                            since_ms: now_ms(),
                        };
                    }
                }
            }
            other => {
                return Err(Box::new(ConfigError::with_cause(
                    "instance_recovery",
                    "unrecognized_phase",
                    other,
                )));
            }
        }
        Ok(runtime)
    }

    pub(crate) fn check_setup_rate_limit(&self) -> bool {
        self.live
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .rate_limiter
            .check(60)
    }

    pub(crate) fn readiness_report(&self) -> ReadinessReport {
        inspect_readiness(
            self.store.frontend_dir(),
            &self.launch.agent_sources,
            &self.launch.profile,
        )
    }

    pub(crate) fn open_secret_string(
        &self,
        secret_ref: &str,
        expected_purpose: &str,
    ) -> Result<Zeroizing<String>, ConfigError> {
        let rec = self
            .store
            .load_secret(secret_ref)?
            .ok_or_else(|| ConfigError::new("instance_secrets", "secret_not_found"))?;
        if rec.purpose != expected_purpose {
            return Err(ConfigError::new(
                "instance_secrets",
                "secret_purpose_mismatch",
            ));
        }
        let bytes = self
            .keys
            .open(secret_ref, expected_purpose, &rec.nonce, &rec.ciphertext)?;
        let s = String::from_utf8(bytes.to_vec())
            .map_err(|_| ConfigError::new("instance_secrets", "secret_invalid_utf8"))?;
        Ok(Zeroizing::new(s))
    }

    pub(crate) async fn reconstruct_auth(&self) -> Result<Auth, Box<dyn std::error::Error>> {
        let inst = self.store.current_installation()?;
        let settings = self
            .store
            .load_instance_settings()?
            .ok_or_else(|| ConfigError::new("instance_recovery", "missing_instance_settings"))?;
        let jwt_secret = self.open_secret_string(&settings.jwt_secret_ref, "jwt_secret")?;
        let origin = settings
            .public_origin
            .clone()
            .unwrap_or_else(|| self.server_origin.clone());
        match inst.authority_kind.as_deref() {
            Some("local") => {
                let auth = Auth::local(
                    LocalAuthConfig {
                        installation_id: self.store.installation_id(),
                        server_origin: origin.clone(),
                        allowed_origins: vec![origin],
                        jwt_secret: jwt_secret.to_string(),
                        jwt_issuer: format!("microcrab:{}", self.store.installation_id()),
                        jwt_audience: "microcrab-web".into(),
                        cookie_secure: settings.cookie_secure,
                        post_login_redirect: "/".into(),
                    },
                    self.store.clone(),
                )?;
                Ok(auth)
            }
            Some("oidc") => {
                let oidc_json = settings
                    .oidc_config_json
                    .as_deref()
                    .ok_or_else(|| ConfigError::new("instance_recovery", "missing_oidc_config"))?;
                let oidc: StoredOidcConfig = serde_json::from_str(oidc_json)?;
                let client_secret = match settings.oidc_client_secret_ref.as_deref() {
                    Some(sref) => Some(
                        self.open_secret_string(sref, "oidc_client_secret")?
                            .to_string(),
                    ),
                    None => None,
                };
                let cfg = self.build_oidc_auth_config(
                    &origin,
                    settings.cookie_secure,
                    &jwt_secret,
                    &oidc,
                    client_secret,
                );
                let auth = Auth::connect_managed_oidc(cfg, self.store.clone()).await?;
                Ok(auth)
            }
            _ => Err(Box::new(ConfigError::new(
                "instance_recovery",
                "missing_authority_kind",
            ))),
        }
    }

    pub(crate) fn build_oidc_auth_config(
        &self,
        origin: &str,
        cookie_secure: bool,
        jwt_secret: &str,
        oidc: &StoredOidcConfig,
        client_secret: Option<String>,
    ) -> AuthConfig {
        AuthConfig {
            dev_oidc: false,
            issuer: oidc.issuer.clone(),
            discovery: oidc.authorization_endpoint.is_none()
                || oidc.token_endpoint.is_none()
                || oidc.jwks_uri.is_none(),
            authorization_endpoint: oidc.authorization_endpoint.clone(),
            token_endpoint: oidc.token_endpoint.clone(),
            jwks_uri: oidc.jwks_uri.clone(),
            end_session_endpoint: None,
            post_logout_redirect_uri: None,
            rp_logout: false,
            require_callback_iss: Some(false),
            client_id: oidc.client_id.clone(),
            client_secret,
            token_endpoint_auth_method: oidc.token_endpoint_auth_method,
            scopes: oidc.scopes.clone(),
            clock_skew_seconds: 60,
            max_id_token_lifetime_seconds: 3600,
            jwks_max_keys: 16,
            redirect_uri: format!("{origin}/api/auth/callback"),
            post_login_redirect: "/".into(),
            allowed_origins: vec![origin.to_owned()],
            jwt_secret: jwt_secret.to_owned(),
            jwt_issuer: format!("microcrab:{}", self.store.installation_id()),
            jwt_audience: "microcrab-web".into(),
            cookie_secure,
            _legacy_session_ttl_seconds: None,
            allow_http_loopback: oidc.allow_http_loopback,
        }
    }

    pub(crate) fn build_runtime_config(
        &self,
        settings: &InstanceSettingsRecord,
    ) -> Result<Config, Box<dyn std::error::Error + Send + Sync>> {
        let binding = self
            .store
            .active_storage_binding()?
            .ok_or_else(|| ConfigError::new("instance_recovery", "missing_active_binding"))?;
        let spec: StorageTargetSpec = serde_json::from_str(&binding.target_json)?;
        let (storage, postgres) = match spec {
            StorageTargetSpec::Sqlite { .. } => (Storage::Sqlite, None),
            StorageTargetSpec::File { .. } => (Storage::File, None),
            StorageTargetSpec::Postgres {
                schema, max_conns, ..
            } => {
                let sref = binding.secret_ref.as_deref().ok_or_else(|| {
                    ConfigError::new("instance_recovery", "missing_postgres_secret")
                })?;
                let url = self.open_secret_string(sref, "postgres_url")?;
                (
                    Storage::Postgres,
                    Some(PostgresConfig {
                        url: url.to_string(),
                        schema,
                        max_conns,
                    }),
                )
            }
        };
        let jwt_secret = self.open_secret_string(&settings.jwt_secret_ref, "jwt_secret")?;
        let origin = settings
            .public_origin
            .clone()
            .unwrap_or_else(|| self.server_origin.clone());
        let auth_cfg = match settings.oidc_config_json.as_deref() {
            Some(oidc_json) => {
                let oidc: StoredOidcConfig = serde_json::from_str(oidc_json)?;
                let secret = match settings.oidc_client_secret_ref.as_deref() {
                    Some(sref) => Some(
                        self.open_secret_string(sref, "oidc_client_secret")?
                            .to_string(),
                    ),
                    None => None,
                };
                self.build_oidc_auth_config(
                    &origin,
                    settings.cookie_secure,
                    &jwt_secret,
                    &oidc,
                    secret,
                )
            }
            None => AuthConfig {
                dev_oidc: false,
                issuer: super::store::local_issuer(self.store.installation_id()),
                discovery: false,
                authorization_endpoint: None,
                token_endpoint: None,
                jwks_uri: None,
                end_session_endpoint: None,
                post_logout_redirect_uri: None,
                rp_logout: false,
                require_callback_iss: Some(false),
                client_id: "local".into(),
                client_secret: None,
                token_endpoint_auth_method: auth::TokenAuthMethod::ClientSecretPost,
                scopes: vec!["openid".into()],
                clock_skew_seconds: 60,
                max_id_token_lifetime_seconds: 3600,
                jwks_max_keys: 1,
                redirect_uri: format!("{origin}/api/auth/callback"),
                post_login_redirect: "/".into(),
                allowed_origins: vec![origin.clone()],
                jwt_secret: jwt_secret.to_string(),
                jwt_issuer: format!("microcrab:{}", self.store.installation_id()),
                jwt_audience: "microcrab-web".into(),
                cookie_secure: settings.cookie_secure,
                _legacy_session_ttl_seconds: None,
                allow_http_loopback: !settings.cookie_secure,
            },
        };
        let raw = serde_json::json!({
            "listen": self.launch.listen,
            "public_origin": settings.public_origin,
            "data_dir": self.store.data_dir(),
            "frontend_dir": self.store.frontend_dir(),
            "storage": storage,
            "postgres": postgres.as_ref().map(|pg| serde_json::json!({
                "url": pg.url,
                "schema": pg.schema,
                "max_conns": pg.max_conns,
            })),
            "auth": {
                "dev_oidc": auth_cfg.dev_oidc,
                "issuer": auth_cfg.issuer,
                "discovery": auth_cfg.discovery,
                "authorization_endpoint": auth_cfg.authorization_endpoint,
                "token_endpoint": auth_cfg.token_endpoint,
                "jwks_uri": auth_cfg.jwks_uri,
                "end_session_endpoint": auth_cfg.end_session_endpoint,
                "post_logout_redirect_uri": auth_cfg.post_logout_redirect_uri,
                "rp_logout": auth_cfg.rp_logout,
                "require_callback_iss": auth_cfg.require_callback_iss,
                "client_id": auth_cfg.client_id,
                "client_secret": auth_cfg.client_secret,
                "token_endpoint_auth_method": auth_cfg.token_endpoint_auth_method,
                "scopes": auth_cfg.scopes,
                "jwks_max_keys": auth_cfg.jwks_max_keys,
                "redirect_uri": auth_cfg.redirect_uri,
                "post_login_redirect": auth_cfg.post_login_redirect,
                "allowed_origins": auth_cfg.allowed_origins,
                "jwt_secret": auth_cfg.jwt_secret,
                "jwt_issuer": auth_cfg.jwt_issuer,
                "jwt_audience": auth_cfg.jwt_audience,
                "cookie_secure": auth_cfg.cookie_secure,
                "allow_http_loopback": auth_cfg.allow_http_loopback,
            },
            "agents": self.launch.agent_sources.iter().map(|a| serde_json::json!({
                "path": a.path,
                "name": a.name,
                "mode": a.mode,
                "restore_only": a.restore_only,
            })).collect::<Vec<_>>(),
            "available_models": Vec::<config::ModelChoice>::new(),
        });
        let mut cfg: Config = serde_json::from_value(raw)?;
        let catalog = self.build_live_provider_catalog()?;
        *self
            .live_providers
            .write()
            .unwrap_or_else(|e| e.into_inner()) = catalog;
        cfg.provider = None;
        cfg.provider_catalog = None;
        cfg.live_provider_catalog = Some(self.live_providers.clone());
        super::agents::ingest_seed_agents(&self.store, &self.launch.agent_sources, now_ms())?;
        self.refresh_live_shared_agents()?;
        cfg.live_agents = Some(self.live_agents.clone());
        self.refresh_live_limit_ceilings()?;
        cfg.live_limit_ceilings = Some(self.live_limit_ceilings.clone());
        cfg.resolve_managed(self.store.startup_dir())
            .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> { e.to_string().into() })?;
        Ok(cfg)
    }

    pub(crate) fn refresh_live_shared_agents(&self) -> Result<(), ConfigError> {
        let rows = self.store.list_all_shared_agent_revisions()?;
        let agents = super::agents::build_live_agents(&rows);
        *self.live_agents.write().unwrap_or_else(|e| e.into_inner()) = agents;
        Ok(())
    }

    pub(crate) fn refresh_live_shared_providers(&self) -> Result<(), ConfigError> {
        let catalog = self.build_live_provider_catalog()?;
        *self
            .live_providers
            .write()
            .unwrap_or_else(|e| e.into_inner()) = catalog;
        Ok(())
    }

    pub(crate) fn decode_effective_limits(
        record: Option<&super::store::InstanceLimitsRecord>,
    ) -> Result<microcrab_session::Limits, ConfigError> {
        let Some(rec) = record else {
            return Ok(config::settings::hard_limits());
        };
        let overrides: BTreeMap<String, u64> = serde_json::from_str(&rec.limits_json)
            .map_err(|_| ConfigError::new("limits", "corrupt_limits_json"))?;
        let mut merged = config::settings::encoded_limits(&config::settings::hard_limits())
            .map_err(|_| ConfigError::new("limits", "encode_failed"))?;
        let obj = merged
            .as_object_mut()
            .ok_or_else(|| ConfigError::new("limits", "encode_failed"))?;
        for (k, v) in overrides {
            if !config::settings::OWNER_LIMIT_FIELDS.contains(&k.as_str()) {
                return Err(ConfigError::new("limits", "invalid_setup_input"));
            }
            obj.insert(k, serde_json::Value::from(v));
        }
        serde_json::from_value(merged)
            .map_err(|_| ConfigError::new("limits", "corrupt_limits_json"))
    }

    pub(crate) fn refresh_live_limit_ceilings(&self) -> Result<(), ConfigError> {
        let rec = self.store.load_instance_limits()?;
        let effective = Self::decode_effective_limits(rec.as_ref())?;
        *self
            .live_limit_ceilings
            .write()
            .unwrap_or_else(|e| e.into_inner()) = effective;
        Ok(())
    }

    fn build_live_provider_catalog(
        &self,
    ) -> Result<Option<Arc<config::provider::ResolvedCatalog>>, ConfigError> {
        let active_providers = self.store.load_active_shared_providers()?;
        if active_providers.is_empty() {
            return Ok(None);
        }
        let mut default_id = String::new();
        let mut entries = std::collections::BTreeMap::new();
        for rec in &active_providers {
            let (provider, choices) = self.decode_shared_provider(rec)?;
            if rec.is_default && default_id.is_empty() {
                default_id = rec.provider_id.clone();
            }
            entries
                .entry(rec.provider_id.clone())
                .or_insert((provider, choices));
        }
        if entries.is_empty() {
            return Ok(None);
        }
        Ok(Some(Arc::new(
            config::provider::ResolvedCatalog::from_shared(default_id, entries),
        )))
    }

    fn decode_shared_provider(
        &self,
        rec: &SharedProviderRecord,
    ) -> Result<(Provider, Vec<config::ModelChoice>), ConfigError> {
        let spec: ProviderDraftSpec = serde_json::from_str(&rec.config_json)
            .map_err(|_| ConfigError::new("instance_recovery", "invalid_shared_provider"))?;
        let api_key = match rec.api_key_secret_ref.as_deref() {
            Some(sref) => Some(
                self.open_secret_string(sref, "shared_provider_api_key")?
                    .to_string(),
            ),
            None => None,
        };
        let provider = Provider {
            protocol: spec.protocol,
            auth: spec.auth,
            endpoint: spec.endpoint,
            model: spec.model.clone(),
            api_key,
            timeout_ms: spec.timeout_ms,
            max_request_bytes: spec.max_request_bytes,
            headers: spec.headers,
            google_function_response_media: spec.google_function_response_media,
        };
        let choices = vec![config::ModelChoice {
            id: spec.model.clone(),
            name: spec.model,
            provider_id: rec.provider_id.clone(),
            protocol: spec.protocol,
            variants: vec!["default".into()],
            context_window_tokens: None,
            max_output_tokens: None,
            provider_output_token_limit: None,
        }];
        Ok((provider, choices))
    }

    pub(crate) async fn assemble_ready_application(
        &self,
        auth: Auth,
    ) -> Result<(Arc<Application>, Router), Box<dyn std::error::Error + Send + Sync>> {
        let settings = self
            .store
            .load_instance_settings()?
            .ok_or_else(|| ConfigError::new("instance_recovery", "missing_instance_settings"))?;
        let cfg = self.build_runtime_config(&settings)?;
        let (binding, target, expected_binding) = self.active_target_from_binding()?;
        let probe = crate::storage::binding::probe_target(
            &target,
            expected_binding.installation_id,
            Some(&expected_binding),
            &binding.namespace,
        )
        .await;
        if probe.classification != crate::storage::binding::ProbeClassification::Matching {
            return Err(Box::new(ConfigError::with_cause(
                "instance_recovery",
                "business_storage_unavailable",
                probe
                    .reason
                    .as_deref()
                    .unwrap_or("bound business store is unreachable or mismatched"),
            )));
        }
        self.store.pin_namespace()?;
        let manager = Manager::for_managed_application(
            cfg.clone(),
            self.launch.host_override.clone(),
            expected_binding,
        )
        .await?;
        #[cfg(not(test))]
        manager.start_model_metadata();
        let app = Arc::new(Application { auth, manager });
        let router = route::router(app.clone(), &cfg.frontend_dir);
        Ok((app, router))
    }

    pub(crate) fn draft_target_from_record(
        &self,
        draft: &SetupDraftRecord,
    ) -> Result<crate::storage::binding::BusinessTarget, ConfigError> {
        let spec: StorageTargetSpec = serde_json::from_str(&draft.storage_target_json)
            .map_err(|_| ConfigError::new("setup", "invalid_storage_target"))?;
        self.target_from_spec(spec, draft.storage_secret_ref.as_deref())
    }

    pub(crate) fn active_target_from_binding(
        &self,
    ) -> Result<
        (
            super::store::InstanceBindingRecord,
            crate::storage::binding::BusinessTarget,
            crate::storage::binding::TargetReceipt,
        ),
        ConfigError,
    > {
        let binding = self
            .store
            .active_storage_binding()?
            .ok_or_else(|| ConfigError::new("instance", "missing_active_binding"))?;
        let spec: StorageTargetSpec = serde_json::from_str(&binding.target_json)
            .map_err(|_| ConfigError::new("instance", "invalid_storage_target"))?;
        let target = self.target_from_spec(spec, binding.secret_ref.as_deref())?;
        let receipt = crate::storage::binding::TargetReceipt {
            installation_id: binding.installation_id,
            binding_id: binding.binding_id,
            operation_id: binding.operation_id,
        };
        Ok((binding, target, receipt))
    }

    fn target_from_spec(
        &self,
        spec: StorageTargetSpec,
        secret_ref: Option<&str>,
    ) -> Result<crate::storage::binding::BusinessTarget, ConfigError> {
        match spec {
            StorageTargetSpec::Sqlite { db_path } => {
                Ok(crate::storage::binding::BusinessTarget::Sqlite {
                    db_path: PathBuf::from(db_path),
                })
            }
            StorageTargetSpec::File { root } => Ok(crate::storage::binding::BusinessTarget::File {
                root: PathBuf::from(root),
            }),
            StorageTargetSpec::Postgres {
                schema,
                max_conns,
                require_tls,
            } => {
                let sref =
                    secret_ref.ok_or_else(|| ConfigError::new("setup", "postgres_url_required"))?;
                let url = self.open_secret_string(sref, "postgres_url")?;
                Ok(crate::storage::binding::BusinessTarget::Postgres {
                    url: url.to_string(),
                    schema,
                    max_conns,
                    require_tls,
                })
            }
        }
    }

    pub fn auth(&self) -> Option<Auth> {
        self.live
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .auth
            .clone()
    }

    pub fn application(&self) -> Option<Arc<Application>> {
        self.live
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .application
            .clone()
    }

    pub fn phase(&self) -> String {
        self.store
            .current_installation()
            .map(|i| i.phase)
            .unwrap_or_else(|_| self.store.phase().to_owned())
    }

    pub fn stop_relay(&self) {
        if let Some(app) = self.application() {
            app.manager.stop_relay();
            app.manager.stop_external_reply_reads();
        }
    }

    pub async fn close(&self) -> Result<(), microcrab_session::Error> {
        let app = self
            .live
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .application
            .take();
        if let Some(app) = app {
            app.manager.close().await?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn hit_crash_point(&self, point: CrashPoint) -> Result<(), AuthError> {
        let hook = *self.crash_hook.lock().unwrap_or_else(|e| e.into_inner());
        if hook == Some(point) {
            return Err(AuthError::UnavailableReason("injected crash"));
        }
        Ok(())
    }
}
