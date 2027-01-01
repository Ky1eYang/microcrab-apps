//! Application JWTs bind a verified identity to a revocable browser login.
use super::{Auth, AuthError, SESSION_COOKIE, cookie, now, oauth::Identity};
use axum::http::HeaderMap;
use jwt_simple::prelude::{HS256Key, MACLike};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashSet},
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
};

pub(super) const COOKIE_RETENTION_SECONDS: u64 = 400 * 24 * 3600;
const PERSISTENT_BROWSER_LOGIN: &str = "persistent-browser-v1";
// Preserve the existing numeric Principal field used by native route and UI gates.
const PERSISTENT_PRINCIPAL_EXPIRY: u64 = 253_402_300_799;

#[derive(Default)]
pub(super) struct BrowserSessions {
    wal_path: Option<PathBuf>,
    active: HashSet<uuid::Uuid>,
}

impl BrowserSessions {
    fn load(data: &Path) -> Result<Self, AuthError> {
        let legacy_path = data.join("browser-sessions.json");
        let mut active: HashSet<uuid::Uuid> = match File::open(&legacy_path) {
            Ok(mut file) => {
                let mut bytes = Vec::new();
                file.read_to_end(&mut bytes).map_err(|_| {
                    AuthError::UnavailableReason("browser login storage read failed")
                })?;
                let legacy: BTreeSet<uuid::Uuid> = serde_json::from_slice(&bytes)
                    .map_err(|_| AuthError::UnavailableReason("invalid browser login storage"))?;
                legacy.into_iter().collect()
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => HashSet::new(),
            Err(_) => {
                return Err(AuthError::UnavailableReason(
                    "browser login storage open failed",
                ));
            }
        };
        let wal_path = data.join("browser-sessions.wal");
        for (id, present) in crate::wal::read_frames::<(uuid::Uuid, bool)>(&wal_path)
            .map_err(|_| AuthError::UnavailableReason("invalid browser login WAL"))?
        {
            if present {
                active.insert(id);
            } else {
                active.remove(&id);
            }
        }
        Ok(Self {
            wal_path: Some(wal_path),
            active,
        })
    }

    fn update(&mut self, id: uuid::Uuid, active: bool) -> Result<(), AuthError> {
        if let Some(wal_path) = &self.wal_path {
            crate::wal::append_frame(wal_path, &(id, active))
                .map_err(|_| AuthError::UnavailableReason("browser login storage write failed"))?;
        }
        if active {
            self.active.insert(id);
        } else {
            self.active.remove(&id);
        }
        Ok(())
    }
}

#[derive(Clone, Serialize)]
pub struct Principal {
    pub owner: String,
    pub subject: String,
    pub display_name: String,
    pub expires_at: u64,
    #[serde(skip_serializing)]
    pub jti: String,
    #[serde(skip_serializing)]
    generation: String,
}
#[derive(Serialize, Deserialize)]
struct Claims {
    iss: String,
    aud: String,
    sub: String,
    provider_issuer: String,
    owner: String,
    name: String,
    iat: u64,
    nbf: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exp: Option<u64>,
    jti: String,
    generation: String,
}
impl Auth {
    pub(crate) fn load_browser_sessions(&self, data: &Path) -> Result<(), AuthError> {
        *self
            .inner
            .browser_sessions
            .lock()
            .map_err(|_| AuthError::Unavailable)? = BrowserSessions::load(data)?;
        Ok(())
    }

    pub fn authenticate(&self, headers: &HeaderMap) -> Result<Principal, AuthError> {
        let (principal, role) = self.authenticate_principal_and_role(headers, false)?;
        let _ = role;
        Ok(principal)
    }
    pub(crate) fn authenticate_with_role(
        &self,
        headers: &HeaderMap,
    ) -> Result<(Principal, super::groups::EffectiveRole), AuthError> {
        self.authenticate_principal_and_role(headers, true)
    }
    fn authenticate_principal_and_role(
        &self,
        headers: &HeaderMap,
        include_role: bool,
    ) -> Result<(Principal, super::groups::EffectiveRole), AuthError> {
        let token = match super::bearer_token(headers)? {
            Some(token) => token,
            None => cookie(headers, SESSION_COOKIE)?.ok_or(AuthError::Unauthorized)?,
        };
        let header = super::jwt::header(&token)?;
        if header.alg != "HS256" || header.typ.as_deref() != Some("JWT") {
            return Err(AuthError::Unauthorized);
        }
        let config = &self.inner.config;
        HS256Key::from_bytes(config.jwt_secret.as_bytes())
            .verify_token::<serde_json::Value>(
                &token,
                Some(super::jwt::options(
                    &token,
                    &config.jwt_issuer,
                    &config.jwt_audience,
                    0,
                )?),
            )
            .map_err(|_| AuthError::Unauthorized)?;
        super::jwt::not_before(&token, 0)?;
        let claims: Claims = super::jwt::payload(&token)?;
        let current = now()?;
        if claims.provider_issuer != config.issuer
            || claims.generation != PERSISTENT_BROWSER_LOGIN
            || claims.sub.is_empty()
            || claims.sub.len() > 1024
            || claims.jti.len() > 128
            || claims.name.len() > 256
            || claims.iat > current
            || claims.nbf != claims.iat
            || claims.exp.is_some()
            || claims.owner != owner(&config.issuer, &claims.sub)?
        {
            return Err(AuthError::Unauthorized);
        }
        let principal = Principal {
            owner: claims.owner,
            subject: claims.sub,
            display_name: claims.name,
            expires_at: PERSISTENT_PRINCIPAL_EXPIRY,
            jti: claims.jti,
            generation: claims.generation,
        };
        if include_role {
            let role = self.resolve_active_role(&principal)?;
            Ok((principal, role))
        } else {
            self.check_active(&principal)?;
            Ok((
                principal,
                super::groups::EffectiveRole {
                    role: "personal",
                    source: "unmapped",
                    evaluated_at_ms: None,
                    policy_revision: None,
                },
            ))
        }
    }
    pub(crate) fn resolve_active_role(
        &self,
        principal: &Principal,
    ) -> Result<super::groups::EffectiveRole, AuthError> {
        let current = now()?;
        if principal.expires_at <= current || principal.generation != PERSISTENT_BROWSER_LOGIN {
            return Err(AuthError::Unauthorized);
        }
        let id = uuid::Uuid::parse_str(&principal.jti).map_err(|_| AuthError::Unauthorized)?;
        #[cfg(feature = "storage-sqlite")]
        if let Some(local) = &self.inner.local {
            let (subject, updated_at_ms) = local
                .store
                .lookup_local_grant_with_account(id, &principal.owner)
                .map_err(|_| AuthError::UnavailableReason("local grant lookup failed"))?
                .ok_or(AuthError::Unauthorized)?;
            let expected = owner(
                &crate::instance::store::local_issuer(local.store.installation_id()),
                &subject,
            )?;
            if principal.owner != expected {
                return Err(AuthError::AccessDenied);
            }
            return Ok(super::groups::EffectiveRole {
                role: "admin",
                source: "local_account",
                evaluated_at_ms: Some(updated_at_ms),
                policy_revision: None,
            });
        }
        #[cfg(feature = "storage-sqlite")]
        if let Some(store) = &self.inner.oidc_store {
            let (grant, active_policy) = store
                .lookup_oidc_grant_with_active_policy(id, &principal.owner)
                .map_err(|_| AuthError::UnavailableReason("oidc grant lookup failed"))?;
            let grant = grant.ok_or(AuthError::Unauthorized)?;
            if grant.revoked_at_ms.is_some() {
                return Err(AuthError::Unauthorized);
            }
            let is_active_admin = grant.is_admin
                && active_policy.as_ref().is_some_and(|p| {
                    p.issuer == grant.issuer && Some(p.revision) == grant.policy_revision
                });
            let source = if grant.is_admin && !is_active_admin {
                "downgraded"
            } else {
                match grant.eval_source.as_str() {
                    "id_token" => "id_token",
                    "downgraded" => "downgraded",
                    _ => "unmapped",
                }
            };
            return Ok(super::groups::EffectiveRole {
                role: if is_active_admin { "admin" } else { "personal" },
                source,
                evaluated_at_ms: Some(grant.evaluated_at_ms),
                policy_revision: grant.policy_revision,
            });
        }
        let sessions = self
            .inner
            .browser_sessions
            .lock()
            .map_err(|_| AuthError::Unavailable)?;
        if !sessions.active.contains(&id) {
            return Err(AuthError::Unauthorized);
        }
        Ok(super::groups::EffectiveRole {
            role: "personal",
            source: "unmapped",
            evaluated_at_ms: None,
            policy_revision: None,
        })
    }
    /// Call on each command and before outbound socket delivery.
    pub fn check_active(&self, principal: &Principal) -> Result<(), AuthError> {
        let current = now()?;
        if principal.expires_at <= current || principal.generation != PERSISTENT_BROWSER_LOGIN {
            return Err(AuthError::Unauthorized);
        }
        let id = uuid::Uuid::parse_str(&principal.jti).map_err(|_| AuthError::Unauthorized)?;
        #[cfg(feature = "storage-sqlite")]
        if let Some(local) = &self.inner.local {
            let active = local
                .store
                .is_local_grant_active(id, &principal.owner)
                .map_err(|_| AuthError::UnavailableReason("local grant lookup failed"))?;
            return if active {
                Ok(())
            } else {
                Err(AuthError::Unauthorized)
            };
        }
        #[cfg(feature = "storage-sqlite")]
        if let Some(store) = &self.inner.oidc_store {
            let grant = store
                .lookup_oidc_login_grant(id, &principal.owner)
                .map_err(|_| AuthError::UnavailableReason("oidc grant lookup failed"))?;
            return match grant {
                Some(g) if g.revoked_at_ms.is_none() => Ok(()),
                _ => Err(AuthError::Unauthorized),
            };
        }
        let sessions = self
            .inner
            .browser_sessions
            .lock()
            .map_err(|_| AuthError::Unavailable)?;
        if !sessions.active.contains(&id) {
            return Err(AuthError::Unauthorized);
        }
        Ok(())
    }
    pub(super) fn revoke(&self, principal: &Principal) -> Result<(), AuthError> {
        self.check_active(principal)?;
        let id = uuid::Uuid::parse_str(&principal.jti).map_err(|_| AuthError::Unauthorized)?;
        #[cfg(feature = "storage-sqlite")]
        if let Some(local) = &self.inner.local {
            let now_ms =
                i64::try_from(now()?.saturating_mul(1000)).map_err(|_| AuthError::Unavailable)?;
            return local
                .store
                .revoke_local_grant(id, now_ms)
                .map_err(|_| AuthError::UnavailableReason("local grant revoke failed"));
        }
        #[cfg(feature = "storage-sqlite")]
        if let Some(store) = &self.inner.oidc_store {
            let now_ms =
                i64::try_from(now()?.saturating_mul(1000)).map_err(|_| AuthError::Unavailable)?;
            return store
                .revoke_oidc_login_grant(id, now_ms)
                .map_err(|_| AuthError::UnavailableReason("oidc grant revoke failed"));
        }
        self.inner
            .browser_sessions
            .lock()
            .map_err(|_| AuthError::Unavailable)?
            .update(id, false)
    }
    #[cfg(feature = "storage-sqlite")]
    pub(super) fn issue_local(
        &self,
        subject: String,
        display_name: String,
        credential_version: i64,
    ) -> Result<(String, Principal), AuthError> {
        let Some(local) = &self.inner.local else {
            return Err(AuthError::NotFound);
        };
        if subject.is_empty()
            || subject.len() > 1024
            || display_name.len() > 256
            || display_name.chars().any(char::is_control)
        {
            return Err(AuthError::Unauthorized);
        }
        let current = now()?;
        let now_ms =
            i64::try_from(current.saturating_mul(1000)).map_err(|_| AuthError::Unavailable)?;
        let config = &self.inner.config;
        let id = uuid::Uuid::new_v4();
        let owner_id = owner(&config.issuer, &subject)?;
        let claims = Claims {
            iss: config.jwt_issuer.clone(),
            aud: config.jwt_audience.clone(),
            provider_issuer: config.issuer.clone(),
            owner: owner_id.clone(),
            sub: subject.clone(),
            name: display_name.clone(),
            iat: current,
            nbf: current,
            exp: None,
            jti: id.to_string(),
            generation: PERSISTENT_BROWSER_LOGIN.into(),
        };
        let token = super::jwt::sign_hs256(&claims, config.jwt_secret.as_bytes())?;
        local
            .store
            .issue_local_grant(id, &owner_id, credential_version, now_ms)
            .map_err(|e| {
                if e.code == "credential_version_conflict" || e.code == "owner_mismatch" {
                    AuthError::Unauthorized
                } else {
                    AuthError::UnavailableReason("local grant write failed")
                }
            })?;
        Ok((
            token,
            Principal {
                owner: owner_id,
                subject,
                display_name,
                expires_at: PERSISTENT_PRINCIPAL_EXPIRY,
                jti: id.to_string(),
                generation: PERSISTENT_BROWSER_LOGIN.into(),
            },
        ))
    }
    #[cfg(test)]
    pub(super) fn issue(&self, subject: String, display_name: String) -> Result<String, AuthError> {
        self.issue_claims(subject, display_name)
            .map(|(token, _)| token)
    }
    /// Issue the internal session used only by the parent-owned stdio daemon.
    pub(crate) fn issue_desktop_daemon(&self) -> Result<String, AuthError> {
        self.issue_claims_with_raw("desktop-local-user".into(), "Local".into(), None, None)
            .map(|(token, _)| token)
    }

    /// Keep the IdP token server-side for logout hints while it remains useful.
    pub(super) fn issue_identity(
        &self,
        identity: Identity,
        expected_policy_revision: Option<i64>,
    ) -> Result<String, AuthError> {
        let (token, claims) = self.issue_claims_with_raw(
            identity.subject,
            identity.display_name,
            Some(&identity.raw_claims),
            expected_policy_revision,
        )?;
        let current = now()?;
        let mut tokens = self
            .inner
            .id_tokens
            .lock()
            .map_err(|_| AuthError::Unavailable)?;
        tokens.retain(|_, (_, expires)| *expires > current);
        tokens.insert(
            claims.jti,
            (
                identity.id_token,
                current.saturating_add(self.inner.config.max_id_token_lifetime_seconds),
            ),
        );
        Ok(token)
    }
    /// Remove and return the stored ID Token for a session being logged out.
    pub(super) fn take_id_token(&self, principal: &Principal) -> Option<String> {
        let mut tokens = self.inner.id_tokens.lock().ok()?;
        tokens.remove(&principal.jti).map(|(token, _)| token)
    }
    #[cfg(test)]
    fn issue_claims(
        &self,
        subject: String,
        display_name: String,
    ) -> Result<(String, Claims), AuthError> {
        self.issue_claims_with_raw(subject, display_name, None, None)
    }
    fn issue_claims_with_raw(
        &self,
        subject: String,
        display_name: String,
        raw_claims: Option<&serde_json::Value>,
        expected_policy_revision: Option<i64>,
    ) -> Result<(String, Claims), AuthError> {
        if subject.is_empty()
            || subject.len() > 1024
            || display_name.len() > 256
            || display_name.chars().any(char::is_control)
        {
            return Err(AuthError::Unauthorized);
        }
        let current = now()?;
        let config = &self.inner.config;
        let id = uuid::Uuid::new_v4();
        let owner_id = owner(&config.issuer, &subject)?;
        let claims = Claims {
            iss: config.jwt_issuer.clone(),
            aud: config.jwt_audience.clone(),
            provider_issuer: config.issuer.clone(),
            owner: owner_id.clone(),
            sub: subject.clone(),
            name: display_name,
            iat: current,
            nbf: current,
            exp: None,
            jti: id.to_string(),
            generation: PERSISTENT_BROWSER_LOGIN.into(),
        };
        let token = super::jwt::sign_hs256(&claims, config.jwt_secret.as_bytes())?;
        #[cfg(feature = "storage-sqlite")]
        if let Some(store) = &self.inner.oidc_store {
            let now_ms =
                i64::try_from(current.saturating_mul(1000)).map_err(|_| AuthError::Unavailable)?;
            store
                .record_oidc_login_grant_evaluated(
                    id,
                    &owner_id,
                    &config.issuer,
                    &subject,
                    expected_policy_revision,
                    raw_claims,
                    now_ms,
                )
                .map_err(|e| match e.code {
                    "policy_revision_changed" => AuthError::UnauthorizedReason(
                        "authentication policy changed during sign-in; retry login",
                    ),
                    "issuer_change_forbidden" => AuthError::AccessDenied,
                    _ => AuthError::UnavailableReason("oidc grant write failed"),
                })?;
            return Ok((token, claims));
        }
        let _ = (raw_claims, expected_policy_revision);
        self.inner
            .browser_sessions
            .lock()
            .map_err(|_| AuthError::Unavailable)?
            .update(id, true)?;
        Ok((token, claims))
    }
}
pub(crate) fn owner(issuer: &str, subject: &str) -> Result<String, AuthError> {
    let identity = serde_json::to_vec(&("microcrab-owner-v1", issuer, subject))
        .map_err(|_| AuthError::Unavailable)?;
    Ok(format!("{:x}", Sha256::digest(&identity)))
}

#[cfg(test)]
impl Principal {
    pub(crate) fn for_test(owner: &str) -> Self {
        Self {
            owner: owner.into(),
            subject: owner.into(),
            display_name: owner.into(),
            expires_at: now().unwrap() + 3600,
            jti: "test".into(),
            generation: "test".into(),
        }
    }
}

#[cfg(test)]
impl Auth {
    pub(crate) fn login_for_test(&self, owner: &str) -> String {
        self.issue(owner.into(), owner.into()).unwrap()
    }
}
