//! Authorized audit reads do not assemble a runtime or require a connected Host.
#[cfg(test)]
mod tests;
#[cfg(all(test, feature = "storage-file"))]
pub(super) mod fixture;

use super::{Manager, hub::Hub};
use microcrab_creator::audit::{AuditQuery, AuditQueryResult, CommitObserver};
use microcrab_protocol::application::WireError;
use std::sync::Arc;

pub(super) struct Request {
    pub selector: AuditQuery,
    pub child_session_id: Option<String>,
    pub internal_assistants: bool,
}
impl<'de> serde::Deserialize<'de> for Request {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // serde flatten can swallow unknown fields instead of applying the inner
        // selector's deny_unknown_fields. Remove only the server-owned scope and
        // let the authoritative creator DTO validate every remaining selector.
        let mut fields =
            <serde_json::Map<String, serde_json::Value> as serde::Deserialize>::deserialize(
                deserializer,
            )?;
        let child_session_id = fields
            .remove("child_session_id")
            .map(serde_json::from_value::<Option<String>>)
            .transpose()
            .map_err(serde::de::Error::custom)?
            .flatten();
        let internal_assistants = fields
            .remove("internal_assistants")
            .map(serde_json::from_value::<bool>)
            .transpose()
            .map_err(serde::de::Error::custom)?
            .unwrap_or(false);
        let selector = serde_json::from_value(serde_json::Value::Object(fields))
            .map_err(serde::de::Error::custom)?;
        Ok(Self {
            selector,
            child_session_id,
            internal_assistants,
        })
    }
}

pub(super) async fn query(
    manager: &Manager,
    owner: &str,
    session_id: &str,
    request: Request,
) -> Result<AuditQueryResult, WireError> {
    let Request {
        selector,
        child_session_id,
        internal_assistants,
    } = request;
    if child_session_id.as_ref().is_some_and(|id| {
        id.len() != 16
            || !id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }) {
        return Err(WireError::new(
            "invalid_params",
            "Invalid child Session identity",
        ));
    }
    // Preserve canonical visibility without selected_record's legacy migration.
    if !crate::config::valid_id(session_id) {
        return Err(super::unavailable());
    }
    let record = manager
        .directory
        .get(owner, session_id)
        .await
        .map_err(|error| match error {
            microcrab_session::Error::Denied(_) => super::unavailable(),
            error => super::safe(error),
        })?
        .ok_or_else(super::unavailable)?;
    if !manager.project_visible(&record).await {
        return Err(super::unavailable());
    }
    let sessions = manager.config.data_dir.join("sessions");
    let directory = sessions.join(record.id);
    let is_child = child_session_id.is_some();
    let audit_id = child_session_id
        .clone()
        .unwrap_or_else(|| session_id.to_owned());
    let directory = tokio::task::spawn_blocking(move || {
        if directory.try_exists().map_err(|_| {
            microcrab_auditor::AuditorError("audit directory metadata failed".into())
        })? {
            let root = sessions.canonicalize().map_err(|_| {
                microcrab_auditor::AuditorError("audit sessions root unavailable".into())
            })?;
            let actual = directory.canonicalize().map_err(|_| {
                microcrab_auditor::AuditorError("audit session directory unavailable".into())
            })?;
            if actual.parent() != Some(root.as_path()) {
                return Err(microcrab_auditor::AuditorError(
                    "audit session directory escapes startup sessions root".into(),
                ));
            }
        }
        let directory = if let Some(child) = child_session_id {
            let children = directory.join("subsessions");
            let child_directory = children.join(child);
            if child_directory.try_exists().map_err(|_| {
                microcrab_auditor::AuditorError("audit child metadata failed".into())
            })? {
                let parent_root = directory.canonicalize().map_err(|_| {
                    microcrab_auditor::AuditorError("audit parent directory unavailable".into())
                })?;
                let children_root = children.canonicalize().map_err(|_| {
                    microcrab_auditor::AuditorError("audit children directory unavailable".into())
                })?;
                let child_root = child_directory.canonicalize().map_err(|_| {
                    microcrab_auditor::AuditorError("audit child directory unavailable".into())
                })?;
                if children_root.parent() != Some(parent_root.as_path())
                    || child_root.parent() != Some(children_root.as_path())
                {
                    return Err(microcrab_auditor::AuditorError(
                        "audit child directory escapes authorized parent".into(),
                    ));
                }
            }
            child_directory
        } else {
            directory
        };
        Ok::<_, microcrab_auditor::AuditorError>(directory)
    })
    .await
    .map_err(|_| WireError::new("audit_unavailable", "Audit path worker failed"))?
    .map_err(|error| WireError::new("audit_unavailable", error.to_string()))?;
    let audit_source = source_with_storage(
        &manager.storage,
        owner,
        session_id,
        &audit_id,
    );
    if is_child {
        let scoped = audit_source
            .revision()
            .await
            .map_err(|error| WireError::new("audit_unavailable", error.to_string()))?
            .is_some();
        if !scoped {
            // A foreign/missing child must not cause even detached Journal reads
            // outside the authorized parent scope. The common reader supplies the
            // ordinary Missing response without materializing another session.
            let result = if internal_assistants {
                microcrab_creator::audit::query_internal(audit_source, &selector).await
            } else {
                microcrab_creator::audit::query(audit_source, &selector).await
            };
            return result.map_err(|error| WireError::new("audit_unavailable", error.to_string()));
        }
    }
    // A live parent supplies the exact in-flight anchor. Inspection never
    // activates a Session or holds a runtime lock across an ancestry walk.
    let live_anchor = async || {
        if is_child {
            return None;
        }
        let slot = manager
            .registry
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(session_id)
            .cloned()?;
        let active = slot.active.lock().await;
        active.as_ref().map(|managed| managed.journal.history_anchor())
    };
    let live = live_anchor().await;
    let mut anchor = microcrab_storage::history::AuditAnchor::default();
    if let Some(current) = &live {
        anchor = current.lock().unwrap_or_else(|error| error.into_inner()).clone();
    } else if let Some(point) = manager
        .child_checkpoint(&directory, &audit_id)
        .await
        .map_err(|_| WireError::new("audit_unavailable", "Selected Journal head is unavailable"))?
    {
        anchor.history_head = Some(point.cursor.checkpoint_id);
        anchor.request_head = point.checkpoint.request_head;
    }
    let needs_ancestry = internal_assistants
        || selector.subagent.is_some()
        || (selector.tool_call_id.is_some() && selector.turn.is_some() && selector.round.is_some());
    let history_ancestry = if needs_ancestry && let Some(head) = anchor.history_head.clone() {
        let ancestry = microcrab_storage::inspect_request_heads(
            manager.storage.runtime_port(),
            owner,
            &audit_id,
            &head,
        )
        .await
        .map(|rows| rows.into_iter().map(|(c, _)| c).collect::<Vec<String>>());
        ancestry.map_err(|error| {
            use microcrab_session::Error;
            let (category, message) = match error {
                Error::Limit(_) => ("budget", "Selected Journal ancestry needs more verification work"),
                Error::Busy => ("busy", "Selected Journal ancestry verification is busy"),
                Error::Json(_) | Error::Config(_) | Error::Audit(_) | Error::Protocol(_) =>
                    ("invalid_or_missing", "Selected Journal ancestry has missing or invalid evidence"),
                _ => ("storage", "Selected Journal ancestry is unavailable"),
            };
            tracing::warn!(event = "audit.ancestry.failed", category, "Selected audit ancestry could not be verified");
            let mut wire = WireError::new("audit_unavailable", message);
            wire.details = Some(Box::new(serde_json::json!({"category":category})));
            wire
        })?
    } else {
        Vec::new()
    };
    let selected = anchor.clone();
    let result = if internal_assistants {
        microcrab_creator::audit::query_internal_selected_with_ancestry(
            audit_source,
            &selector,
            anchor.request_head.as_deref(),
            anchor.history_head.as_deref(),
            &history_ancestry,
        )
        .await
    } else if needs_ancestry && (anchor.request_head.is_some() || anchor.history_head.is_some()) {
        microcrab_creator::audit::query_selected_with_ancestry(
            audit_source,
            &selector,
            anchor.request_head.as_deref(),
            anchor.history_head.as_deref(),
            &history_ancestry,
        )
        .await
    } else if anchor.request_head.is_some() || anchor.history_head.is_some() {
        microcrab_creator::audit::query_selected(
            audit_source,
            &selector,
            anchor.request_head.as_deref(),
            anchor.history_head.as_deref(),
        )
        .await
    } else {
        microcrab_creator::audit::query(audit_source, &selector).await
    }
    .map_err(|error| WireError::new("audit_unavailable", error.to_string()))?;
    if needs_ancestry {
        let unchanged = match (live, live_anchor().await) {
            (Some(before), Some(after)) if Arc::ptr_eq(&before, &after) => {
                let current = after.lock().unwrap_or_else(|error| error.into_inner());
                current.history_head == selected.history_head
                    && current.request_head == selected.request_head
                    && current.display_lineage == selected.display_lineage
            }
            (None, None) => {
                use microcrab_storage::ir::{JournalPort, OwnerScope};
                let unavailable = |_| WireError::new("audit_unavailable", "Cannot verify selected Journal head");
                let scope = OwnerScope::new(owner).map_err(unavailable)?;
                let current = JournalPort::get_head(manager.storage.backend().as_ref(), &scope, &audit_id)
                    .await
                    .map_err(unavailable)?;
                current.and_then(|head| head.selected).map(|id| id.to_hex()) == selected.history_head
            }
            _ => false,
        };
        if !unchanged {
            return Err(WireError::new(
                "audit_unavailable",
                "Journal selection changed during audit inspection",
            ));
        }
    }
    Ok(result)
}

/// Writer callbacks occur after sync_all, rather than before the writer queue.
pub(super) fn observer(hub: Arc<Hub>) -> CommitObserver {
    Arc::new(move |commit| {
        if let Ok(value) = serde_json::to_value(commit) {
            hub.publish(super::SessionRuntimeEvent::AuditAvailable(value));
        }
    })
}

/// One resolved backend supplies every audit consumer; owner/root pins are never
/// inferred from a child-controlled path.
pub(super) fn source_with_storage(
    storage: &crate::storage::app::AppStorage,
    owner: &str,
    root: &str,
    session: &str,
) -> microcrab_storage::audit::AuditHandle {
    let scope = microcrab_storage::audit::AuditScope::new(owner, root, session);
    microcrab_storage::audit::AuditHandle::new(storage.runtime_port(), scope)
}

#[cfg(all(test, feature = "storage-sqlite"))]
mod sqlite_tests;
