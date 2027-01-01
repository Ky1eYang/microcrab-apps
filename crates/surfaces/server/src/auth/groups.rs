//! Top-level case-sensitive OIDC group claim evaluation and effective role derivation.
//!
//! Only exact top-level claim names (no dotted nested paths) are supported. Missing,
//! malformed, non-string, truncated (`> 256`), or overage claims (`_claim_names` /
//! `hasgroups: true`) always degrade cleanly to personal-only access.

#[cfg(all(test, feature = "storage-sqlite"))]
mod tests;

use super::AuthError;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;

#[cfg_attr(not(any(test, feature = "storage-sqlite")), allow(dead_code))]
pub(crate) const DEFAULT_GROUP_CLAIM: &str = "groups";
const MAX_CLAIM_NAME_LEN: usize = 128;
const MAX_ADMIN_GROUPS: usize = 64;
const MAX_GROUP_VALUE_LEN: usize = 256;
const MAX_TOKEN_GROUP_ELEMENTS: usize = 256;

/// Validated candidate OIDC group-authority policy.
#[cfg_attr(not(any(test, feature = "storage-sqlite")), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OidcPolicyCandidate {
    pub issuer: String,
    pub claim_name: String,
    pub admin_groups: Vec<String>,
    pub admin_groups_json: String,
}

#[cfg_attr(not(any(test, feature = "storage-sqlite")), allow(dead_code))]
impl OidcPolicyCandidate {
    pub(crate) fn new(
        issuer: impl Into<String>,
        claim_name: impl Into<String>,
        admin_groups: Vec<String>,
    ) -> Result<Self, AuthError> {
        let issuer = issuer.into();
        if issuer.is_empty() || issuer.len() > 2048 || issuer.chars().any(char::is_control) {
            return Err(AuthError::InvalidRequest);
        }
        let claim_name = claim_name.into();
        validate_claim_name(&claim_name)?;
        let normalized = validate_admin_groups(&admin_groups)?;
        let admin_groups_json =
            serde_json::to_string(&normalized).map_err(|_| AuthError::Unavailable)?;
        Ok(Self {
            issuer,
            claim_name,
            admin_groups: normalized,
            admin_groups_json,
        })
    }
}

/// Effective server-derived role metadata returned to Web without exposing group lists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct EffectiveRole {
    pub role: &'static str,
    pub source: &'static str,
    pub evaluated_at_ms: Option<i64>,
    pub policy_revision: Option<i64>,
}

/// Outcome of evaluating verified ID Token claims against a group policy.
#[cfg_attr(not(any(test, feature = "storage-sqlite")), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GroupEvaluation {
    Admin { matched_group: String },
    PersonalOnly { reason: &'static str },
}

/// Validate a top-level OIDC claim name (nested dotted paths are intentionally rejected).
#[cfg_attr(not(any(test, feature = "storage-sqlite")), allow(dead_code))]
pub(crate) fn validate_claim_name(name: &str) -> Result<&str, AuthError> {
    if name.is_empty()
        || name.len() > MAX_CLAIM_NAME_LEN
        || name.contains('.')
        || !name
            .bytes()
            .all(|b| b.is_ascii_graphic() && b != b'"' && b != b'\\')
    {
        return Err(AuthError::InvalidRequest);
    }
    Ok(name)
}

/// Validate and canonically sort configured case-sensitive administrator group names.
#[cfg_attr(not(any(test, feature = "storage-sqlite")), allow(dead_code))]
pub(crate) fn validate_admin_groups(groups: &[String]) -> Result<Vec<String>, AuthError> {
    if groups.is_empty() || groups.len() > MAX_ADMIN_GROUPS {
        return Err(AuthError::InvalidRequest);
    }
    let mut set = BTreeSet::new();
    for g in groups {
        if g.is_empty()
            || g.trim() != g
            || g.len() > MAX_GROUP_VALUE_LEN
            || g.chars().any(char::is_control)
        {
            return Err(AuthError::InvalidRequest);
        }
        set.insert(g.clone());
    }
    Ok(set.into_iter().collect())
}

/// Evaluate verified ID Token claims strictly by exact case-sensitive string membership.
#[cfg_attr(not(any(test, feature = "storage-sqlite")), allow(dead_code))]
pub(crate) fn evaluate_groups(
    raw_claims: &Value,
    claim_name: &str,
    admin_groups: &[String],
) -> GroupEvaluation {
    let Some(obj) = raw_claims.as_object() else {
        return GroupEvaluation::PersonalOnly {
            reason: "malformed_claims",
        };
    };
    // Overage detection (Entra ID / OIDC distributed claims): never treat as a valid list.
    if obj
        .get("_claim_names")
        .and_then(Value::as_object)
        .is_some_and(|names| names.contains_key(claim_name))
    {
        return GroupEvaluation::PersonalOnly { reason: "overage" };
    }
    let has_groups_overage = match obj.get("hasgroups") {
        Some(Value::Bool(true)) => true,
        Some(Value::String(s)) => s.eq_ignore_ascii_case("true"),
        _ => false,
    };
    if has_groups_overage {
        return GroupEvaluation::PersonalOnly { reason: "overage" };
    }
    let Some(claim_val) = obj.get(claim_name) else {
        return GroupEvaluation::PersonalOnly {
            reason: "missing_claim",
        };
    };
    let Some(arr) = claim_val.as_array() else {
        return GroupEvaluation::PersonalOnly {
            reason: "malformed_claim",
        };
    };
    if arr.len() > MAX_TOKEN_GROUP_ELEMENTS {
        return GroupEvaluation::PersonalOnly {
            reason: "truncated_claim",
        };
    }
    let mut matched: Option<String> = None;
    for item in arr {
        let Some(group) = item.as_str() else {
            return GroupEvaluation::PersonalOnly {
                reason: "non_string_element",
            };
        };
        if group.is_empty()
            || group.len() > MAX_GROUP_VALUE_LEN
            || group.chars().any(char::is_control)
        {
            return GroupEvaluation::PersonalOnly {
                reason: "malformed_element",
            };
        }
        if matched.is_none() && admin_groups.iter().any(|target| target == group) {
            matched = Some(group.to_owned());
        }
    }
    match matched {
        Some(matched_group) => GroupEvaluation::Admin { matched_group },
        None => GroupEvaluation::PersonalOnly {
            reason: "no_matching_group",
        },
    }
}
