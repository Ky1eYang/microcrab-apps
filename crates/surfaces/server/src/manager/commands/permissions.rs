//! Session permission projection and persistent override updates.
use super::params::{Permission, invalid, parse, serialization};
use super::super::{Managed, Manager, now, safe, unavailable};
use microcrab_protocol::application::{Command, WireError};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::atomic::Ordering;
pub(in crate::manager) fn permission_validation(error: microcrab_permission::ValidationError) -> WireError {
    // String-backed errors may cross embedding boundaries. Publish only closed
    // validator causes and validated rule locations, never arbitrary text.
    let (location, cause) = error
        .0
        .split_once(": ")
        .filter(|(location, _)| {
            location.split_once(':').is_some_and(|(layer, index)| {
                matches!(layer, "provider" | "mode" | "override")
                    && !index.is_empty()
                    && index.bytes().all(|byte| byte.is_ascii_digit())
            })
        })
        .map_or((None, error.0.as_str()), |(location, cause)| {
            (Some(location), cause)
        });
    let reason = match cause {
        "matcher byte budget" | "matcher byte budget (4096) exceeded" => {
            "Permission matcher exceeds 4096 bytes"
        }
        "invalid JSON pointer" | "invalid JSON pointer or pointer depth/byte budget exceeded" => {
            "Permission JSON pointer must be empty or start with /, contain at most 512 bytes and at most 32 segments"
        }
        "invalid JSON pointer escape" => "Permission JSON pointer permits only ~0 and ~1 escapes",
        "invalid review model selection" => {
            "Review model requires a nonempty provider_id (up to 256 bytes), model (up to 1024 bytes), and optional nonempty variant (up to 64 bytes), without control characters"
        }
        "policy selector/rule count budget exceeded" => {
            "Permission policy exceeds 256 total rules or 128 bytes for agent or mode"
        }
        "agent/mode selector byte budget exceeded" => {
            "Permission agent/mode selector exceeds 128 bytes"
        }
        "predicate count budget (16) exceeded" => "Permission rule exceeds 16 argument predicates",
        "predicate input byte budget (4096) exceeded" => {
            "Permission predicate input exceeds 4096 bytes"
        }
        "matcher work budget (1000000) exceeded" => "Permission matcher exceeds 1000000 work cells",
        "tool name byte budget exceeded" => "Permission tool name exceeds 4096 bytes",
        "compiled policy node/depth budget exceeded" => {
            "Compiled permission exceeds 1024 nodes or depth 32"
        }
        "compiled policy branch budget exceeded" => "Compiled permission exceeds 4096 branches",
        "compiled source byte budget exceeded" => "Compiled permission source exceeds 4096 bytes",
        "all_of requires at least one policy" => "AllOf requires at least one policy",
        "compiled policy node budget exceeded" => "Compiled permission exceeds 1024 nodes",
        "configuration byte budget: encoded byte budget exceeded" => {
            "Permission configuration exceeds 1 MiB"
        }
        "compiled projection byte budget: encoded byte budget exceeded" => {
            "Compiled permission projection exceeds 1 MiB"
        }
        "argument byte budget: encoded byte budget exceeded"
        | "request byte budget: encoded byte budget exceeded" => {
            "Permission request exceeds 16 MiB"
        }
        "stale permission revision" => "Permission request revision is stale",
        _ => "Permission configuration failed validation; no recognized safe cause was supplied",
    };
    match location {
        Some(location) => WireError::new("invalid_request", format!("{location}: {reason}")),
        None => invalid(reason),
    }
}
fn permission_error(error: microcrab_session::policy::PermissionError) -> WireError {
    use microcrab_session::policy::PermissionError;
    match error {
        PermissionError::InvalidConfiguration(reason) => {
            let reason = reason
                .strip_prefix("invalid permission configuration: ")
                .unwrap_or(&reason);
            match reason {
                "policy lock unavailable" => invalid("Permission policy lock is unavailable"),
                "revision exhausted" => invalid("Permission revision counter is exhausted"),
                "review target must be assembled and native policy is read-only" => {
                    invalid("Review target must be assembled and native policy is read-only")
                }
                "native and provider policy is read-only; use Session mode selection" => {
                    invalid("Native and provider policy is read-only; use Session mode selection")
                }
                "review model changes require an assembled client" => {
                    invalid("Review model changes require an assembled client")
                }
                _ => permission_validation(microcrab_permission::ValidationError(reason.into())),
            }
        }
        PermissionError::PersistenceUncertain(reason) => WireError::new(
            "permission_persistence_uncertain",
            format!(
                "Permission persistence outcome requires Session recovery: {}",
                microcrab_protocol::diagnostic::sanitize(&reason, 1800)
            ),
        ),
        PermissionError::StalePolicy => {
            WireError::new("revision_conflict", "Permission revision changed")
        }
        PermissionError::Unavailable => invalid("Permission interaction is unavailable"),
        PermissionError::Review => invalid("Permission review services are unavailable"),
        PermissionError::Cancelled => invalid("Permission operation was cancelled"),
        PermissionError::Deadline => invalid("Permission operation deadline exceeded"),
        PermissionError::PolicyDenied {
            controller,
            revision,
            reason,
        } => WireError::new(
            "permission_denied",
            format!("Permission denied by controller {controller} revision {revision}: {reason}"),
        ),
        PermissionError::SettledDenied { reason, .. } => WireError::new("permission_denied", reason.as_str()),
        PermissionError::AlreadyDispatched => WireError::new(
            "operation_conflict",
            "Invocation admission was already dispatched; mutation replay is forbidden",
        ),
        PermissionError::ProofMismatch(reason) => WireError::new("permission_denied", reason),
        PermissionError::Denied => {
            invalid("Permission admission proof or policy owner is unavailable")
        }
    }
}
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PermissionProjection {
    Current,
    Management,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PermissionQuery {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) view: Option<PermissionProjection>,
}

pub(super) async fn current_permissions(manager: &Manager, owner: &str, id: &str) -> Result<Value, WireError> {
    if !crate::config::valid_id(id) {
        return Err(unavailable());
    }
    let gate = manager.journal_open_gate(id);
    let _lifecycle = gate.try_lock().map_err(|_| WireError::new("busy", "Session is changing"))?;
    let record = manager.directory.get(owner, id).await.map_err(safe)?.ok_or_else(unavailable)?;
    if !manager.project_visible(&record).await {
        return Err(unavailable());
    }
    let runtime_unavailable = || WireError::new("permission_unavailable", "Current Runtime permissions are unavailable");
    let slot = manager.registry.lock().unwrap_or_else(|error| error.into_inner()).get(id).cloned().ok_or_else(runtime_unavailable)?;
    let live = slot.active.try_lock().map_err(|_| WireError::new("busy", "Session Runtime is changing"))?;
    let managed = live.as_ref().ok_or_else(runtime_unavailable)?;
    let command = managed.commands.try_lock().map_err(|_| WireError::new("busy", "Session Runtime is changing"))?;
    let unavailable_now = || {
        managed.flags.closing.load(Ordering::Acquire) || managed.flags.suspended.load(Ordering::Acquire) || managed.flags.faulted.load(Ordering::Acquire)
            || slot.pending_suspension.lock().unwrap_or_else(|error| error.into_inner()).is_some()
    };
    if unavailable_now() { return Err(runtime_unavailable()); }
    let result = permission_list(managed, microcrab_session::policy::PermissionListView::Current)?;
    if unavailable_now() { return Err(runtime_unavailable()); }
    drop(command);
    Ok(result)
}

fn permission_list(managed: &Managed, view: microcrab_session::policy::PermissionListView) -> Result<Value, WireError> {
    use microcrab_session::policy::PermissionListError;
    let list = managed.session.permission_list(view).map_err(|error| match error {
        PermissionListError::Busy => WireError::new("busy", error.to_string()),
        PermissionListError::Unavailable => WireError::new("permission_unavailable", error.to_string()),
        PermissionListError::Budget => WireError::new("limit_exceeded", error.to_string()),
        PermissionListError::Policy(error) => permission_error(error),
    })?;
    serde_json::to_value(list).map_err(|_| serialization())
}

pub(in crate::manager) fn permission_projection(managed: &Managed) -> Result<Value, WireError> {
    permission_list(managed, microcrab_session::policy::PermissionListView::Management)
}

/// Only stored overrides exist before Resolve. Never invent a live policy witness.
pub(super) async fn pending(
    manager: &Manager,
    owner: &str,
    id: &str,
    command: &Command,
) -> Result<Value, WireError> {
    let _gate = manager.journal_open_gate(id).lock_owned().await;
    let mut record = manager.record(owner, id).await?;
    if record.archived || record.pending_resolution.is_none() {
        return Err(WireError::new("revision_conflict", "Session activation changed; refresh permissions"));
    }
    let mut config = microcrab_permission::PermissionConfig {
        agent: record.agent.clone().unwrap_or_default(),
        mode: record.mode.clone().unwrap_or_default(),
        overrides: record.permissions.clone(),
        review: record.review,
        review_model: record.review_model.clone(),
        ..Default::default()
    };
    if command.method == super::PERMISSION_SET {
        let params: Permission = parse(command)?;
        if params.expected_revision != record.revision {
            return Err(WireError::new("revision_conflict", "Permission revision changed"));
        }
        config.overrides = params.overrides;
        config.review = params.review;
        if let Some(selection) = params.review_model {
            config.review_model = selection.map(normalize_review);
        }
        microcrab_permission::validate(&config).map_err(permission_validation)?;
        if let Some(selection) = &config.review_model {
            super::super::providers::resolve(manager, owner, &microcrab_storage::ModelSelection {
                provider_id: selection.provider_id.clone(), model: selection.model.clone(), variant: selection.variant.clone(),
            }).await?;
        }
        let revision = record.revision;
        record.permissions = config.overrides.clone();
        record.review = config.review;
        record.review_model = config.review_model.clone();
        record.revision = revision.checked_add(1).ok_or_else(|| invalid("Session revision exhausted"))?;
        record.updated_at_ms = now().max(record.updated_at_ms);
        record = manager.directory.replace(owner, revision, record).await.map_err(safe)?;
    }
    let interrupted = super::super::assembly::resolution::interrupted(manager, &record).await?;
    Ok(serde_json::json!({"view":"management", "revision":record.revision, "config":config,
        "current":null, "tool_inventory":{"agent":record.agent, "modes":[]},
        "agent_initialization_deferred":!interrupted, "agent_init_retry_required":interrupted}))
}

fn normalize_review(selection: microcrab_permission::ReviewModelSelection) -> microcrab_permission::ReviewModelSelection {
    let normalized = super::super::model::normalize(microcrab_storage::ModelSelection {
        provider_id: selection.provider_id, model: selection.model, variant: selection.variant,
    });
    microcrab_permission::ReviewModelSelection {
        provider_id: normalized.provider_id, model: normalized.model, variant: normalized.variant,
    }
}
pub(in crate::manager) async fn permission(
    manager: &Manager,
    managed: &Managed,
    command: &Command,
) -> Result<Value, WireError> {
    let params: Permission = parse(command)?;
    if params.overrides.len() > 256 {
        return Err(invalid("Permission overrides exceed 256 rules"));
    }
    let controller = managed.session.permission_controller();
    let (old, old_review_client) = controller.review_binding().map_err(permission_error)?;
    if old.revision != params.expected_revision {
        return Err(WireError::new(
            "revision_conflict",
            "Permission revision changed",
        ));
    }
    let mut config = old.config.clone();
    config.overrides = params.overrides;
    config.review = params.review;
    let mut review_client = old_review_client.clone();
    if let Some(selection) = params.review_model {
        config.review_model = selection.map(normalize_review);
        microcrab_permission::validate(&config).map_err(permission_validation)?;
        review_client = if let Some(selection) = config.review_model.as_ref() {
            let (owner, session_id) = {
                let record = managed.record.lock().await;
                (record.owner.clone(), record.id.clone())
            };
            super::super::providers::resolve(
                manager,
                &owner,
                &microcrab_storage::ModelSelection {
                    provider_id: selection.provider_id.clone(),
                    model: selection.model.clone(),
                    variant: selection.variant.clone(),
                },
            )
            .await?;
            Some(
                super::super::model::review_target(manager, &owner, &session_id, selection, managed.hub.clone())
                    .await
                    .map_err(safe)?,
            )
        } else {
            None
        };
    }
    microcrab_permission::validate(&config).map_err(permission_validation)?;
    // Persist user configuration before it can authorize a later invocation.
    // Core catalog/mode changes may advance native policy while storage awaits;
    // rebase only these user fields, never overwrite newly published defaults.
    let mut record = managed.record.lock().await;
    let revision = record.revision;
    let mut next = record.clone();
    next.permissions = config.overrides.clone();
    next.review = config.review;
    next.review_model = config.review_model.clone();
    next.revision = revision
        .checked_add(1)
        .ok_or_else(|| invalid("Session revision exhausted"))?;
    next.updated_at_ms = now().max(record.updated_at_ms);
    *record = match manager
        .directory
        .replace(&record.owner, revision, next)
        .await
    {
        Ok(next) => next,
        Err(error) => {
            managed.flags.faulted.store(true, Ordering::Release);
            return Err(safe(error));
        }
    };
    drop(record);
    let mut applied = false;
    for _ in 0..3 {
        let mut current = controller.snapshot().map_err(permission_error)?;
        current.config.overrides = config.overrides.clone();
        current.config.review = config.review;
        current.config.review_model = config.review_model.clone();
        match managed.session.replace_permissions_with_review(
            current.revision,
            current.config,
            review_client.clone(),
        ) {
            Ok(_) => {
                applied = true;
                break;
            }
            Err(microcrab_session::policy::PermissionError::StalePolicy) => continue,
            Err(error) => {
                managed.flags.faulted.store(true, Ordering::Release);
                managed
                    .session
                    .interrupt_with_reason(microcrab_session::InterruptReason::StateReplaced);
                return Err(permission_error(error));
            }
        }
    }
    if !applied {
        managed.flags.faulted.store(true, Ordering::Release);
        managed
            .session
            .interrupt_with_reason(microcrab_session::InterruptReason::StateReplaced);
        return Err(WireError::new(
            "revision_conflict",
            "Permission changed during durable publication; reopen to reconcile",
        ));
    }
    permission_projection(managed)
}
