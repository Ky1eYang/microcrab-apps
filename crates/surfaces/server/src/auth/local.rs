//! Single local administrator authentication backed by `instance.sqlite` and Argon2id.
//!
//! Only the initial setup transaction creates the singleton account. This module exposes
//! same-origin credential login and owner-only password change (never registration, user
//! listing, or cross-user password resets).

#[cfg(test)]
mod tests;

use super::{AuthError, config::is_valid_http_origin};
use crate::instance::store::{InstanceStore, local_issuer};
use argon2::{
    Algorithm, Argon2, Params, Version,
    password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash},
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;
use url::Url;
use uuid::Uuid;

const SALT_LEN: usize = 16;
const MAX_USERNAME_CHARS: usize = 64;
const MIN_PASSWORD_BYTES: usize = 8;
const MAX_PASSWORD_BYTES: usize = 256;
const MAX_THROTTLE_KEYS: usize = 256;
const MAX_FIXED_THROTTLE_KEYS: usize = 16;
const THROTTLE_MAX_FAILURES: u32 = 5;
const THROTTLE_WINDOW: Duration = Duration::from_secs(60);
const MAX_CONCURRENT_VERIFICATIONS: usize = 4;
const MAX_ARGON2_M_KIB: u32 = 65_536;
const MAX_ARGON2_T_COST: u32 = 10;
const MAX_ARGON2_P_COST: u32 = 4;

/// OWASP-recommended Argon2id cost parameters (`m=19 MiB, t=2, p=1, out=32 B`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct LocalPasswordParams {
    pub m_cost_kib: u32,
    pub t_cost: u32,
    pub p_cost: u32,
    pub output_len: usize,
}

impl Default for LocalPasswordParams {
    fn default() -> Self {
        Self {
            m_cost_kib: 19_456,
            t_cost: 2,
            p_cost: 1,
            output_len: 32,
        }
    }
}

impl LocalPasswordParams {
    #[cfg(test)]
    pub(crate) const FAST_FOR_TEST: Self = Self {
        m_cost_kib: 256,
        t_cost: 1,
        p_cost: 1,
        output_len: 32,
    };

    fn build_argon2(&self) -> Result<Argon2<'static>, AuthError> {
        let params = Params::new(
            self.m_cost_kib,
            self.t_cost,
            self.p_cost,
            Some(self.output_len),
        )
        .map_err(|_| AuthError::ConfigurationReason("invalid_argon2_params"))?;
        Ok(Argon2::new(Algorithm::Argon2id, Version::V0x13, params))
    }
}

/// Runtime configuration for managed Local Account authentication.
#[derive(Clone)]
pub struct LocalAuthConfig {
    pub installation_id: Uuid,
    pub server_origin: String,
    pub allowed_origins: Vec<String>,
    pub jwt_secret: String,
    pub jwt_issuer: String,
    pub jwt_audience: String,
    /// When `false`, plain HTTP LAN origins are permitted (with HTTPS guidance in UI/docs).
    pub cookie_secure: bool,
    pub post_login_redirect: String,
}

impl std::fmt::Debug for LocalAuthConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalAuthConfig")
            .field("installation_id", &self.installation_id)
            .field("server_origin", &self.server_origin)
            .field("allowed_origins", &self.allowed_origins)
            .field("jwt_secret", &"[REDACTED]")
            .field("jwt_issuer", &self.jwt_issuer)
            .field("jwt_audience", &self.jwt_audience)
            .field("cookie_secure", &self.cookie_secure)
            .field("post_login_redirect", &self.post_login_redirect)
            .finish()
    }
}

impl LocalAuthConfig {
    pub(super) fn validate(&self) -> Result<(), AuthError> {
        if self.installation_id.is_nil() {
            return Err(AuthError::ConfigurationReason("invalid_installation_id"));
        }
        if self.jwt_secret.len() < 32 {
            return Err(AuthError::ConfigurationReason(
                "authentication jwt_secret must contain at least 32 bytes",
            ));
        }
        if self.jwt_secret.len() > 4096 {
            return Err(AuthError::ConfigurationReason("jwt_secret_too_long"));
        }
        if self.jwt_issuer.is_empty()
            || self.jwt_issuer.len() > 256
            || self.jwt_audience.is_empty()
            || self.jwt_audience.len() > 256
        {
            return Err(AuthError::ConfigurationReason("jwt_claims_invalid"));
        }
        if self.jwt_issuer == local_issuer(self.installation_id) {
            return Err(AuthError::ConfigurationReason("jwt_claims_conflict"));
        }
        if !self.post_login_redirect.starts_with('/')
            || self.post_login_redirect.starts_with("//")
            || self.post_login_redirect.contains('\\')
            || self.post_login_redirect.chars().any(char::is_control)
            || self.post_login_redirect.len() > 2048
        {
            return Err(AuthError::ConfigurationReason(
                "post_login_redirect_invalid",
            ));
        }
        validate_origin(&self.server_origin, self.cookie_secure)?;
        if self.allowed_origins.is_empty() {
            return Err(AuthError::ConfigurationReason(
                "authentication allowed_origins must not be empty",
            ));
        }
        if self.allowed_origins.len() > 16 {
            return Err(AuthError::ConfigurationReason("allowed_origins_too_many"));
        }
        for origin in &self.allowed_origins {
            validate_origin(origin, self.cookie_secure)?;
        }
        if !self.allowed_origins.contains(&self.server_origin) {
            return Err(AuthError::ConfigurationReason("allowed_origins_invalid"));
        }
        Ok(())
    }
}

fn validate_origin(origin: &str, cookie_secure: bool) -> Result<(), AuthError> {
    if !is_valid_http_origin(origin) {
        return Err(AuthError::ConfigurationReason("allowed_origins_invalid"));
    }
    if cookie_secure {
        let url = Url::parse(origin)
            .map_err(|_| AuthError::ConfigurationReason("allowed_origins_invalid"))?;
        if url.scheme() != "https" {
            return Err(AuthError::ConfigurationReason(
                "cookie_secure_requires_https",
            ));
        }
    }
    Ok(())
}

pub(crate) fn validate_username(raw: &str) -> Result<&str, AuthError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed != raw
        || trimmed.chars().count() > MAX_USERNAME_CHARS
        || trimmed.chars().any(char::is_control)
    {
        return Err(AuthError::InvalidRequest);
    }
    Ok(trimmed)
}

pub(crate) fn validate_password(raw: &str) -> Result<(), AuthError> {
    if raw.len() < MIN_PASSWORD_BYTES || raw.len() > MAX_PASSWORD_BYTES || raw.contains('\0') {
        return Err(AuthError::InvalidRequest);
    }
    Ok(())
}

pub(crate) fn hash_password(
    password: &str,
    params: LocalPasswordParams,
) -> Result<String, AuthError> {
    let argon2 = params.build_argon2()?;
    let mut salt = [0u8; SALT_LEN];
    getrandom::fill(&mut salt).map_err(|_| AuthError::Unavailable)?;
    argon2
        .hash_password_with_salt(password.as_bytes(), &salt)
        .map(|phc| phc.to_string())
        .map_err(|_| AuthError::Unavailable)
}

/// Verify an Argon2id v=19 PHC string while enforcing minimum and maximum cost bounds
/// to reject downgraded or memory-exhaustion hashes.
pub(crate) fn verify_password(password: &str, phc: &str, min_params: LocalPasswordParams) -> bool {
    let Ok(parsed) = PasswordHash::new(phc) else {
        return false;
    };
    if parsed.algorithm.as_str() != "argon2id" || parsed.version != Some(19) {
        return false;
    }
    let Some(m) = parsed.params.get_decimal("m") else {
        return false;
    };
    let Some(t) = parsed.params.get_decimal("t") else {
        return false;
    };
    let Some(p) = parsed.params.get_decimal("p") else {
        return false;
    };
    if m < min_params.m_cost_kib
        || m > MAX_ARGON2_M_KIB
        || t < min_params.t_cost
        || t > MAX_ARGON2_T_COST
        || p < min_params.p_cost
        || p > MAX_ARGON2_P_COST
    {
        return false;
    }
    let Ok(params) = Params::new(m, t, p, None) else {
        return false;
    };
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

struct ThrottleEntry {
    failures: u32,
    in_flight: u32,
    window_start: Instant,
}

#[derive(Default)]
pub(super) struct LoginThrottle {
    /// Eviction-proof slots reserved for known account/owner keys so rotating bogus
    /// usernames can never displace the real account's failure counter.
    fixed_entries: HashMap<String, ThrottleEntry>,
    /// Bounded slots for unknown usernames.
    unknown_entries: HashMap<String, ThrottleEntry>,
}

impl LoginThrottle {
    fn check_and_reserve(&mut self, key: &str, fixed: bool, now: Instant) -> Result<(), u64> {
        self.evict_expired(now);
        let map = if fixed {
            &mut self.fixed_entries
        } else {
            &mut self.unknown_entries
        };
        if let Some(entry) = map.get(key)
            && entry.failures.saturating_add(entry.in_flight) >= THROTTLE_MAX_FAILURES
        {
            let elapsed = now.saturating_duration_since(entry.window_start);
            if elapsed < THROTTLE_WINDOW {
                let remaining = THROTTLE_WINDOW.saturating_sub(elapsed);
                return Err(remaining.as_secs().max(1));
            }
        }
        let max_cap = if fixed {
            MAX_FIXED_THROTTLE_KEYS
        } else {
            MAX_THROTTLE_KEYS
        };
        if !map.contains_key(key) && map.len() >= max_cap {
            if fixed {
                return Err(1);
            }
            if let Some(oldest_key) = map
                .iter()
                .filter(|(_, e)| e.in_flight == 0)
                .min_by_key(|(_, entry)| entry.window_start)
                .map(|(k, _)| k.clone())
            {
                map.remove(&oldest_key);
            } else {
                return Err(1);
            }
        }
        let entry = map.entry(key.to_owned()).or_insert(ThrottleEntry {
            failures: 0,
            in_flight: 0,
            window_start: now,
        });
        if now.saturating_duration_since(entry.window_start) >= THROTTLE_WINDOW
            && entry.in_flight == 0
        {
            entry.failures = 0;
            entry.window_start = now;
        }
        entry.in_flight = entry.in_flight.saturating_add(1);
        Ok(())
    }

    fn finish(&mut self, key: &str, fixed: bool, succeeded: bool, now: Instant) {
        let map = if fixed {
            &mut self.fixed_entries
        } else {
            &mut self.unknown_entries
        };
        if succeeded {
            if let Some(entry) = map.get_mut(key) {
                entry.in_flight = entry.in_flight.saturating_sub(1);
                entry.failures = 0;
                if entry.in_flight == 0 {
                    map.remove(key);
                }
            }
            return;
        }
        let entry = map.entry(key.to_owned()).or_insert(ThrottleEntry {
            failures: 0,
            in_flight: 0,
            window_start: now,
        });
        entry.in_flight = entry.in_flight.saturating_sub(1);
        if now.saturating_duration_since(entry.window_start) >= THROTTLE_WINDOW {
            entry.failures = 1;
            entry.window_start = now;
        } else {
            entry.failures = entry.failures.saturating_add(1);
        }
    }

    fn release_aborted(&mut self, key: &str, fixed: bool) {
        let map = if fixed {
            &mut self.fixed_entries
        } else {
            &mut self.unknown_entries
        };
        if let Some(entry) = map.get_mut(key) {
            entry.in_flight = entry.in_flight.saturating_sub(1);
            if entry.in_flight == 0 && entry.failures == 0 {
                map.remove(key);
            }
        }
    }

    #[cfg(test)]
    fn clear(&mut self, key: &str) {
        self.fixed_entries.remove(key);
        self.unknown_entries.remove(key);
    }

    fn evict_expired(&mut self, now: Instant) {
        self.fixed_entries.retain(|_, entry| {
            entry.in_flight > 0
                || now.saturating_duration_since(entry.window_start) < THROTTLE_WINDOW
        });
        self.unknown_entries.retain(|_, entry| {
            entry.in_flight > 0
                || now.saturating_duration_since(entry.window_start) < THROTTLE_WINDOW
        });
    }
}

pub(super) struct ThrottleGuard<'a> {
    throttle: &'a Mutex<LoginThrottle>,
    key: String,
    fixed: bool,
    finished: bool,
}

impl ThrottleGuard<'_> {
    pub(super) fn finish(mut self, succeeded: bool) {
        self.finished = true;
        if let Ok(mut throttle) = self.throttle.lock() {
            throttle.finish(&self.key, self.fixed, succeeded, Instant::now());
        }
    }
}

impl Drop for ThrottleGuard<'_> {
    fn drop(&mut self) {
        if !self.finished
            && let Ok(mut throttle) = self.throttle.lock()
        {
            throttle.release_aborted(&self.key, self.fixed);
        }
    }
}

pub(super) struct LocalAuthState {
    pub store: Arc<InstanceStore>,
    pub params: LocalPasswordParams,
    pub dummy_hash: String,
    pub login_throttle: Mutex<LoginThrottle>,
    pub password_throttle: Mutex<LoginThrottle>,
    pub verify_semaphore: Arc<Semaphore>,
}

impl LocalAuthState {
    pub(super) fn new(
        store: Arc<InstanceStore>,
        params: LocalPasswordParams,
    ) -> Result<Self, AuthError> {
        let mut dummy_secret = [0u8; 24];
        getrandom::fill(&mut dummy_secret).map_err(|_| AuthError::Unavailable)?;
        let dummy_pw = format!("{:02x?}", dummy_secret);
        let dummy_hash = hash_password(&dummy_pw, params)?;
        Ok(Self {
            store,
            params,
            dummy_hash,
            login_throttle: Mutex::new(LoginThrottle::default()),
            password_throttle: Mutex::new(LoginThrottle::default()),
            verify_semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_VERIFICATIONS)),
        })
    }

    pub(super) fn login_begin(
        &self,
        key: &str,
        fixed: bool,
    ) -> Result<ThrottleGuard<'_>, AuthError> {
        let mut throttle = self
            .login_throttle
            .lock()
            .map_err(|_| AuthError::Unavailable)?;
        throttle
            .check_and_reserve(key, fixed, Instant::now())
            .map_err(AuthError::TooManyRequests)?;
        Ok(ThrottleGuard {
            throttle: &self.login_throttle,
            key: key.to_owned(),
            fixed,
            finished: false,
        })
    }

    pub(super) fn password_begin(&self, owner: &str) -> Result<ThrottleGuard<'_>, AuthError> {
        let mut throttle = self
            .password_throttle
            .lock()
            .map_err(|_| AuthError::Unavailable)?;
        throttle
            .check_and_reserve(owner, true, Instant::now())
            .map_err(AuthError::TooManyRequests)?;
        Ok(ThrottleGuard {
            throttle: &self.password_throttle,
            key: owner.to_owned(),
            fixed: true,
            finished: false,
        })
    }

    #[cfg(test)]
    pub(super) fn throttle_clear(&self, key: &str) {
        if let Ok(mut throttle) = self.login_throttle.lock() {
            throttle.clear(key);
        }
    }
}
