//! HTTP exceptions for the browser OAuth redirect flow; business APIs remain WS.
use super::session::COOKIE_RETENTION_SECONDS;
use super::{
    Auth, AuthError, DesktopAuthCode, DesktopPendingFlow, LOGIN_COOKIE, MAX_PENDING, PendingLogin,
    SESSION_COOKIE, bearer_token, cookie, now, same_secret,
};
use axum::{
    Json, Router,
    extract::{Query, State, rejection::QueryRejection},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use oauth2::{CsrfToken, PkceCodeChallenge, Scope};
use serde::Deserialize;
use serde_json::json;

pub fn router(auth: Auth) -> Router {
    let base = Router::new()
        .route("/api/auth/login", get(login))
        .route("/api/auth/desktop/login", get(desktop_login))
        .route("/api/auth/callback", get(callback))
        .route("/api/auth/logout", post(logout))
        .route("/api/auth/session", get(session));
    let bounded_post_routes = Router::new()
        .route("/api/auth/desktop/exchange", post(desktop_exchange))
        .route("/api/auth/local/login", post(local_login))
        .route("/api/auth/local/password", post(local_password))
        .layer(axum::extract::DefaultBodyLimit::max(MAX_LOCAL_BODY_BYTES));
    base.merge(bounded_post_routes).with_state(auth)
}
const MAX_LOCAL_BODY_BYTES: usize = 4096;
#[cfg(feature = "storage-sqlite")]
const VERIFY_ACQUIRE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

#[cfg(feature = "storage-sqlite")]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalLoginRequest {
    username: String,
    password: String,
    #[serde(default)]
    desktop_state: Option<String>,
}

#[cfg(feature = "storage-sqlite")]
impl std::fmt::Debug for LocalLoginRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalLoginRequest")
            .field("username", &self.username)
            .field("password", &"[REDACTED]")
            .finish()
    }
}

#[cfg(feature = "storage-sqlite")]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalPasswordChangeRequest {
    current_password: String,
    new_password: String,
}

#[cfg(feature = "storage-sqlite")]
impl std::fmt::Debug for LocalPasswordChangeRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalPasswordChangeRequest")
            .field("current_password", &"[REDACTED]")
            .field("new_password", &"[REDACTED]")
            .finish()
    }
}

#[cfg(feature = "storage-sqlite")]
async fn read_local_json<T: serde::de::DeserializeOwned>(
    headers: &HeaderMap,
    body: axum::body::Bytes,
) -> Result<T, AuthError> {
    let mut types = headers.get_all(header::CONTENT_TYPE).iter();
    let is_json = types
        .next()
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"));
    if !is_json || types.next().is_some() {
        return Err(AuthError::UnsupportedMediaType);
    }
    if body.len() > MAX_LOCAL_BODY_BYTES {
        return Err(AuthError::InvalidRequest);
    }
    serde_json::from_slice(&body).map_err(|_| AuthError::InvalidRequest)
}

async fn local_login(
    State(auth): State<Auth>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, AuthError> {
    #[cfg(not(feature = "storage-sqlite"))]
    {
        let _ = (auth, headers, body);
        Err(AuthError::NotFound)
    }
    #[cfg(feature = "storage-sqlite")]
    {
        let Some(local) = &auth.inner.local else {
            return Err(AuthError::NotFound);
        };
        auth.check_origin(&headers)?;
        let req: LocalLoginRequest = read_local_json(&headers, body).await?;
        let desktop_binding = if let Some(ds) = req.desktop_state.as_deref() {
            if ds.is_empty() || ds.len() > 512 || ds.chars().any(char::is_control) {
                return Err(AuthError::InvalidRequest);
            }
            let binding = cookie(&headers, LOGIN_COOKIE)?.ok_or(AuthError::UnauthorizedReason(
                "authentication login cookie is missing or expired",
            ))?;
            let current = now()?;
            let logins = auth
                .inner
                .pending
                .lock()
                .map_err(|_| AuthError::Unavailable)?;
            let login = logins.get(ds).ok_or(AuthError::UnauthorizedReason(
                "authentication state is unknown or expired",
            ))?;
            if login.expires <= current
                || login.desktop_flow.is_none()
                || !same_secret(&binding, &login.binding)
            {
                return Err(AuthError::UnauthorizedReason(
                    "authentication login cookie does not match state binding",
                ));
            }
            Some((ds.to_owned(), binding))
        } else {
            None
        };
        let username = super::local::validate_username(&req.username)?.to_owned();
        if req.password.is_empty() || req.password.len() > 256 || req.password.contains('\0') {
            return Err(AuthError::InvalidRequest);
        }
        let permit = tokio::time::timeout(
            VERIFY_ACQUIRE_TIMEOUT,
            local.verify_semaphore.clone().acquire_owned(),
        )
        .await
        .map_err(|_| AuthError::TooManyRequests(1))?
        .map_err(|_| AuthError::Unavailable)?;
        let store = local.store.clone();
        let account = tokio::task::spawn_blocking(move || store.load_local_account())
            .await
            .map_err(|_| AuthError::Unavailable)?
            .map_err(|_| AuthError::UnavailableReason("local account read failed"))?;
        let (candidate_hash, matched_account, fixed_slot) = match account {
            Some(acc) if acc.username == username => (acc.password_hash.clone(), Some(acc), true),
            _ => (local.dummy_hash.clone(), None, false),
        };
        let throttle_key = format!("user:{username}");
        let guard = local.login_begin(&throttle_key, fixed_slot)?;
        let password = req.password;
        let min_params = local.params;
        let verified = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            super::local::verify_password(&password, &candidate_hash, min_params)
        })
        .await
        .map_err(|_| AuthError::Unavailable)?;
        let Some(account) = matched_account.filter(|_| verified) else {
            guard.finish(false);
            return Err(AuthError::InvalidCredentials);
        };
        let auth_bg = auth.clone();
        let issued = tokio::task::spawn_blocking(move || {
            auth_bg.issue_local(
                account.subject,
                account.display_name,
                account.credential_version,
            )
        })
        .await
        .map_err(|_| AuthError::Unavailable)?;
        let (token, principal) = match issued {
            Ok(pair) => {
                guard.finish(true);
                pair
            }
            Err(e) => {
                guard.finish(false);
                return Err(e);
            }
        };
        if let Some((ds, binding)) = desktop_binding {
            let current = now()?;
            let pending = {
                let mut logins = auth
                    .inner
                    .pending
                    .lock()
                    .map_err(|_| AuthError::Unavailable)?;
                let login = logins.get(&ds).ok_or(AuthError::Unauthorized)?;
                if login.expires <= current || !same_secret(&binding, &login.binding) {
                    return Err(AuthError::Unauthorized);
                }
                logins.remove(&ds).ok_or(AuthError::Unauthorized)?
            };
            let flow = pending.desktop_flow.ok_or(AuthError::Unauthorized)?;
            let desktop_code = CsrfToken::new_random().secret().to_owned();
            {
                let mut codes = auth
                    .inner
                    .desktop_codes
                    .lock()
                    .map_err(|_| AuthError::Unavailable)?;
                codes.retain(|_, item| item.expires > current);
                if codes.len() >= MAX_PENDING {
                    return Err(AuthError::Unavailable);
                }
                codes.insert(
                    desktop_code.clone(),
                    DesktopAuthCode {
                        redirect_uri: flow.redirect_uri.clone(),
                        code_challenge: flow.code_challenge,
                        token,
                        expires: current
                            .checked_add(DESKTOP_CODE_TTL_SECONDS)
                            .ok_or(AuthError::Unavailable)?,
                    },
                );
            }
            let desktop_redirect = append_query_params(
                &flow.redirect_uri,
                &[("code", &desktop_code), ("state", &flow.state)],
            )?;
            let mut response = Json(json!({
                "authenticated": true,
                "principal": principal,
                "desktop_redirect": desktop_redirect,
            }))
            .into_response();
            add_cookie(&mut response, &auth, LOGIN_COOKIE, "", "/api/auth", 0)?;
            secure_response(&mut response);
            return Ok(response);
        }
        let mut response =
            Json(json!({"authenticated": true, "principal": principal})).into_response();
        add_cookie(
            &mut response,
            &auth,
            SESSION_COOKIE,
            &token,
            "/",
            COOKIE_RETENTION_SECONDS,
        )?;
        secure_response(&mut response);
        Ok(response)
    }
}

async fn local_password(
    State(auth): State<Auth>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, AuthError> {
    #[cfg(not(feature = "storage-sqlite"))]
    {
        let _ = (auth, headers, body);
        Err(AuthError::NotFound)
    }
    #[cfg(feature = "storage-sqlite")]
    {
        let Some(local) = &auth.inner.local else {
            return Err(AuthError::NotFound);
        };
        auth.check_origin(&headers)?;
        let principal = auth.authenticate(&headers)?;
        let req: LocalPasswordChangeRequest = read_local_json(&headers, body).await?;
        super::local::validate_password(&req.new_password)?;
        if req.current_password.is_empty()
            || req.current_password.len() > 256
            || req.current_password.contains('\0')
        {
            return Err(AuthError::InvalidRequest);
        }
        let guard = local.password_begin(&principal.owner)?;
        let permit = tokio::time::timeout(
            VERIFY_ACQUIRE_TIMEOUT,
            local.verify_semaphore.clone().acquire_owned(),
        )
        .await
        .map_err(|_| AuthError::TooManyRequests(1))?
        .map_err(|_| AuthError::Unavailable)?;
        let store = local.store.clone();
        let current_pw = req.current_password;
        let new_pw = req.new_password;
        let params = local.params;
        let owner_id = principal.owner.clone();
        let auth_bg = auth.clone();
        let outcome = tokio::task::spawn_blocking(
            move || -> Result<(String, super::Principal), AuthError> {
                let _permit = permit;
                let account = store
                    .load_local_account()
                    .map_err(|_| AuthError::UnavailableReason("local account read failed"))?
                    .ok_or(AuthError::Unauthorized)?;
                let expected_owner = super::session::owner(
                    &crate::instance::store::local_issuer(store.installation_id()),
                    &account.subject,
                )?;
                if owner_id != expected_owner {
                    return Err(AuthError::AccessDenied);
                }
                if !super::local::verify_password(&current_pw, &account.password_hash, params) {
                    return Err(AuthError::InvalidCredentials);
                }
                let new_hash = super::local::hash_password(&new_pw, params)?;
                let now_ms = i64::try_from(now()?.saturating_mul(1000))
                    .map_err(|_| AuthError::Unavailable)?;
                let updated = store
                    .change_local_password(&owner_id, account.credential_version, &new_hash, now_ms)
                    .map_err(|e| {
                        if e.code == "credential_version_conflict" {
                            AuthError::Unauthorized
                        } else {
                            AuthError::UnavailableReason("local password update failed")
                        }
                    })?;
                auth_bg.issue_local(
                    updated.subject,
                    updated.display_name,
                    updated.credential_version,
                )
            },
        )
        .await
        .map_err(|_| AuthError::Unavailable)?;
        let (token, fresh_principal) = match outcome {
            Ok(pair) => {
                guard.finish(true);
                pair
            }
            Err(e) => {
                let is_denied = matches!(e, AuthError::AccessDenied);
                guard.finish(is_denied);
                return Err(e);
            }
        };
        let mut response =
            Json(json!({"authenticated": true, "principal": fresh_principal})).into_response();
        add_cookie(
            &mut response,
            &auth,
            SESSION_COOKIE,
            &token,
            "/",
            COOKIE_RETENTION_SECONDS,
        )?;
        secure_response(&mut response);
        Ok(response)
    }
}
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct LoginQuery {
    login_hint: Option<String>,
    return_origin: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DesktopLoginQuery {
    redirect_uri: String,
    code_challenge: String,
    code_challenge_method: String,
    state: String,
    login_hint: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DesktopExchangeRequest {
    code: String,
    code_verifier: String,
    redirect_uri: String,
}
const DESKTOP_CODE_TTL_SECONDS: u64 = 60;

fn validate_desktop_loopback_redirect(raw: &str) -> Result<url::Url, AuthError> {
    if raw.is_empty() || raw.len() > 512 || raw.chars().any(char::is_control) {
        return Err(AuthError::InvalidRequest);
    }
    let parsed = url::Url::parse(raw).map_err(|_| AuthError::InvalidRequest)?;
    if parsed.scheme() != "http"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.fragment().is_some()
    {
        return Err(AuthError::InvalidRequest);
    }
    let port = parsed.port().ok_or(AuthError::InvalidRequest)?;
    if port == 0 {
        return Err(AuthError::InvalidRequest);
    }
    let is_loopback = matches!(
        parsed.host(),
        Some(url::Host::Ipv4(ip)) if ip.is_loopback()
    ) || matches!(
        parsed.host(),
        Some(url::Host::Ipv6(ip)) if ip.is_loopback()
    );
    if !is_loopback {
        return Err(AuthError::InvalidRequest);
    }
    Ok(parsed)
}

fn is_valid_pkce_token(value: &str) -> bool {
    (43..=128).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~'))
}

fn pkce_s256_challenge(verifier: &str) -> String {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use sha2::{Digest, Sha256};
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

fn append_query_params(base: &str, params: &[(&str, &str)]) -> Result<String, AuthError> {
    let mut url = url::Url::parse(base).map_err(|_| AuthError::Unavailable)?;
    {
        let mut pairs = url.query_pairs_mut();
        for (k, v) in params {
            pairs.append_pair(k, v);
        }
    }
    Ok(url.into())
}
#[derive(Deserialize)]
struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
    /// RFC 9207 authorization response issuer identifier.
    iss: Option<String>,
}
/// OAuth/OIDC error codes that may be echoed to the login page. Anything else
/// (including `error_description`) is collapsed so IdP text never reaches HTML.
const DISPLAYABLE_ERRORS: &[&str] = &[
    "access_denied",
    "login_required",
    "consent_required",
    "interaction_required",
    "account_selection_required",
    "invalid_request",
    "invalid_scope",
    "unauthorized_client",
    "unsupported_response_type",
    "server_error",
    "temporarily_unavailable",
];
async fn login(
    State(auth): State<Auth>,
    query: Result<Query<LoginQuery>, QueryRejection>,
) -> Result<Response, AuthError> {
    if auth.is_local() {
        return Err(AuthError::NotFound);
    }
    let Query(query) = query.map_err(|_| AuthError::InvalidRequest)?;
    if query
        .login_hint
        .as_ref()
        .is_some_and(|hint| hint.len() > 256 || hint.chars().any(char::is_control))
    {
        return Err(AuthError::InvalidRequest);
    }
    let return_origin = match query.return_origin {
        Some(origin) => {
            if !auth.is_origin_allowed(&origin) {
                return Err(AuthError::Forbidden);
            }
            Some(origin)
        }
        None => None,
    };
    let client = auth.oauth_client()?;
    let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
    let nonce = CsrfToken::new_random().secret().to_owned();
    let binding = CsrfToken::new_random().secret().to_owned();
    let mut request = client
        .authorize_url(CsrfToken::new_random)
        .add_scopes(auth.inner.config.scopes.iter().cloned().map(Scope::new))
        .set_pkce_challenge(challenge)
        .add_extra_param("nonce", nonce.clone());
    if let Some(hint) = query.login_hint {
        request = request.add_extra_param("login_hint", hint);
    }
    let (url, state) = request.url();
    #[cfg(feature = "storage-sqlite")]
    let started_policy_revision = if let Some(store) = auth.inner.oidc_store.clone() {
        tokio::task::spawn_blocking(move || store.active_oidc_group_policy())
            .await
            .map_err(|_| AuthError::Unavailable)?
            .map_err(|_| AuthError::UnavailableReason("oidc policy lookup failed"))?
            .map(|p| p.revision)
    } else {
        None
    };
    let current = now()?;
    {
        let mut pending = auth
            .inner
            .pending
            .lock()
            .map_err(|_| AuthError::Unavailable)?;
        pending.retain(|_, login| login.expires > current);
        if pending.len() >= MAX_PENDING {
            return Err(AuthError::Unavailable);
        }
        pending.insert(
            state.secret().to_owned(),
            PendingLogin {
                verifier: verifier.secret().to_owned(),
                nonce,
                binding: binding.clone(),
                return_origin,
                desktop_flow: None,
                expires: current.checked_add(300).ok_or(AuthError::Unavailable)?,
                #[cfg(feature = "storage-sqlite")]
                test_candidate: None,
                #[cfg(feature = "storage-sqlite")]
                started_policy_revision,
            },
        );
    }
    let mut response = Redirect::temporary(url.as_str()).into_response();
    add_cookie(
        &mut response,
        &auth,
        LOGIN_COOKIE,
        &binding,
        "/api/auth",
        300,
    )?;
    secure_response(&mut response);
    Ok(response)
}
async fn desktop_login(
    State(auth): State<Auth>,
    query: Result<Query<DesktopLoginQuery>, QueryRejection>,
) -> Result<Response, AuthError> {
    let Query(query) = query.map_err(|_| AuthError::InvalidRequest)?;
    if query
        .login_hint
        .as_ref()
        .is_some_and(|hint| hint.len() > 256 || hint.chars().any(char::is_control))
    {
        return Err(AuthError::InvalidRequest);
    }
    if query.code_challenge_method != "S256"
        || !is_valid_pkce_token(&query.code_challenge)
        || query.state.is_empty()
        || query.state.len() > 512
        || query.state.chars().any(char::is_control)
    {
        return Err(AuthError::InvalidRequest);
    }
    let redirect_url = validate_desktop_loopback_redirect(&query.redirect_uri)?;
    if auth.is_local() {
        let server_state = CsrfToken::new_random().secret().to_owned();
        let binding = CsrfToken::new_random().secret().to_owned();
        let current = now()?;
        {
            let mut pending = auth
                .inner
                .pending
                .lock()
                .map_err(|_| AuthError::Unavailable)?;
            pending.retain(|_, login| login.expires > current);
            if pending.len() >= MAX_PENDING {
                return Err(AuthError::Unavailable);
            }
            pending.insert(
                server_state.clone(),
                PendingLogin {
                    verifier: String::new(),
                    nonce: String::new(),
                    binding: binding.clone(),
                    return_origin: None,
                    desktop_flow: Some(DesktopPendingFlow {
                        redirect_uri: redirect_url.to_string(),
                        code_challenge: query.code_challenge,
                        state: query.state,
                    }),
                    expires: current.checked_add(300).ok_or(AuthError::Unavailable)?,
                    #[cfg(feature = "storage-sqlite")]
                    test_candidate: None,
                    #[cfg(feature = "storage-sqlite")]
                    started_policy_revision: None,
                },
            );
        }
        let target = format!("/login?desktop_state={server_state}");
        let mut response = Redirect::temporary(&target).into_response();
        add_cookie(
            &mut response,
            &auth,
            LOGIN_COOKIE,
            &binding,
            "/api/auth",
            300,
        )?;
        secure_response(&mut response);
        return Ok(response);
    }
    let client = auth.oauth_client()?;
    let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
    let nonce = CsrfToken::new_random().secret().to_owned();
    let binding = CsrfToken::new_random().secret().to_owned();
    let mut request = client
        .authorize_url(CsrfToken::new_random)
        .add_scopes(auth.inner.config.scopes.iter().cloned().map(Scope::new))
        .set_pkce_challenge(challenge)
        .add_extra_param("nonce", nonce.clone());
    if let Some(hint) = query.login_hint {
        request = request.add_extra_param("login_hint", hint);
    }
    let (url, state) = request.url();
    #[cfg(feature = "storage-sqlite")]
    let started_policy_revision = if let Some(store) = auth.inner.oidc_store.clone() {
        tokio::task::spawn_blocking(move || store.active_oidc_group_policy())
            .await
            .map_err(|_| AuthError::Unavailable)?
            .map_err(|_| AuthError::UnavailableReason("oidc policy lookup failed"))?
            .map(|p| p.revision)
    } else {
        None
    };
    let current = now()?;
    {
        let mut pending = auth
            .inner
            .pending
            .lock()
            .map_err(|_| AuthError::Unavailable)?;
        pending.retain(|_, login| login.expires > current);
        if pending.len() >= MAX_PENDING {
            return Err(AuthError::Unavailable);
        }
        pending.insert(
            state.secret().to_owned(),
            PendingLogin {
                verifier: verifier.secret().to_owned(),
                nonce,
                binding: binding.clone(),
                return_origin: None,
                desktop_flow: Some(DesktopPendingFlow {
                    redirect_uri: redirect_url.to_string(),
                    code_challenge: query.code_challenge,
                    state: query.state,
                }),
                expires: current.checked_add(300).ok_or(AuthError::Unavailable)?,
                #[cfg(feature = "storage-sqlite")]
                test_candidate: None,
                #[cfg(feature = "storage-sqlite")]
                started_policy_revision,
            },
        );
    }
    let mut response = Redirect::temporary(url.as_str()).into_response();
    add_cookie(
        &mut response,
        &auth,
        LOGIN_COOKIE,
        &binding,
        "/api/auth",
        300,
    )?;
    secure_response(&mut response);
    Ok(response)
}

async fn desktop_exchange(
    State(auth): State<Auth>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, AuthError> {
    let mut types = headers.get_all(header::CONTENT_TYPE).iter();
    let is_json = types
        .next()
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"));
    if !is_json || types.next().is_some() {
        return Err(AuthError::UnsupportedMediaType);
    }
    if body.len() > MAX_LOCAL_BODY_BYTES {
        return Err(AuthError::InvalidRequest);
    }
    let req: DesktopExchangeRequest =
        serde_json::from_slice(&body).map_err(|_| AuthError::InvalidRequest)?;
    if req.code.is_empty()
        || req.code.len() > 512
        || !is_valid_pkce_token(&req.code_verifier)
        || req.redirect_uri.is_empty()
        || req.redirect_uri.len() > 512
    {
        return Err(AuthError::InvalidRequest);
    }
    let normalized_redirect = validate_desktop_loopback_redirect(&req.redirect_uri)?.to_string();
    let current = now()?;
    let entry = {
        let mut codes = auth
            .inner
            .desktop_codes
            .lock()
            .map_err(|_| AuthError::Unavailable)?;
        codes.retain(|_, item| item.expires > current);
        codes.remove(&req.code).ok_or(AuthError::Unauthorized)?
    };
    if entry.expires <= current || entry.redirect_uri != normalized_redirect {
        return Err(AuthError::Unauthorized);
    }
    let computed_challenge = pkce_s256_challenge(&req.code_verifier);
    if !same_secret(&computed_challenge, &entry.code_challenge) {
        return Err(AuthError::Unauthorized);
    }
    let mut bearer_headers = HeaderMap::new();
    let header_val = HeaderValue::from_str(&format!("Bearer {}", entry.token))
        .map_err(|_| AuthError::Unavailable)?;
    bearer_headers.insert(header::AUTHORIZATION, header_val);
    let payload = if auth.is_local() || auth.is_managed_oidc() {
        let auth_bg = auth.clone();
        let (principal, effective_role) =
            tokio::task::spawn_blocking(move || auth_bg.authenticate_with_role(&bearer_headers))
                .await
                .map_err(|_| AuthError::Unavailable)??;
        json!({
            "access_token": entry.token,
            "token_type": "Bearer",
            "principal": principal,
            "effective_role": effective_role,
        })
    } else {
        let principal = auth.authenticate(&bearer_headers)?;
        json!({
            "access_token": entry.token,
            "token_type": "Bearer",
            "principal": principal,
        })
    };
    let mut response = Json(payload).into_response();
    secure_response(&mut response);
    Ok(response)
}

async fn callback(
    State(auth): State<Auth>,
    headers: HeaderMap,
    query: Result<Query<CallbackQuery>, QueryRejection>,
) -> Result<Response, AuthError> {
    if auth.is_local() {
        return Err(AuthError::NotFound);
    }
    let Query(query) = query.map_err(|_| AuthError::InvalidRequest)?;
    // Mix-up defence (RFC 9207): a present issuer must match exactly, also on
    // error responses; providers advertising support must send it.
    match &query.iss {
        Some(iss) if *iss != auth.inner.config.issuer => {
            return Err(AuthError::UnauthorizedReason(
                "authentication callback issuer does not match configured issuer",
            ));
        }
        None if auth.inner.endpoints.require_callback_iss => {
            return Err(AuthError::UnauthorizedReason(
                "authentication callback is missing required issuer",
            ));
        }
        _ => {}
    }
    // Both success and provider errors must belong to this browser's live login.
    // Reject ambiguous responses before consuming state or changing cookies.
    if query.code.is_some() == query.error.is_some()
        || query
            .code
            .as_ref()
            .is_some_and(|code| code.is_empty() || code.len() > 4096)
    {
        return Err(AuthError::Unauthorized);
    }
    let state = query.state.ok_or(AuthError::UnauthorizedReason(
        "authentication callback is missing state",
    ))?;
    if state.is_empty() || state.len() > 512 {
        return Err(AuthError::Unauthorized);
    }
    let binding = cookie(&headers, LOGIN_COOKIE)?.ok_or(AuthError::UnauthorizedReason(
        "authentication login cookie is missing or expired",
    ))?;
    let pending = {
        let current = now()?;
        let mut logins = auth
            .inner
            .pending
            .lock()
            .map_err(|_| AuthError::Unavailable)?;
        let login = logins.get(&state).ok_or(AuthError::UnauthorizedReason(
            "authentication state is unknown or expired",
        ))?;
        if login.expires <= current {
            return Err(AuthError::UnauthorizedReason(
                "authentication login state expired",
            ));
        }
        if !same_secret(&binding, &login.binding) {
            return Err(AuthError::UnauthorizedReason(
                "authentication login cookie does not match state binding",
            ));
        }
        // Consume success and error callbacks once under the same lock, before
        // exchanging a code or redirecting. Concurrent replays cannot both win.
        logins.remove(&state).ok_or(AuthError::Unauthorized)?
    };
    if let Some(error) = &query.error {
        let reason = if DISPLAYABLE_ERRORS.contains(&error.as_str()) {
            error.as_str()
        } else {
            "authentication_failed"
        };
        let target = if let Some(flow) = &pending.desktop_flow {
            append_query_params(
                &flow.redirect_uri,
                &[("error", reason), ("state", &flow.state)],
            )?
        } else {
            match pending.return_origin.as_deref() {
                Some(origin) => format!("{origin}/login?auth_error={reason}"),
                None => format!("/login?auth_error={reason}"),
            }
        };
        let mut response = Redirect::to(&target).into_response();
        add_cookie(&mut response, &auth, LOGIN_COOKIE, "", "/api/auth", 0)?;
        secure_response(&mut response);
        return Ok(response);
    }
    let code = query.code.ok_or(AuthError::Unauthorized)?;
    // Admission: any identity whose ID Token verifies is a user; isolation is
    // by owner = H(issuer, sub) downstream, not by an allowlist here.
    let identity = auth
        .exchange(code, pending.verifier, &pending.nonce)
        .await?;
    #[cfg(feature = "storage-sqlite")]
    if let Some(candidate) = pending.test_candidate {
        // Draft policy test login produces evidence only: never issues a session cookie
        // or modifies any existing login grant. Always clear LOGIN_COOKIE on completion.
        let fail_clear = |err: AuthError| -> Result<Response, AuthError> {
            let mut resp = err.into_response();
            add_cookie(&mut resp, &auth, LOGIN_COOKIE, "", "/api/auth", 0)?;
            secure_response(&mut resp);
            Ok(resp)
        };
        if candidate.issuer != auth.inner.config.issuer {
            return fail_clear(AuthError::AccessDenied);
        }
        let store = auth.inner.oidc_store.clone().ok_or(AuthError::NotFound)?;
        let matched_group = match super::groups::evaluate_groups(
            &identity.raw_claims,
            &candidate.claim_name,
            &candidate.admin_groups,
        ) {
            super::groups::GroupEvaluation::Admin { matched_group } => matched_group,
            super::groups::GroupEvaluation::PersonalOnly { .. } => {
                return fail_clear(AuthError::AccessDenied);
            }
        };
        let evidence_id = uuid::Uuid::new_v4();
        let owner_id = super::session::owner(&auth.inner.config.issuer, &identity.subject)?;
        let now_ms =
            i64::try_from(now()?.saturating_mul(1000)).map_err(|_| AuthError::Unavailable)?;
        let expires_ms = now_ms.saturating_add(300_000);
        let issuer = auth.inner.config.issuer.clone();
        let subject = identity.subject;
        let claim_name = candidate.claim_name;
        let admin_groups_json = candidate.admin_groups_json;
        let base_rev = pending.started_policy_revision;
        let matched_group_bg = matched_group.clone();
        let saved = tokio::task::spawn_blocking(move || {
            store.record_oidc_test_evidence(
                evidence_id,
                &issuer,
                &subject,
                &owner_id,
                &claim_name,
                &admin_groups_json,
                &matched_group_bg,
                base_rev,
                now_ms,
                expires_ms,
            )
        })
        .await
        .map_err(|_| AuthError::Unavailable)?;
        if let Err(e) = saved {
            return fail_clear(if e.code == "policy_revision_changed" {
                AuthError::UnauthorizedReason(
                    "authentication policy changed during test sign-in; retry",
                )
            } else {
                AuthError::UnavailableReason("oidc test evidence write failed")
            });
        }
        let mut response = Json(json!({
            "verified": true,
            "evidence_id": evidence_id,
            "matched_group": matched_group,
            "expires_at_ms": expires_ms,
        }))
        .into_response();
        add_cookie(&mut response, &auth, LOGIN_COOKIE, "", "/api/auth", 0)?;
        secure_response(&mut response);
        return Ok(response);
    }
    #[cfg(feature = "storage-sqlite")]
    let token = if auth.is_managed_oidc() {
        let auth_bg = auth.clone();
        let expected_rev = pending.started_policy_revision;
        tokio::task::spawn_blocking(move || auth_bg.issue_identity(identity, expected_rev))
            .await
            .map_err(|_| AuthError::Unavailable)??
    } else {
        auth.issue_identity(identity, pending.started_policy_revision)?
    };
    #[cfg(not(feature = "storage-sqlite"))]
    let token = auth.issue_identity(identity, None)?;
    if let Some(flow) = pending.desktop_flow {
        let desktop_code = CsrfToken::new_random().secret().to_owned();
        let current = now()?;
        {
            let mut codes = auth
                .inner
                .desktop_codes
                .lock()
                .map_err(|_| AuthError::Unavailable)?;
            codes.retain(|_, item| item.expires > current);
            if codes.len() >= MAX_PENDING {
                return Err(AuthError::Unavailable);
            }
            codes.insert(
                desktop_code.clone(),
                DesktopAuthCode {
                    redirect_uri: flow.redirect_uri.clone(),
                    code_challenge: flow.code_challenge,
                    token,
                    expires: current
                        .checked_add(DESKTOP_CODE_TTL_SECONDS)
                        .ok_or(AuthError::Unavailable)?,
                },
            );
        }
        let target = append_query_params(
            &flow.redirect_uri,
            &[("code", &desktop_code), ("state", &flow.state)],
        )?;
        let mut response = Redirect::to(&target).into_response();
        add_cookie(&mut response, &auth, LOGIN_COOKIE, "", "/api/auth", 0)?;
        secure_response(&mut response);
        return Ok(response);
    }
    let success_target = match pending.return_origin.as_deref() {
        Some(origin) => format!("{origin}{}", auth.inner.config.post_login_redirect),
        None => auth.inner.config.post_login_redirect.clone(),
    };
    let mut response = Redirect::to(&success_target).into_response();
    add_cookie(
        &mut response,
        &auth,
        SESSION_COOKIE,
        &token,
        "/",
        COOKIE_RETENTION_SECONDS,
    )?;
    add_cookie(&mut response, &auth, LOGIN_COOKIE, "", "/api/auth", 0)?;
    secure_response(&mut response);
    Ok(response)
}
async fn logout(State(auth): State<Auth>, headers: HeaderMap) -> Result<Response, AuthError> {
    auth.check_origin(&headers)?;
    // Missing/expired credentials still allow cookie cleanup, but a live token
    // is revoked before reporting success so existing sockets stop being valid.
    let id_token = if auth.is_local() || auth.is_managed_oidc() {
        let auth_bg = auth.clone();
        let headers_bg = headers.clone();
        tokio::task::spawn_blocking(move || match auth_bg.authenticate(&headers_bg) {
            Ok(principal) => {
                auth_bg.revoke(&principal)?;
                Ok(auth_bg.take_id_token(&principal))
            }
            Err(AuthError::Unauthorized | AuthError::UnauthorizedReason(_)) => Ok(None),
            Err(error) => Err(error),
        })
        .await
        .map_err(|_| AuthError::Unavailable)??
    } else {
        match auth.authenticate(&headers) {
            Ok(principal) => {
                auth.revoke(&principal)?;
                auth.take_id_token(&principal)
            }
            Err(AuthError::Unauthorized | AuthError::UnauthorizedReason(_)) => None,
            Err(error) => return Err(error),
        }
    };
    // RP-Initiated Logout: the browser must visit the IdP so its SSO session
    // cookie is cleared; otherwise the next login silently signs back in.
    let dev_post_logout = {
        #[cfg(feature = "dev")]
        {
            if auth.inner.provider.is_some() {
                headers
                    .get(header::ORIGIN)
                    .and_then(|value| value.to_str().ok())
                    .filter(|origin| auth.is_cross_origin_allowed(origin))
                    .map(|origin| format!("{origin}/login"))
            } else {
                None
            }
        }
        #[cfg(not(feature = "dev"))]
        {
            None::<String>
        }
    };
    let mut response = match end_session_url_with_target(
        &auth,
        id_token.as_deref(),
        dev_post_logout.as_deref(),
    )? {
        Some(redirect) => Json(json!({ "redirect": redirect })).into_response(),
        None => StatusCode::NO_CONTENT.into_response(),
    };
    add_cookie(&mut response, &auth, SESSION_COOKIE, "", "/", 0)?;
    add_cookie(&mut response, &auth, LOGIN_COOKIE, "", "/api/auth", 0)?;
    secure_response(&mut response);
    Ok(response)
}
async fn session(State(auth): State<Auth>, headers: HeaderMap) -> Result<Response, AuthError> {
    let dev_oidc = auth.is_dev_oidc();
    let payload = if dev_oidc {
        let principal = match auth.authenticate(&headers) {
            Ok(principal) => principal,
            Err(error @ (AuthError::Unauthorized | AuthError::UnauthorizedReason(_))) => {
                let mut response = (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({
                        "authenticated": false,
                        "dev_oidc": true,
                        "error": {
                            "code": "unauthenticated",
                            "message": error.to_string(),
                            "retryable": false
                        }
                    })),
                )
                    .into_response();
                secure_response(&mut response);
                return Ok(response);
            }
            Err(error) => return Err(error),
        };
        json!({"authenticated":true,"dev_oidc":true,"principal":principal})
    } else if auth.is_local() || auth.is_managed_oidc() {
        let auth_bg = auth.clone();
        let headers_bg = headers.clone();
        let (principal, effective_role) =
            tokio::task::spawn_blocking(move || auth_bg.authenticate_with_role(&headers_bg))
                .await
                .map_err(|_| AuthError::Unavailable)??;
        json!({"authenticated":true,"principal":principal,"effective_role":effective_role})
    } else {
        let principal = auth.authenticate(&headers)?;
        json!({"authenticated":true,"principal":principal})
    };
    let mut response = Json(payload).into_response();
    if bearer_token(&headers)?.is_none() {
        let token = cookie(&headers, SESSION_COOKIE)?.ok_or(AuthError::Unauthorized)?;
        add_cookie(
            &mut response,
            &auth,
            SESSION_COOKIE,
            &token,
            "/",
            COOKIE_RETENTION_SECONDS,
        )?;
    }
    secure_response(&mut response);
    Ok(response)
}
fn end_session_url_with_target(
    auth: &Auth,
    id_token: Option<&str>,
    override_post_logout_redirect_uri: Option<&str>,
) -> Result<Option<String>, AuthError> {
    let Some(endpoint) = &auth.inner.endpoints.end_session else {
        return Ok(None);
    };
    let config = &auth.inner.config;
    let mut url = url::Url::parse(endpoint).map_err(|_| AuthError::Configuration)?;
    {
        let mut query = url.query_pairs_mut();
        if let Some(token) = id_token {
            query.append_pair("id_token_hint", token);
        }
        if let Some(target) =
            override_post_logout_redirect_uri.or(config.post_logout_redirect_uri.as_deref())
        {
            query.append_pair("post_logout_redirect_uri", target);
        }
        query.append_pair("client_id", &config.client_id);
    }
    Ok(Some(url.into()))
}
#[cfg(feature = "storage-sqlite")]
pub(crate) fn issue_local_session_cookie(
    auth: &Auth,
    account: &crate::instance::store::LocalAccountRecord,
) -> Result<HeaderValue, AuthError> {
    let (token, _principal) = auth.issue_local(
        account.subject.clone(),
        account.display_name.clone(),
        account.credential_version,
    )?;
    let mut resp = StatusCode::NO_CONTENT.into_response();
    add_cookie(
        &mut resp,
        auth,
        SESSION_COOKIE,
        &token,
        "/",
        COOKIE_RETENTION_SECONDS,
    )?;
    resp.headers()
        .get(header::SET_COOKIE)
        .cloned()
        .ok_or(AuthError::Unavailable)
}

#[cfg(feature = "storage-sqlite")]
pub(crate) fn begin_draft_oidc_test(
    auth: &Auth,
    candidate: super::groups::OidcPolicyCandidate,
) -> Result<(String, HeaderValue), AuthError> {
    begin_oidc_policy_test(auth, candidate, None)
}

#[cfg(feature = "storage-sqlite")]
pub(crate) fn begin_oidc_policy_test(
    auth: &Auth,
    candidate: super::groups::OidcPolicyCandidate,
    base_policy_revision: Option<i64>,
) -> Result<(String, HeaderValue), AuthError> {
    let client = auth.oauth_client()?;
    let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
    let nonce = CsrfToken::new_random().secret().to_owned();
    let binding = CsrfToken::new_random().secret().to_owned();
    let (url, state) = client
        .authorize_url(CsrfToken::new_random)
        .add_scopes(auth.inner.config.scopes.iter().cloned().map(Scope::new))
        .set_pkce_challenge(challenge)
        .add_extra_param("nonce", nonce.clone())
        .url();
    let current = now()?;
    {
        let mut pending = auth
            .inner
            .pending
            .lock()
            .map_err(|_| AuthError::Unavailable)?;
        pending.retain(|_, login| login.expires > current);
        if pending.len() >= MAX_PENDING {
            return Err(AuthError::Unavailable);
        }
        pending.insert(
            state.secret().to_owned(),
            PendingLogin {
                verifier: verifier.secret().to_owned(),
                nonce,
                binding: binding.clone(),
                return_origin: None,
                desktop_flow: None,
                expires: current.saturating_add(300),
                test_candidate: Some(candidate),
                started_policy_revision: base_policy_revision,
            },
        );
    }
    let mut resp = StatusCode::NO_CONTENT.into_response();
    add_cookie(&mut resp, auth, LOGIN_COOKIE, &binding, "/api/auth", 300)?;
    let set_cookie = resp
        .headers()
        .get(header::SET_COOKIE)
        .cloned()
        .ok_or(AuthError::Unavailable)?;
    Ok((url.to_string(), set_cookie))
}

fn add_cookie(
    response: &mut Response,
    auth: &Auth,
    name: &str,
    value: &str,
    path: &str,
    lifetime: u64,
) -> Result<(), AuthError> {
    let cross_origin_session = name == SESSION_COOKIE
        && auth.inner.config.cookie_secure
        && auth.has_cross_origin_allowed_origin();
    let same_site = if cross_origin_session { "None" } else { "Lax" };
    let secure = if auth.inner.config.cookie_secure {
        "; Secure"
    } else {
        ""
    };
    let value = format!(
        "{name}={value}; Path={path}; Max-Age={lifetime}; HttpOnly; SameSite={same_site}{secure}"
    );
    response.headers_mut().append(
        header::SET_COOKIE,
        HeaderValue::from_str(&value).map_err(|_| AuthError::Unavailable)?,
    );
    Ok(())
}
fn secure_response(response: &mut Response) {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
}
