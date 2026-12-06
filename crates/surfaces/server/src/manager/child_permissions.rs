//! Owner-authorized live inspection, persistence, and editing of child Session permissions.
use super::{Manager, safe, unavailable};
use microcrab_permission::{DelegatedGrant, Permission, PermissionConfig, PolicySnapshot};
use microcrab_protocol::application::WireError;
use microcrab_session::{
    Error, Session,
    policy::{PermissionController, PermissionError},
    state::communication::SessionInteraction,
};
use microcrab_storage::{configuration::Configuration, history::RestorePoint};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
};

pub(super) const CHILD_PERMISSIONS_NAMESPACE: &str = "child_permissions";

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct StoredChildPermissions {
    pub revision: u64,
    #[serde(default)]
    pub overrides: Vec<Permission>,
    #[serde(default)]
    pub delegated_grants: Vec<DelegatedGrant>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct GetChildPermission {
    pub session_id: String,
    pub child_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct UpdateChildPermission {
    pub session_id: String,
    pub child_id: String,
    pub expected_revision: u64,
    #[serde(default)]
    pub overrides: Vec<Permission>,
    #[serde(default)]
    pub revoke_grant_ids: Vec<String>,
}

pub(super) fn is_child_editable(
    status: &str,
    interaction: Option<SessionInteraction>,
    accepts_user_input: bool,
    has_checkpoint: bool,
) -> bool {
    if matches!(status, "pending" | "queued" | "running" | "waiting") {
        return true;
    }
    interaction == Some(SessionInteraction::Persistent) && (accepts_user_input || has_checkpoint)
}

pub(super) async fn hydrate_live_child(
    configuration: &dyn Configuration,
    owner: &str,
    child: &Session,
) -> Result<(), Error> {
    let child_id = child.process_control().session_id().to_owned();
    let Some(record) = configuration
        .get(owner, CHILD_PERMISSIONS_NAMESPACE, &child_id)
        .await?
    else {
        return Ok(());
    };
    let Some(value) = record.value else {
        return Ok(());
    };
    let stored: StoredChildPermissions = serde_json::from_value(value)?;
    let controller = child.permission_controller();
    let current = controller
        .snapshot()
        .map_err(|e| Error::config_with_private(e.public_reason(), e.to_string()))?;
    if current.config.overrides != stored.overrides {
        let mut next = current.config.clone();
        next.overrides = stored.overrides;
        child
            .replace_permissions(current.revision, next)
            .map_err(|e| Error::config_with_private(e.public_reason(), e.to_string()))?;
    }
    let existing = controller
        .delegated_grants()
        .map_err(|e| Error::config_with_private(e.public_reason(), e.to_string()))?;
    for grant in stored.delegated_grants {
        if !existing.iter().any(|g| g.grant_id == grant.grant_id) {
            controller
                .install_delegated_grant(grant)
                .map_err(|e| Error::config_with_private(e.public_reason(), e.to_string()))?;
        }
    }
    Ok(())
}

pub(super) async fn sync_live_child_permissions(
    configuration: &dyn Configuration,
    owner: &str,
    child_id: &str,
    controller: &PermissionController,
) -> Result<(), String> {
    let snap = controller.snapshot().map_err(|e| e.to_string())?;
    let grants = controller.delegated_grants().map_err(|e| e.to_string())?;
    let existing = configuration
        .get(owner, CHILD_PERMISSIONS_NAMESPACE, child_id)
        .await
        .map_err(|e| e.to_string())?;
    if grants.is_empty() && snap.config.overrides.is_empty() && existing.is_none() {
        return Ok(());
    }
    let next = StoredChildPermissions {
        revision: snap.revision,
        overrides: snap.config.overrides,
        delegated_grants: grants,
    };
    if let Some(ref record) = existing
        && let Some(ref value) = record.value
        && let Ok(current) = serde_json::from_value::<StoredChildPermissions>(value.clone())
        && current.overrides == next.overrides
        && current.delegated_grants == next.delegated_grants
        && current.revision == next.revision
    {
        return Ok(());
    }
    let expected = existing.as_ref().map_or(0, |r| r.revision);
    let value = serde_json::to_value(next).map_err(|e| e.to_string())?;
    configuration
        .compare_exchange(
            owner,
            CHILD_PERMISSIONS_NAMESPACE,
            child_id,
            expected,
            Some(value),
        )
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn live_controller(
    controllers: &Mutex<HashMap<String, Weak<PermissionController>>>,
    child_id: &str,
) -> Option<Arc<PermissionController>> {
    let mut guard = controllers.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(weak) = guard.get(child_id) {
        if let Some(arc) = weak.upgrade() {
            return Some(arc);
        }
        guard.remove(child_id);
    }
    None
}

fn inherited_summary(snapshot: Option<&PolicySnapshot>) -> Value {
    match snapshot {
        Some(snap) => json!({
            "initialization": snap.config.initialization,
            "defaults": snap.config.defaults,
            "agent": snap.config.agent,
            "mode": snap.config.mode,
            "provider_defaults": snap.config.provider_defaults,
            "parent_overrides": snap.config.overrides,
        }),
        None => Value::Null,
    }
}

fn effective_summary(
    inherited: &Value,
    overrides: &[Permission],
    grants: &[DelegatedGrant],
) -> Value {
    let active_grants: Vec<&DelegatedGrant> = grants.iter().filter(|g| !g.revoked).collect();
    json!({
        "inherited": inherited,
        "overrides": overrides,
        "active_delegated_grants": active_grants,
    })
}

async fn decisions_for_child(
    _manager: &Manager,
    parent_managed: Option<&Arc<super::Managed>>,
    parent_dir: &Path,
    child_id: &str,
) -> Vec<Value> {
    if let Some(managed) = parent_managed {
        return managed
            .client_tools
            .decisions_for_session("permission", child_id);
    }
    let dir = parent_dir.to_owned();
    let cid = child_id.to_owned();
    tokio::task::spawn_blocking(move || super::client_tools::decisions_in_dir(&dir, "permission", &cid))
        .await
        .ok()
        .and_then(|res| res.ok())
        .unwrap_or_default()
}

struct ChildPolicyContext {
    parent_dir: PathBuf,
    parent_managed: Option<Arc<super::Managed>>,
    _live_session: Option<Session>,
    live_controller: Option<Arc<PermissionController>>,
    agent: String,
    mode: Option<String>,
    interaction: Option<SessionInteraction>,
    accepts_user_input: bool,
    status: String,
    has_checkpoint: bool,
    _checkpoint_point: Option<RestorePoint>,
}

async fn resolve_child_context(
    manager: &Manager,
    owner: &str,
    parent_id: &str,
    child_id: &str,
) -> Result<ChildPolicyContext, WireError> {
    if !super::child_inspection::valid_child(child_id) {
        return Err(WireError::new(
            "invalid_params",
            "Invalid child Session identity",
        ));
    }
    let record = manager.child_parent(owner, parent_id).await?;
    let sessions = manager.config.data_dir.join("sessions");
    let pid = record.id.clone();
    let cid = child_id.to_owned();
    let (parent_dir, child_dir) = tokio::task::spawn_blocking(move || {
        let parent = super::child_inspection::parent_path(&sessions, &pid)?;
        let child = super::child_inspection::child_path(&parent, &cid);
        Ok::<_, WireError>((parent, child))
    })
    .await
    .map_err(|_| super::child_inspection::read_error())??;

    let parent_managed = {
        let slot = manager
            .registry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&record.id)
            .cloned();
        if let Some(slot) = slot {
            slot.active.lock().await.clone()
        } else {
            None
        }
    };

    let parent_point = manager.child_checkpoint(&parent_dir, &record.id).await.ok().flatten();
    let binding = manager
        .parent_child_executions(&record.id, parent_point.as_ref())
        .await
        .remove(child_id);
    let receipt = parent_point
        .as_ref()
        .and_then(|point| super::child_inspection::receipts(&point.checkpoint.recover).remove(child_id));
    let checkpoint_point = match child_dir {
        Ok(ref dir) => manager.child_checkpoint(dir, child_id).await.ok().flatten(),
        Err(_) => None,
    };

    let live_ctrl = parent_managed
        .as_ref()
        .and_then(|m| live_controller(&m.live_child_controllers, child_id));

    let agent = checkpoint_point
        .as_ref()
        .and_then(|p| p.checkpoint.recover.agent.as_ref())
        .and_then(|a| a.name().map(str::to_owned))
        .or_else(|| binding.as_ref().map(|b| b.target.clone()))
        .or_else(|| {
            receipt
                .as_ref()
                .and_then(|r| r["subagent"].as_str().map(str::to_owned))
        })
        .unwrap_or_else(|| child_id.to_owned());

    let live_session = parent_managed
        .as_ref()
        .and_then(|m| m.session.inspect_child(child_id, &agent).ok());
    let live_ctrl = live_ctrl.or_else(|| live_session.as_ref().map(|s| s.permission_controller()));

    if binding.is_none()
        && receipt.is_none()
        && checkpoint_point.is_none()
        && live_session.is_none()
        && live_ctrl.is_none()
    {
        return Err(unavailable());
    }

    let interaction = live_session
        .as_ref()
        .and_then(|s| s.communication_identity().map(|c| c.interaction))
        .or_else(|| {
            checkpoint_point
                .as_ref()
                .and_then(|p| p.checkpoint.recover.state.communication.as_ref())
                .map(|c| c.identity.interaction)
        });
    let accepts_user_input = if let Some(ref m) = parent_managed {
        m.session.child_accepts_user_input(child_id).unwrap_or(false)
    } else {
        interaction == Some(SessionInteraction::Persistent) && checkpoint_point.is_some()
    };
    let status = binding
        .as_ref()
        .map(|b| b.status.clone())
        .unwrap_or_else(|| {
            if receipt.is_some() {
                "completed".into()
            } else {
                "unknown".into()
            }
        });
    let mode = live_session
        .as_ref()
        .and_then(|s| s.state().selected_mode)
        .or_else(|| {
            checkpoint_point
                .as_ref()
                .and_then(|p| p.checkpoint.recover.state.selected_mode.clone())
        });

    Ok(ChildPolicyContext {
        parent_dir,
        parent_managed,
        _live_session: live_session,
        live_controller: live_ctrl,
        agent,
        mode,
        interaction,
        accepts_user_input,
        status,
        has_checkpoint: checkpoint_point.is_some(),
        _checkpoint_point: checkpoint_point,
    })
}

pub(super) async fn inspect_child_permission(
    manager: &Manager,
    owner: &str,
    parent_id: &str,
    child_id: &str,
) -> Result<Value, WireError> {
    let ctx = resolve_child_context(manager, owner, parent_id, child_id).await?;
    let editable = is_child_editable(
        &ctx.status,
        ctx.interaction,
        ctx.accepts_user_input,
        ctx.has_checkpoint,
    );

    let parent_snap = ctx
        .parent_managed
        .as_ref()
        .and_then(|m| m.session.permission_controller().snapshot().ok());
    let stored = manager
        .configuration
        .get(owner, CHILD_PERMISSIONS_NAMESPACE, child_id)
        .await
        .map_err(safe)?
        .and_then(|r| r.value)
        .map(serde_json::from_value::<StoredChildPermissions>)
        .transpose()
        .map_err(|_| WireError::new("child_unavailable", "Stored child permissions are corrupt"))?;

    let (revision, child_snap, overrides, delegated_grants) = if let Some(ref ctrl) = ctx.live_controller {
        let snap = ctrl.snapshot().map_err(|e| WireError::new("invalid_state", e.to_string()))?;
        let grants = ctrl
            .delegated_grants()
            .map_err(|e| WireError::new("invalid_state", e.to_string()))?;
        let overrides = snap.config.overrides.clone();
        (snap.revision, Some(snap), overrides, grants)
    } else if let Some(stored) = stored {
        (stored.revision, None, stored.overrides, stored.delegated_grants)
    } else {
        (0, None, Vec::new(), Vec::new())
    };

    let inherited_rules = inherited_summary(child_snap.as_ref().or(parent_snap.as_ref()));
    let effective_permissions = effective_summary(&inherited_rules, &overrides, &delegated_grants);
    let recorded_decisions = decisions_for_child(
        manager,
        ctx.parent_managed.as_ref(),
        &ctx.parent_dir,
        child_id,
    )
    .await;

    Ok(json!({
        "revision": revision,
        "editable": editable,
        "controlling_session_id": parent_id,
        "parent_session_id": parent_id,
        "child_id": child_id,
        "agent": ctx.agent,
        "mode": ctx.mode,
        "interaction": ctx.interaction,
        "status": ctx.status,
        "effective_permissions": effective_permissions,
        "inherited_rules": inherited_rules,
        "user_overrides": overrides,
        "delegated_grants": delegated_grants,
        "recorded_decisions": recorded_decisions,
    }))
}

pub(super) async fn update_child_permission(
    manager: &Manager,
    owner: &str,
    params: UpdateChildPermission,
) -> Result<Value, WireError> {
    let ctx = resolve_child_context(manager, owner, &params.session_id, &params.child_id).await?;
    let editable = is_child_editable(
        &ctx.status,
        ctx.interaction,
        ctx.accepts_user_input,
        ctx.has_checkpoint,
    );
    if !editable {
        return Err(WireError::new(
            "child_not_editable",
            "Finished child cannot resume and its permissions cannot be edited",
        ));
    }
    let validation_config = ctx
        .live_controller
        .as_ref()
        .and_then(|c| c.snapshot().ok())
        .or_else(|| {
            ctx.parent_managed
                .as_ref()
                .and_then(|m| m.session.permission_controller().snapshot().ok())
        })
        .map(|s| s.config)
        .unwrap_or_default();
    let candidate = PermissionConfig {
        overrides: params.overrides.clone(),
        ..validation_config
    };
    microcrab_permission::validate(&candidate)
        .map_err(|error| WireError::new("invalid_params", error.to_string()))?;

    let existing_record = manager
        .configuration
        .get(owner, CHILD_PERMISSIONS_NAMESPACE, &params.child_id)
        .await
        .map_err(safe)?;
    let cfg_rev = existing_record.as_ref().map_or(0, |r| r.revision);

    let next_stored = if let Some(ref ctrl) = ctx.live_controller {
        let (next_snap, next_grants) = ctrl
            .replace_child_policy(
                params.expected_revision,
                params.overrides,
                &params.revoke_grant_ids,
            )
            .map_err(|error| match error {
                PermissionError::StalePolicy => {
                    WireError::new("revision_conflict", "Child permission revision changed")
                }
                other => WireError::new("invalid_params", other.public_reason()),
            })?;
        StoredChildPermissions {
            revision: next_snap.revision,
            overrides: next_snap.config.overrides,
            delegated_grants: next_grants,
        }
    } else {
        let mut current = existing_record
            .and_then(|r| r.value)
            .map(serde_json::from_value::<StoredChildPermissions>)
            .transpose()
            .map_err(|_| WireError::new("child_unavailable", "Stored child permissions are corrupt"))?
            .unwrap_or_default();
        if current.revision != params.expected_revision {
            return Err(WireError::new(
                "revision_conflict",
                "Child permission revision changed",
            ));
        }
        for id in &params.revoke_grant_ids {
            let Some(grant) = current
                .delegated_grants
                .iter_mut()
                .find(|g| &g.grant_id == id)
            else {
                return Err(WireError::new(
                    "invalid_params",
                    format!("Unknown delegated grant: {id}"),
                ));
            };
            grant.revoked = true;
        }
        current.overrides = params.overrides;
        current.revision = current
            .revision
            .checked_add(1)
            .ok_or_else(|| WireError::new("revision_conflict", "Child permission revision exhausted"))?;
        current
    };

    let value = serde_json::to_value(&next_stored)
        .map_err(|_| WireError::new("internal_error", "Failed to serialize child permissions"))?;
    manager
        .configuration
        .compare_exchange(
            owner,
            CHILD_PERMISSIONS_NAMESPACE,
            &params.child_id,
            cfg_rev,
            Some(value),
        )
        .await
        .map_err(safe)?;

    let projection =
        inspect_child_permission(manager, owner, &params.session_id, &params.child_id).await?;
    if let Some(managed) = ctx.parent_managed {
        managed.hub.publish(super::SessionRuntimeEvent::ChildPermissionUpdated(
            projection.clone(),
        ));
    }
    Ok(projection)
}

#[cfg(test)]
#[path = "child_permissions_tests.rs"]
mod tests;
