//! OIDC browser login and revocable application cookies.
//! Auth owns identity only; SessionManager still authorizes every session access.
mod config;
pub(crate) use config::is_valid_http_origin;
#[cfg(feature = "dev")]
pub(crate) mod dev;
mod discovery;
pub(crate) mod groups;
mod jwt;
#[cfg(feature = "storage-sqlite")]
pub(crate) mod local;
mod oauth;
pub(crate) mod routes;
mod session;
#[cfg(test)]
mod tests;

pub use config::{AuthConfig, TokenAuthMethod};
#[cfg(feature = "storage-sqlite")]
pub use local::LocalAuthConfig;
pub use routes::router;
pub use session::Principal;
#[cfg(feature = "storage-sqlite")]
pub(crate) use session::owner as derive_owner;

use axum::{
    Json,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::json;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Instant,
};
use tokio::sync::Mutex as AsyncMutex;

const SESSION_COOKIE: &str = "microcrab_session";
const LOGIN_COOKIE: &str = "microcrab_login";
const MAX_PENDING: usize = 256;
const MAX_TOKEN_BYTES: usize = 16 * 1024;

#[derive(Clone)]
pub struct Auth {
    inner: Arc<Inner>,
}
struct Inner {
    config: AuthConfig,
    server_origin: String,
    endpoints: discovery::Endpoints,
    http: reqwest::Client,
    /// jti -> (ID Token, expiry). Retained server-side until logout, then sent
    /// through the browser as the standard RP-Initiated Logout `id_token_hint`.
    id_tokens: Mutex<HashMap<String, (String, u64)>>,
    pending: Mutex<HashMap<String, PendingLogin>>,
    desktop_codes: Mutex<HashMap<String, DesktopAuthCode>>,
    browser_sessions: Mutex<session::BrowserSessions>,
    jwks: AsyncMutex<JwksCache>,
    #[cfg(feature = "dev")]
    provider: Option<dev::Provider>,
    #[cfg(feature = "storage-sqlite")]
    local: Option<local::LocalAuthState>,
    #[cfg(feature = "storage-sqlite")]
    oidc_store: Option<Arc<crate::instance::store::InstanceStore>>,
}
struct DesktopPendingFlow {
    redirect_uri: String,
    code_challenge: String,
    state: String,
}
struct DesktopAuthCode {
    redirect_uri: String,
    code_challenge: String,
    token: String,
    expires: u64,
}
struct PendingLogin {
    verifier: String,
    nonce: String,
    binding: String,
    return_origin: Option<String>,
    desktop_flow: Option<DesktopPendingFlow>,
    expires: u64,
    #[cfg(feature = "storage-sqlite")]
    test_candidate: Option<groups::OidcPolicyCandidate>,
    #[cfg(feature = "storage-sqlite")]
    started_policy_revision: Option<i64>,
}
#[derive(Default)]
struct JwksCache {
    keys: Vec<jwt::Jwk>,
    fetched: Option<Instant>,
    forced_refresh: Option<Instant>,
}

/// Safe error vocabulary: never attach tokens, authorization URLs or IdP bodies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthError {
    Configuration,
    Unauthorized,
    InvalidCredentials,
    TooManyRequests(u64),
    UnauthorizedReason(&'static str),
    ConfigurationReason(&'static str),
    UnavailableReason(&'static str),
    Forbidden,
    AccessDenied,
    Conflict,
    InvalidRequest,
    NotFound,
    UnsupportedMediaType,
    Unavailable,
}
impl std::fmt::Display for AuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Configuration => f.write_str("invalid authentication configuration"),
            Self::Unauthorized => f.write_str("authentication failed"),
            Self::InvalidCredentials => f.write_str("invalid username or password"),
            Self::TooManyRequests(_) => {
                f.write_str("too many failed sign-in attempts; try again later")
            }
            Self::UnauthorizedReason(reason)
            | Self::ConfigurationReason(reason)
            | Self::UnavailableReason(reason) => f.write_str(reason),
            Self::Forbidden => f.write_str("origin is not allowed"),
            Self::AccessDenied => f.write_str("access denied"),
            Self::Conflict => f.write_str("policy revision conflict"),
            Self::InvalidRequest => f.write_str("invalid authentication request"),
            Self::NotFound => f.write_str("authentication route not found"),
            Self::UnsupportedMediaType => {
                f.write_str("expected exactly one application/json Content-Type")
            }
            Self::Unavailable => f.write_str("authentication service unavailable"),
        }
    }
}
impl std::error::Error for AuthError {}
impl IntoResponse for AuthError {
    fn into_response(self) -> Response {
        let (status, code, retryable, retry_after) = match self {
            Self::Configuration
            | Self::Unavailable
            | Self::ConfigurationReason(_)
            | Self::UnavailableReason(_) => (
                StatusCode::SERVICE_UNAVAILABLE,
                "auth_unavailable",
                false,
                None,
            ),
            Self::Unauthorized | Self::UnauthorizedReason(_) => {
                (StatusCode::UNAUTHORIZED, "unauthenticated", false, None)
            }
            Self::InvalidCredentials => {
                (StatusCode::UNAUTHORIZED, "invalid_credentials", false, None)
            }
            Self::TooManyRequests(secs) => (
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                true,
                Some(secs),
            ),
            Self::Forbidden => (StatusCode::FORBIDDEN, "origin_not_allowed", false, None),
            Self::AccessDenied => (StatusCode::FORBIDDEN, "forbidden", false, None),
            Self::Conflict => (StatusCode::CONFLICT, "conflict", false, None),
            Self::InvalidRequest => (StatusCode::BAD_REQUEST, "invalid_request", false, None),
            Self::NotFound => (StatusCode::NOT_FOUND, "not_found", false, None),
            Self::UnsupportedMediaType => (
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "unsupported_media_type",
                false,
                None,
            ),
        };
        tracing::warn!(code, reason=%self, "Authentication operation failed");
        let mut response = (
            status,
            [
                ("cache-control", "no-store"),
                ("referrer-policy", "no-referrer"),
            ],
            Json(json!({"error":{"code":code,"message":self.to_string(),"retryable":retryable}})),
        )
            .into_response();
        if let Some(secs) = retry_after
            && let Ok(val) = axum::http::HeaderValue::from_str(&secs.to_string())
        {
            response
                .headers_mut()
                .insert(axum::http::header::RETRY_AFTER, val);
        }
        response
    }
}
impl Auth {
    /// Application assembly supplies the actual listener address, including an
    /// ephemeral port. External authentication retains ordinary network discovery.
    pub(crate) async fn for_listener(
        config: AuthConfig,
        address: Option<std::net::SocketAddr>,
    ) -> Result<Self, AuthError> {
        if config.dev_oidc {
            #[cfg(feature = "dev")]
            return dev::Provider::connect(config, address).await;
            #[cfg(not(feature = "dev"))]
            {
                tracing::error!(
                    code = "dev_oidc_requires_dev_feature",
                    "Development authentication requires the dev feature"
                );
                return Err(AuthError::ConfigurationReason(
                    "dev_oidc_requires_dev_feature",
                ));
            }
        }
        let _ = address;
        Self::connect(config).await
    }

    /// Synchronous construction for fully explicit endpoint configuration.
    /// `discovery: true` requires [`Auth::connect`].
    pub fn new(config: AuthConfig) -> Result<Self, AuthError> {
        if config.dev_oidc {
            return Err(AuthError::ConfigurationReason("dev_oidc_requires_listener"));
        }
        config.validate()?;
        if config.discovery {
            return Err(AuthError::ConfigurationReason(
                "discovery_requires_async_connect",
            ));
        }
        let endpoints = discovery::resolve(&config, None)?;
        Self::assemble(config, endpoints, http_client()?)
    }
    /// Startup construction: performs bounded OIDC discovery when enabled.
    /// Failure is a startup error; there is no silent fallback to guessed paths.
    pub async fn connect(config: AuthConfig) -> Result<Self, AuthError> {
        if config.dev_oidc {
            return Err(AuthError::ConfigurationReason("dev_oidc_requires_listener"));
        }
        config.validate()?;
        let http = http_client()?;
        let document = if config.discovery {
            Some(discovery::fetch(&config, &http).await?)
        } else {
            None
        };
        let endpoints = discovery::resolve(&config, document.as_ref())?;
        Self::assemble(config, endpoints, http)
    }
    fn assemble(
        config: AuthConfig,
        endpoints: discovery::Endpoints,
        http: reqwest::Client,
    ) -> Result<Self, AuthError> {
        let server_origin = config.server_origin().ok_or(AuthError::Configuration)?;
        Ok(Self {
            inner: Arc::new(Inner {
                config,
                server_origin,
                endpoints,
                http,
                id_tokens: Mutex::new(HashMap::new()),
                pending: Mutex::new(HashMap::new()),
                desktop_codes: Mutex::new(HashMap::new()),
                browser_sessions: Mutex::new(session::BrowserSessions::default()),
                jwks: AsyncMutex::new(JwksCache::default()),
                #[cfg(feature = "dev")]
                provider: None,
                #[cfg(feature = "storage-sqlite")]
                local: None,
                #[cfg(feature = "storage-sqlite")]
                oidc_store: None,
            }),
        })
    }

    #[cfg(feature = "storage-sqlite")]
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn new_managed_oidc(
        config: AuthConfig,
        store: Arc<crate::instance::store::InstanceStore>,
    ) -> Result<Self, AuthError> {
        let mut auth = Self::new(config)?;
        Arc::get_mut(&mut auth.inner)
            .ok_or(AuthError::Unavailable)?
            .oidc_store = Some(store);
        Ok(auth)
    }

    #[cfg(feature = "storage-sqlite")]
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) async fn connect_managed_oidc(
        config: AuthConfig,
        store: Arc<crate::instance::store::InstanceStore>,
    ) -> Result<Self, AuthError> {
        let mut auth = Self::connect(config).await?;
        Arc::get_mut(&mut auth.inner)
            .ok_or(AuthError::Unavailable)?
            .oidc_store = Some(store);
        Ok(auth)
    }

    #[cfg(feature = "storage-sqlite")]
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn local(
        config: LocalAuthConfig,
        store: Arc<crate::instance::store::InstanceStore>,
    ) -> Result<Self, AuthError> {
        Self::local_with_params(config, store, local::LocalPasswordParams::default())
    }

    #[cfg(feature = "storage-sqlite")]
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn local_with_params(
        config: LocalAuthConfig,
        store: Arc<crate::instance::store::InstanceStore>,
        params: local::LocalPasswordParams,
    ) -> Result<Self, AuthError> {
        config.validate()?;
        if store.installation_id() != config.installation_id {
            return Err(AuthError::ConfigurationReason("installation_id_mismatch"));
        }
        let state = local::LocalAuthState::new(store, params)?;
        let issuer = crate::instance::store::local_issuer(config.installation_id);
        let auth_config = AuthConfig {
            dev_oidc: false,
            issuer,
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
            token_endpoint_auth_method: TokenAuthMethod::ClientSecretPost,
            scopes: vec!["openid".into()],
            clock_skew_seconds: 60,
            max_id_token_lifetime_seconds: 3600,
            jwks_max_keys: 1,
            redirect_uri: format!("{}/api/auth/callback", config.server_origin),
            post_login_redirect: config.post_login_redirect,
            allowed_origins: config.allowed_origins,
            jwt_secret: config.jwt_secret,
            jwt_issuer: config.jwt_issuer,
            jwt_audience: config.jwt_audience,
            cookie_secure: config.cookie_secure,
            _legacy_session_ttl_seconds: None,
            allow_http_loopback: !config.cookie_secure,
        };
        let endpoints = discovery::Endpoints {
            authorization: String::new(),
            token: String::new(),
            jwks: String::new(),
            end_session: None,
            require_callback_iss: false,
        };
        Ok(Self {
            inner: Arc::new(Inner {
                config: auth_config,
                server_origin: config.server_origin,
                endpoints,
                http: http_client()?,
                id_tokens: Mutex::new(HashMap::new()),
                pending: Mutex::new(HashMap::new()),
                desktop_codes: Mutex::new(HashMap::new()),
                browser_sessions: Mutex::new(session::BrowserSessions::default()),
                jwks: AsyncMutex::new(JwksCache::default()),
                #[cfg(feature = "dev")]
                provider: None,
                local: Some(state),
                oidc_store: None,
            }),
        })
    }

    pub(crate) fn is_managed_oidc(&self) -> bool {
        #[cfg(feature = "storage-sqlite")]
        {
            self.inner.oidc_store.is_some()
        }
        #[cfg(not(feature = "storage-sqlite"))]
        {
            false
        }
    }

    /// Derive the caller's effective instance role on the Server for each request,
    /// subscription, or pending write.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn effective_role(
        &self,
        principal: &Principal,
    ) -> Result<groups::EffectiveRole, AuthError> {
        self.resolve_active_role(principal)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn check_admin(
        &self,
        principal: &Principal,
    ) -> Result<groups::EffectiveRole, AuthError> {
        let role = self.effective_role(principal)?;
        if role.role != "admin" {
            return Err(AuthError::AccessDenied);
        }
        Ok(role)
    }

    /// Replace the active managed OIDC group policy atomically (re-verifying the acting
    /// admin grant inside the write transaction) and invalidate all in-flight callbacks
    /// started under the old policy.
    #[cfg(feature = "storage-sqlite")]
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn replace_oidc_policy(
        &self,
        acting: &Principal,
        operation_id: uuid::Uuid,
        expected_revision: i64,
        evidence_id: uuid::Uuid,
        candidate: &groups::OidcPolicyCandidate,
        actor_ref: &str,
    ) -> Result<crate::instance::store::OidcGroupPolicyRecord, AuthError> {
        self.check_admin(acting)?;
        let acting_grant_id =
            uuid::Uuid::parse_str(&acting.jti).map_err(|_| AuthError::Unauthorized)?;
        let store = self.inner.oidc_store.as_ref().ok_or(AuthError::NotFound)?;
        let now_ms =
            i64::try_from(now()?.saturating_mul(1000)).map_err(|_| AuthError::Unavailable)?;
        let record = store
            .replace_oidc_group_policy(
                operation_id,
                expected_revision,
                acting_grant_id,
                &self.inner.config.issuer,
                &acting.subject,
                &acting.owner,
                actor_ref,
                evidence_id,
                &candidate.issuer,
                &candidate.claim_name,
                &candidate.admin_groups_json,
                now_ms,
            )
            .map_err(|e| match e.code {
                "issuer_change_forbidden"
                | "invalid_or_expired_evidence"
                | "acting_grant_not_admin" => AuthError::AccessDenied,
                "stale_policy_revision"
                | "operation_id_conflict"
                | "missing_active_policy"
                | "installation_mismatch"
                | "policy_revision_overflow" => AuthError::Conflict,
                "invalid_policy_input" => AuthError::InvalidRequest,
                _ => AuthError::UnavailableReason("oidc policy replacement failed"),
            })?;
        if let Ok(mut pending) = self.inner.pending.lock() {
            pending.clear();
        }
        Ok(record)
    }

    pub(crate) fn is_local(&self) -> bool {
        #[cfg(feature = "storage-sqlite")]
        {
            self.inner.local.is_some()
        }
        #[cfg(not(feature = "storage-sqlite"))]
        {
            false
        }
    }

    pub(crate) fn is_dev_oidc(&self) -> bool {
        self.inner.config.dev_oidc
    }

    pub(crate) fn server_origin(&self) -> &str {
        &self.inner.server_origin
    }

    pub(crate) fn is_origin_allowed(&self, origin: &str) -> bool {
        if self.inner.config.dev_oidc {
            return config::is_valid_http_origin(origin);
        }
        self.inner
            .config
            .allowed_origins
            .iter()
            .any(|allowed| allowed == origin)
    }

    pub(crate) fn has_cross_origin_allowed_origin(&self) -> bool {
        self.inner.config.dev_oidc || self.inner.config.has_cross_origin_allowed_origin()
    }

    pub(crate) fn is_cross_origin_allowed(&self, origin: &str) -> bool {
        self.is_origin_allowed(origin) && origin != self.server_origin()
    }

    /// Browser WebSocket and mutating auth routes require an exact configured Origin.
    /// Missing Origin is deliberately rejected; no implicit native-client bypass.
    pub fn check_origin(&self, headers: &HeaderMap) -> Result<(), AuthError> {
        let mut values = headers.get_all(axum::http::header::ORIGIN).iter();
        let origin = values
            .next()
            .ok_or(AuthError::Forbidden)?
            .to_str()
            .map_err(|_| AuthError::Forbidden)?;
        if values.next().is_some() || !self.is_origin_allowed(origin) {
            return Err(AuthError::Forbidden);
        }
        Ok(())
    }
}
fn http_client() -> Result<reqwest::Client, AuthError> {
    microcrab_generate_transport::http::client_builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|_| AuthError::Configuration)
}
fn now() -> Result<u64, AuthError> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .map_err(|_| AuthError::Unavailable)
}
fn same_secret(left: &str, right: &str) -> bool {
    use sha2::{Digest, Sha256};
    let left = Sha256::digest(left.as_bytes());
    let right = Sha256::digest(right.as_bytes());
    left.iter()
        .zip(right.iter())
        .fold(0u8, |difference, (left, right)| difference | (left ^ right))
        == 0
}
pub(crate) fn has_session_cookie(headers: &HeaderMap) -> Result<bool, AuthError> {
    cookie(headers, SESSION_COOKIE).map(|value| value.is_some())
}

pub(crate) fn bearer_token(headers: &HeaderMap) -> Result<Option<String>, AuthError> {
    let mut values = headers.get_all(axum::http::header::AUTHORIZATION).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(AuthError::Unauthorized);
    }
    let raw = value.to_str().map_err(|_| AuthError::Unauthorized)?;
    let token = raw
        .strip_prefix("Bearer ")
        .ok_or(AuthError::Unauthorized)?;
    if token.is_empty()
        || token.len() > MAX_TOKEN_BYTES
        || token.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(AuthError::Unauthorized);
    }
    Ok(Some(token.to_owned()))
}

fn cookie(headers: &HeaderMap, name: &str) -> Result<Option<String>, AuthError> {
    let mut found = None;
    let mut total = 0usize;
    for value in headers.get_all(axum::http::header::COOKIE) {
        let value = value.to_str().map_err(|_| AuthError::Unauthorized)?;
        total = total
            .checked_add(value.len())
            .ok_or(AuthError::Unauthorized)?;
        if total > 32 * 1024 {
            return Err(AuthError::Unauthorized);
        }
        for part in value.split(';') {
            if let Some((key, value)) = part.trim().split_once('=')
                && key == name
            {
                if found.is_some() || value.len() > MAX_TOKEN_BYTES {
                    return Err(AuthError::Unauthorized);
                }
                found = Some(value.to_owned());
            }
        }
    }
    Ok(found)
}
