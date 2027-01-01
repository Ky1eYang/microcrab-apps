//! Durable defaults and explicit Session application. Saves never mutate other
//! live Sessions; desired/applied revisions remain separate on a safe deferral.
mod variables;
use super::{Managed, Manager, safe};
use crate::config::settings::{OWNER_LIMIT_FIELDS, SettingsOverrides, limits, projected_limits};
use crate::storage::domain::{SessionRecord, configuration::ConfigurationRecord};
use microcrab_protocol::application::{Command, WireError};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Read {
    #[serde(default)]
    project_id: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Write {
    expected_revision: u64,
    overrides: SettingsOverrides,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    operation_id: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReferencesWrite {
    project_id: String,
    #[serde(default)]
    ref_ids: Vec<String>,
    #[serde(default)]
    expected_revision: Option<u64>,
    #[serde(default)]
    operation_id: Option<String>,
}
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Refresh {
    #[serde(default)]
    project_revision: Option<u64>,
}
fn configuration_error(error: microcrab_session::Error) -> WireError {
    if matches!(&error,microcrab_session::Error::Protocol(reason) if reason.public_reason() == Some("configuration revision conflict; reload before saving"))
    {
        WireError::new("revision_conflict", error.diagnostic_reason())
    } else {
        safe(error)
    }
}
fn invalid(message: impl Into<String>) -> WireError {
    WireError::new("invalid_params", message)
}
fn parse<T: serde::de::DeserializeOwned>(params: Value) -> Result<T, WireError> {
    serde_json::from_value(params)
        .map_err(|e| invalid(microcrab_protocol::diagnostic::json_reason(&e)))
}
fn overrides(record: Option<&ConfigurationRecord>) -> Result<SettingsOverrides, WireError> {
    record
        .and_then(|r| r.value.clone())
        .map(SettingsOverrides::from_stored)
        .transpose()
        .map(|v| v.unwrap_or_default())
        .map_err(|_| {
            WireError::new(
                "configuration_unavailable",
                "Stored settings schema cannot be decoded",
            )
        })
}
impl Manager {
    pub(super) async fn output_token_cap(
        &self,
        record: &SessionRecord,
    ) -> Result<(u32, &'static str), WireError> {
        const KEY: &str = "max_output_tokens";
        let mut cap = (
            self.config.active_limit_ceilings().max_output_tokens,
            "administrator_ceiling",
        );
        let mut restrict = |settings: &SettingsOverrides, source| {
            if let Some(value) = settings.limits.get(KEY).copied()
                && value < u64::from(cap.0)
            {
                cap = (value as u32, source);
            }
        };
        restrict(&self.config.session_defaults, "administrator");
        let layers = [
            Some(("settings", "user", "owner")),
            record
                .project_id
                .as_deref()
                .map(|id| ("project_settings", id, "project")),
            Some(("session_settings", record.id.as_str(), "session")),
        ];
        for (kind, target, source) in layers.into_iter().flatten() {
            let stored = self
                .configuration
                .get(&record.owner, kind, target)
                .await
                .map_err(configuration_error)?;
            restrict(&overrides(stored.as_ref())?, source);
        }
        Ok(cap)
    }

    pub(super) async fn effective_settings(
        &self,
        owner: &str,
        project: Option<&str>,
        session: Option<&str>,
    ) -> Result<(SettingsOverrides, BTreeMap<String, String>), WireError> {
        let mut result = self.config.session_defaults.clone();
        let mut sources = BTreeMap::new();
        for key in OWNER_LIMIT_FIELDS {
            sources.insert(format!("limits.{key}"), "admin".into());
        }
        for key in [
            "model_selection",
            "functional_generate",
            "delegate_generate",
            "functional_decision",
            "agent",
            "mode",
            "permissions",
            "review",
            "auto_compaction",
            "auto_naming",
            "system_template",
            "compact_template",
            "auto_compact_template",
            "rename_template",
            "action_review_template",
            "client_prompt",
        ] {
            sources.insert(key.into(), "admin".into());
        }
        let mut records = vec![(
            "user",
            self.configuration
                .get(owner, "settings", "user")
                .await
                .map_err(configuration_error)?,
        )];
        if let Some(project) = project {
            records.push((
                "project",
                self.configuration
                    .get(owner, "project_settings", project)
                    .await
                    .map_err(configuration_error)?,
            ));
        }
        if let Some(session) = session {
            records.push((
                "session",
                self.configuration
                    .get(owner, "session_settings", session)
                    .await
                    .map_err(configuration_error)?,
            ));
        }
        for (source, record) in records {
            let value = overrides(record.as_ref())?;
            for key in value.limits.keys() {
                sources.insert(format!("limits.{key}"), source.into());
            }
            let json =
                serde_json::to_value(&value).map_err(|_| invalid("Cannot encode settings"))?;
            for (key, _) in json.as_object().expect("Settings is object") {
                if key != "limits" {
                    sources.insert(key.clone(), source.into());
                }
            }
            result.overlay(&value);
        }
        if let Some(session) = session {
            let record = session_record(self, owner, session).await?;
            freeze_prompts(self, &mut result, &record).await?;
            for key in PROMPT_KEYS {
                sources.insert((*key).into(), "session".into());
            }
        }
        result
            .validate(&self.config.active_limit_ceilings())
            .map_err(invalid)?;
        Ok((result, sources))
    }
}
const PROMPT_KEYS: &[&str] = &[
    "system_template",
    "compact_template",
    "auto_compact_template",
    "rename_template",
    "action_review_template",
    "client_prompt",
];

async fn freeze_prompts(
    manager: &Manager,
    settings: &mut SettingsOverrides,
    record: &crate::storage::domain::SessionRecord,
) -> Result<(), WireError> {
    let _open = manager.journal_open_gate(&record.id).lock_owned().await;
    let frozen = if let Some(managed) = active(manager, &record.id).await {
        managed.session.prompt_config().clone()
    } else {
        let directory = manager.config.data_dir.join("sessions").join(&record.id);
        let selected = manager.child_checkpoint(&directory, &record.id).await?;
        super::prompt_defaults::retained(
            record.prompt_config.clone().unwrap_or_default(),
            selected.as_ref().map(|point| &point.checkpoint.recover),
            None,
        )
    };
    settings.system_template = Some(frozen.system_template);
    settings.compact_template = Some(frozen.compact_template);
    settings.auto_compact_template = Some(frozen.auto_compact_template);
    settings.rename_template = Some(frozen.rename_template);
    settings.action_review_template = Some(frozen.action_review_template);
    settings.client_prompt = Some(frozen.client_prompt);
    Ok(())
}

fn has_prompt_overrides(settings: &SettingsOverrides) -> bool {
    settings.system_template.is_some()
        || settings.compact_template.is_some()
        || settings.auto_compact_template.is_some()
        || settings.rename_template.is_some()
        || settings.action_review_template.is_some()
        || settings.client_prompt.is_some()
}

fn model_selection(
    manager: &Manager,
    settings: &SettingsOverrides,
) -> Option<microcrab_storage::ModelSelection> {
    settings
        .model_selection
        .clone()
        .or_else(|| super::model::default_selection(&manager.config))
}
fn resolve_mode(settings: &mut SettingsOverrides, managed: &Managed) -> Result<(), WireError> {
    if settings.mode.is_none() {
        settings.mode = managed
            .default_mode
            .clone()
            .map_err(|reason| WireError::new("configuration_default_unavailable", reason))?;
    }
    Ok(())
}
fn values(manager: &Manager, settings: &SettingsOverrides) -> Result<Value, WireError> {
    let mut value =
        serde_json::to_value(settings).map_err(|_| invalid("Cannot encode settings"))?;
    let prompts = serde_json::to_value(super::prompt_defaults::resolve(settings))
        .map_err(|_| invalid("Cannot encode effective prompt settings"))?;
    for key in PROMPT_KEYS {
        value[*key] = prompts[*key].clone();
    }
    value["functional_generate"] = json!(settings.functional_generate.clone().flatten());
    value["delegate_generate"] = json!(settings.delegate_generate.clone().flatten());
    value["functional_decision"] = json!(settings.functional_decision.clone().flatten());
    value["agent"] = json!(settings.agent);
    value["mode"] = json!(settings.mode);
    let resolved_limits =
        limits(&settings.limits, &manager.config.active_limit_ceilings()).map_err(invalid)?;
    value["limits"] =
        projected_limits(&resolved_limits).map_err(|_| invalid("Cannot encode limits"))?;
    value["model_selection"] = json!(model_selection(manager, settings));
    if settings.review.is_none() {
        value["review"] = json!(true);
    }
    if settings.permissions.is_none() {
        value["permissions"] = json!([]);
    }
    if settings.auto_compaction.is_none() {
        value["auto_compaction"] = json!(manager.config.auto_compaction);
    }
    if settings.auto_naming.is_none() {
        value["auto_naming"] = json!(manager.config.auto_rename);
    }
    Ok(value)
}
pub(super) async fn active(manager: &Manager, id: &str) -> Option<Arc<Managed>> {
    let slot = manager
        .registry
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(id)
        .cloned();
    if let Some(slot) = slot {
        slot.active.lock().await.clone()
    } else {
        None
    }
}
async fn session_record(
    manager: &Manager,
    owner: &str,
    id: &str,
) -> Result<crate::storage::domain::SessionRecord, WireError> {
    manager
        .directory
        .get(owner, id)
        .await
        .map_err(configuration_error)?
        .ok_or_else(|| {
            WireError::new(
                "not_found",
                "Session not found in authenticated owner namespace",
            )
        })
}
pub(super) async fn command(
    manager: &Manager,
    owner: &str,
    command: &Command,
) -> Result<Value, WireError> {
    let method = command.method.as_str();
    if method.starts_with("project.references.") {
        let (project, next_ids, op_id) = if method.ends_with(".set") {
            let p: ReferencesWrite = parse(command.params.clone())?;
            let _ = p.expected_revision;
            (p.project_id, Some(p.ref_ids), p.operation_id)
        } else {
            let p: Read = parse(command.params.clone())?;
            (
                p.project_id.ok_or_else(|| invalid("project_id required"))?,
                None,
                None,
            )
        };
        manager.editable_project(owner, &project).await?;
        let mut acknowledgement = None;
        if let Some(ref_ids) = next_ids {
            if ref_ids.len() > 256 {
                return Err(invalid("Project references exceed 256 mounts"));
            }
            for ref_id in &ref_ids {
                if !microcrab_session::state::reference::valid_library_id(ref_id) {
                    return Err(invalid("Invalid personal library reference id"));
                }
            }
            // Legacy callers lack a stable retry key, but still replace the whole
            // set under the same transaction and owner fence as keyed requests.
            let requested = op_id.as_ref().map(|_| {
                ref_ids
                    .iter()
                    .cloned()
                    .collect::<std::collections::BTreeSet<_>>()
            });
            let op_id = op_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
            let mutation =
                crate::storage::orchestrator::receipts::OwnerMutation::ProjectReferencesSet {
                    project_id: project.clone(),
                    ref_ids,
                };
            let wire_error = |e| match e {
                microcrab_storage::ir::StoreError::Conflict(_) => WireError::new(
                    "conflict",
                    "Operation is already bound to a different request",
                ),
                other => super::library::library_wire_error(
                    crate::storage::orchestrator::map_store_error(other),
                ),
            };
            let binding = mutation
                .canonical_binding(&op_id, owner)
                .map_err(wire_error)?;
            let outcome = manager
                .storage
                .backend()
                .execute_owner_mutation_with_op(binding, mutation, super::now())
                .await
                .map_err(wire_error)?;
            acknowledgement = requested.map(|ids| (op_id, outcome.replayed, ids));
        }
        let items = manager
            .personal_library
            .list_project_mounts(owner, &project)
            .await
            .map_err(super::library::library_wire_error)?;
        let ref_ids: Vec<String> = items.iter().map(|item| item.id.clone()).collect();
        let mut view = json!({
            "project_id": project,
            "items": items,
            "ref_ids": ref_ids,
        });
        if let Some((op_id, replayed, requested)) = acknowledgement {
            // The immutable receipt proves the write. The returned view is a
            // fresh read and may already include another replacement.
            let matches =
                requested.len() == ref_ids.len() && ref_ids.iter().all(|id| requested.contains(id));
            view["operation_id"] = json!(op_id);
            view["replayed"] = json!(replayed);
            view["application"] = json!(if matches { "applied" } else { "superseded" });
        }
        return Ok(view);
    }
    if method == "session.references.refresh" {
        let p: Refresh = parse(command.params.clone())?;
        let id = command
            .session_id
            .as_deref()
            .ok_or_else(|| invalid("Session path required"))?;
        let record = session_record(manager, owner, id).await?;
        if let Some(project) = record.project_id.as_deref() {
            manager.editable_project(owner, project).await?;
        }
        let managed = active(manager, id).await.ok_or_else(|| {
            WireError::new(
                "closed",
                "Open the Session explicitly before refreshing references",
            )
        })?;
        let _gate = managed.commands.lock().await;
        ensure_mutable(&managed)?;
        managed
            .session
            .refresh_references()
            .await
            .map_err(super::library::library_wire_error)?;
        return Ok(json!({
            "project_revision": p.project_revision.unwrap_or(0),
            "applied": true,
            "boundary": "next_state_patch"
        }));
    }
    if matches!(
        method,
        "session.variables.patch" | "session.variables.operation"
    ) {
        return variables::command(manager, owner, command).await;
    }
    let is_session = method.starts_with("session.");
    let is_project = method.starts_with("project.");
    let write = method.ends_with(".set");
    let (project_id, write, op_id) = if write {
        let p: Write = parse(command.params.clone())?;
        (
            p.project_id,
            Some((p.expected_revision, p.overrides)),
            p.operation_id,
        )
    } else {
        let p: Read = parse(command.params.clone())?;
        (p.project_id, None, None)
    };
    let id = if is_session {
        Some(
            command
                .session_id
                .as_deref()
                .ok_or_else(|| invalid("Session path required"))?,
        )
    } else {
        None
    };
    let record = if let Some(id) = id {
        Some(session_record(manager, owner, id).await?)
    } else {
        None
    };
    let project = if is_project {
        Some(
            project_id
                .as_deref()
                .ok_or_else(|| invalid("project_id required"))?,
        )
    } else {
        record.as_ref().and_then(|r| r.project_id.as_deref())
    };
    if let Some(project) = project {
        manager.editable_project(owner, project).await?;
    }
    let (kind, target) = if let Some(id) = id {
        ("session_settings", id)
    } else if is_project {
        ("project_settings", project.expect("project supplied"))
    } else {
        ("settings", "user")
    };
    if write.is_some()
        && let Some(id) = id
        && let Some(managed) = active(manager, id).await
    {
        ensure_mutable(&managed)?;
    }
    let mut application = "defaults_saved";
    let mut reason = None;
    let stored = if let Some((expected, mut next)) = write {
        if is_session && has_prompt_overrides(&next) {
            return Err(WireError::new(
                "configuration_rebuild_required",
                "Session prompt configuration is frozen; configure defaults and create a new Session to change it",
            ));
        }
        let (previous_session, existing_effective) = if is_session {
            let current = manager
                .configuration
                .get(owner, kind, target)
                .await
                .map_err(configuration_error)?;
            // If an operation_id is supplied and already committed, let the canonical
            // receipt check below observe the original outcome before enforcing current rev.
            let has_committed_op = if let Some(op_id) = op_id.as_deref()
                && let Ok(scope) = microcrab_storage::ir::OwnerScope::new(owner)
            {
                manager
                    .storage
                    .backend()
                    .get_operation(&scope, op_id)
                    .await
                    .map_err(|e| {
                        configuration_error(crate::storage::orchestrator::map_store_error(e))
                    })?
                    .is_some()
            } else {
                false
            };
            if !has_committed_op && current.as_ref().map_or(0, |value| value.revision) != expected {
                return Err(WireError::new(
                    "revision_conflict",
                    "configuration revision conflict; reload before saving",
                ));
            }
            let effective_record = manager
                .configuration
                .get(owner, "session_effective", target)
                .await
                .map_err(configuration_error)?;
            let existing_effective = effective_record
                .as_ref()
                .map(|entry| overrides(Some(entry)))
                .transpose()?;
            // Public Session edits cannot change these keys. Retain the original
            // sparse creation overrides even though the rest of this save replaces them.
            let previous = overrides(current.as_ref())?;
            next.system_template = previous.system_template.clone();
            next.compact_template = previous.compact_template.clone();
            next.auto_compact_template = previous.auto_compact_template.clone();
            next.rename_template = previous.rename_template.clone();
            next.action_review_template = previous.action_review_template.clone();
            next.client_prompt = previous.client_prompt.clone();
            (Some(previous), existing_effective)
        } else {
            (None, None)
        };
        next.validate(&manager.config.active_limit_ceilings())
            .map_err(invalid)?;
        let mut candidate = if is_project {
            manager.effective_settings(owner, None, None).await?.0
        } else if is_session {
            manager.effective_settings(owner, project, None).await?.0
        } else {
            manager.config.session_defaults.clone()
        };
        candidate.overlay(&next);
        if let Some((previous, existing_effective)) =
            previous_session.as_ref().zip(existing_effective.as_ref())
        {
            if next.functional_generate.is_none() && previous.functional_generate.is_none() {
                candidate.functional_generate = existing_effective.functional_generate.clone();
            }
            if next.delegate_generate.is_none() && previous.delegate_generate.is_none() {
                candidate.delegate_generate = existing_effective.delegate_generate.clone();
            }
            if next.functional_decision.is_none() && previous.functional_decision.is_none() {
                candidate.functional_decision = existing_effective.functional_decision.clone();
            }
        }
        if let Some(record) = record.as_ref() {
            freeze_prompts(manager, &mut candidate, record).await?;
        }
        candidate
            .validate(&manager.config.active_limit_ceilings())
            .map_err(invalid)?;
        if let Some(selection) = &candidate.model_selection {
            let resolved_main = super::providers::resolve(manager, owner, selection).await?;
            if resolved_main.resolved.provider.protocol.is_decision() {
                return Err(invalid(
                    "Native Decision models can only be assigned to functional_decision",
                ));
            }
        }
        super::model::validate_roles(manager, owner, &candidate).await?;
        let applying = if let Some(id) = id {
            active(manager, id).await
        } else {
            None
        };
        let _application_gate = if let Some(managed) = applying.as_ref() {
            let gate = managed.commands.lock().await;
            ensure_mutable(managed)?;
            resolve_mode(&mut candidate, managed)?;
            Some(gate)
        } else {
            None
        };
        let effective = values(manager, &candidate)?;
        let (stored, replayed, committed_rev) = if let Some(op_id) = op_id.as_deref() {
            let app_cfg = crate::storage::orchestrator::configuration::AppConfiguration::new(
                manager.storage.clone(),
            );
            let (receipt, replayed) = app_cfg
                .compare_exchange_with_op(
                    op_id,
                    owner,
                    kind,
                    target,
                    expected,
                    Some(json!(next)),
                    super::now(),
                )
                .await
                .map_err(|error| {
                    if let microcrab_session::Error::Protocol(reason) = &error
                        && matches!(
                            reason.public_reason(),
                            Some("stale configuration rev")
                                | Some("owner operation id bound to different request")
                                | Some("configuration revision conflict; reload before saving")
                        )
                    {
                        return WireError::new("revision_conflict", error.diagnostic_reason());
                    }
                    configuration_error(error)
                })?;
            let rec = manager
                .configuration
                .get(owner, kind, target)
                .await
                .map_err(configuration_error)?;
            let stored =
                rec.unwrap_or(crate::storage::domain::configuration::ConfigurationRecord {
                    owner: owner.to_owned(),
                    kind: kind.to_owned(),
                    target: target.to_owned(),
                    revision: receipt.committed_rev,
                    value: Some(json!(next)),
                });
            (stored, replayed, receipt.committed_rev)
        } else {
            let saved = manager
                .configuration
                .compare_exchange(owner, kind, target, expected, Some(json!(next)))
                .await
                .map_err(configuration_error)?;
            let rev = saved.revision;
            (saved, false, rev)
        };
        if let Some(id) = id {
            if replayed {
                // Replaying an already-committed operation MUST NOT overwrite a newer live
                // runtime configuration or claim "applied" without verifying `session_settings_applied`.
                let applied_rev = manager
                    .configuration
                    .get(owner, "session_settings_applied", id)
                    .await
                    .map_err(configuration_error)?
                    .and_then(|r| r.value)
                    .and_then(|v| v["revision"].as_u64())
                    .unwrap_or(0);
                if stored.revision > committed_rev {
                    application = "superseded";
                } else if applied_rev >= committed_rev {
                    application = "applied";
                } else {
                    application = "deferred";
                    reason =
                        Some("Committed settings were not yet applied to an active runtime".into());
                }
            } else if let Some(managed) = applying.as_ref() {
                match apply(manager, managed, &candidate, &effective).await {
                    Ok(()) => {
                        let publication = async {
                            let old = manager
                                .configuration
                                .get(owner, "session_settings_applied", id)
                                .await
                                .map_err(configuration_error)?;
                            manager
                                .configuration
                                .compare_exchange(
                                    owner,
                                    "session_settings_applied",
                                    id,
                                    old.as_ref().map_or(0, |r| r.revision),
                                    Some(json!({"revision":stored.revision})),
                                )
                                .await
                                .map_err(configuration_error)?;
                            Ok::<(), WireError>(())
                        }
                        .await;
                        if let Err(error) = publication {
                            return Err(quarantine(
                                managed,
                                stored.revision,
                                "applied revision publication",
                                error,
                            )
                            .await);
                        }
                        application = "applied";
                    }
                    Err(failure) => {
                        if failure.live_changed
                            || managed
                                .flags
                                .faulted
                                .load(std::sync::atomic::Ordering::Acquire)
                        {
                            return Err(quarantine(
                                managed,
                                stored.revision,
                                "live application or metadata publication",
                                failure.error,
                            )
                            .await);
                        }
                        application = "deferred";
                        reason = Some(failure.error.message);
                    }
                }
            } else {
                application = "deferred";
                reason = Some("Session is closed; open it explicitly and save Session settings again to apply".into());
            }
        }
        Some(stored)
    } else {
        manager
            .configuration
            .get(owner, kind, target)
            .await
            .map_err(configuration_error)?
    };
    let (mut effective, sources) = manager.effective_settings(owner, project, id).await?;
    if let Some(id) = id
        && let Some(managed) = active(manager, id).await
    {
        resolve_mode(&mut effective, &managed)?;
    }
    let desired = values(manager, &effective)?;
    let mut actual = if let Some(id) = id {
        let saved = manager
            .configuration
            .get(owner, "session_effective", id)
            .await
            .map_err(configuration_error)?;
        values(manager, &overrides(saved.as_ref())?)?
    } else {
        desired.clone()
    };
    if let Some(record) = record.as_ref() {
        let mut frozen = SettingsOverrides::default();
        freeze_prompts(manager, &mut frozen, record).await?;
        let frozen = serde_json::to_value(&frozen)
            .map_err(|_| invalid("Cannot encode frozen prompt settings"))?;
        for key in PROMPT_KEYS {
            actual[*key] = frozen[*key].clone();
        }
        actual["agent"] = json!(record.agent);
        actual["mode"] = json!(record.mode);
        actual["permissions"] = json!(record.permissions);
        actual["review"] = json!(record.review);
        actual["model_selection"] = json!(record.model_selection);
        actual["auto_compaction"] = json!(
            record
                .auto_compaction
                .clone()
                .unwrap_or_else(|| manager.config.auto_compaction.clone())
        );
    }
    let mut prompt_provenance: Option<microcrab_session::PromptProvenance> = None;
    let applied = if let Some(id) = id {
        let applied = manager
            .configuration
            .get(owner, "session_settings_applied", id)
            .await
            .map_err(configuration_error)?
            .and_then(|r| r.value)
            .and_then(|v| v["revision"].as_u64())
            .unwrap_or(0);
        if let Some(managed) = active(manager, id).await {
            prompt_provenance = Some(managed.session.prompt_provenance().clone());
            if managed
                .flags
                .faulted
                .load(std::sync::atomic::Ordering::Acquire)
            {
                application = "deferred";
                reason=Some("Session is quarantined after a configuration or persistence failure. These are current observations, not an applied acknowledgement. Close and reopen explicitly, inspect current and desired settings, and submit a new revisioned edit; do not replay the previous mutation.".into());
            }
            actual["limits"] = projected_limits(&managed.session.state().limits)
                .map_err(|_| invalid("Cannot encode limits"))?;
            actual["mode"] = json!(managed.session.state().selected_mode);
            actual["auto_naming"] = json!(
                managed
                    .naming
                    .auto
                    .load(std::sync::atomic::Ordering::Acquire)
            );
            let live_record = managed.record.lock().await;
            actual["agent"] = json!(live_record.agent);
            actual["auto_compaction"] =
                json!(managed.session.auto_compaction_policy().unwrap_or_default());
            drop(live_record);
            let snapshot = managed
                .session
                .permission_controller()
                .snapshot()
                .map_err(|_| WireError::new("revision_conflict", "Permission changed"))?;
            actual["permissions"] = json!(snapshot.config.overrides);
            let applied_roles = managed
                .applied_roles
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            actual["review"] = json!(snapshot.config.review);
            actual["model_selection"] = json!(managed.routing.selection());
            actual["functional_generate"] = json!(applied_roles.functional_generate);
            actual["delegate_generate"] = json!(applied_roles.delegate_generate);
            actual["functional_decision"] = json!(applied_roles.functional_decision);
        } else {
            prompt_provenance = manager
                .configuration
                .get(owner, "session_prompt_provenance", id)
                .await
                .map_err(configuration_error)?
                .and_then(|r| r.value)
                .and_then(|v| serde_json::from_value::<microcrab_session::PromptProvenance>(v).ok())
                .or_else(|| {
                    record.as_ref().map(|rec| {
                        rec.prompt_config
                            .clone()
                            .unwrap_or_default()
                            .infer_provenance(None)
                    })
                });
        }
        applied
    } else {
        stored.as_ref().map_or(0, |r| r.revision)
    };
    let ceilings = projected_limits(&manager.config.active_limit_ceilings())
        .map_err(|_| invalid("Cannot encode limit constraints"))?;
    let mut payload = json!({"revision":stored.as_ref().map_or(0,|r|r.revision),"overrides":overrides(stored.as_ref())?,"effective":actual,"desired_effective":desired,"sources":sources,"constraints":{"limits":ceilings},"applied_revision":applied,"application":application,"reason":reason});
    if let Some(provenance) = prompt_provenance {
        payload["prompt_provenance"] = json!(provenance);
    }
    Ok(payload)
}
struct ApplyFailure {
    error: WireError,
    live_changed: bool,
}
impl From<WireError> for ApplyFailure {
    fn from(error: WireError) -> Self {
        Self {
            error,
            live_changed: false,
        }
    }
}
fn ensure_mutable(managed: &Managed) -> Result<(), WireError> {
    if managed
        .flags
        .faulted
        .load(std::sync::atomic::Ordering::Acquire)
        || managed
            .flags
            .closing
            .load(std::sync::atomic::Ordering::Acquire)
    {
        return Err(WireError::new(
            "settings_reconciliation_required",
            "Session configuration is quarantined or closing; close and reopen the Session explicitly, inspect current and desired settings, then submit a new revisioned edit. Do not replay the previous mutation.",
        ));
    }
    Ok(())
}
async fn quarantine(
    managed: &Managed,
    desired_revision: u64,
    phase: &str,
    cause: WireError,
) -> WireError {
    managed
        .flags
        .faulted
        .store(true, std::sync::atomic::Ordering::Release);
    managed
        .session
        .interrupt_with_reason(microcrab_session::InterruptReason::StateReplaced);
    let cause_code = microcrab_protocol::diagnostic::sanitize(&cause.code, 128);
    let cause_message = microcrab_protocol::diagnostic::sanitize(&cause.message, 1800);
    let mut error = WireError::new(
        "settings_reconciliation_required",
        format!(
            "Session settings may already be partially applied; {phase} failed ({cause_code}): {cause_message}. Session quarantined: inspect current and desired values using GET Session settings, close and reopen explicitly, and submit a new revisioned edit instead of replaying this mutation."
        ),
    );
    let affected: &[&str] = if phase == "reference source metadata publication" {
        &["references"]
    } else {
        &[
            "limits",
            "auto_compaction",
            "model_selection",
            "functional_generate",
            "delegate_generate",
            "functional_decision",
            "permissions",
            "mode",
            "auto_naming",
        ]
    };
    error.details = Some(Box::new(
        json!({"reconciliation_required":true,"desired_revision":desired_revision,"phase":phase,"cause":{"code":cause_code,"message":cause_message},"potentially_changed_owners":affected,"recovery":"read_session_settings_and_state_then_explicit_close_reopen_no_replay"}),
    ));
    error
}
async fn apply(
    manager: &Manager,
    managed: &Managed,
    settings: &SettingsOverrides,
    effective: &Value,
) -> Result<(), ApplyFailure> {
    ensure_mutable(managed)?;
    let current = managed.record.lock().await.clone();
    if settings
        .agent
        .as_ref()
        .is_some_and(|agent| current.agent.as_ref() != Some(agent))
    {
        return Err(WireError::new(
            "configuration_rebuild_required",
            "Changing Agent identity requires an explicit environment rebuild",
        )
        .into());
    }
    if let Some(mode) = &settings.mode {
        managed
            .session
            .validate_mode(mode)
            .map_err(configuration_error)?;
    }
    let roles = super::model::model_roles(
        manager,
        &current.owner,
        &managed.routing,
        settings,
        managed.hub.clone(),
    )
    .await
    .map_err(configuration_error)?;
    let before = managed.session.state().limits;
    let mut desired_limits =
        limits(&settings.limits, &manager.config.active_limit_ceilings()).map_err(invalid)?;
    // A save only changes exposed limits. Frozen runtime capacities may differ
    // from the defaults used when assembling new Sessions.
    desired_limits.max_tool_calls_per_round = before.max_tool_calls_per_round;
    desired_limits.max_context_bytes = before.max_context_bytes;
    desired_limits.max_tool_output_bytes = before.max_tool_output_bytes;
    desired_limits.max_tool_image_bytes = before.max_tool_image_bytes;
    if let Err(error) = managed.session.apply_limits(desired_limits).await {
        return Err(ApplyFailure {
            error: configuration_error(error),
            live_changed: managed.session.state().limits != before,
        });
    }
    apply_after_limits(manager, managed, settings, effective, roles)
        .await
        .map_err(|error| ApplyFailure {
            error,
            live_changed: true,
        })
}
async fn apply_after_limits(
    manager: &Manager,
    managed: &Managed,
    settings: &SettingsOverrides,
    effective: &Value,
    roles: microcrab_session::ModelRoles,
) -> Result<(), WireError> {
    let policy = settings
        .auto_compaction
        .clone()
        .unwrap_or_else(|| manager.config.auto_compaction.clone());
    managed
        .session
        .set_auto_compaction(policy.clone())
        .await
        .map_err(configuration_error)?;
    let mut cached = managed.record.lock().await;
    let revision = cached.revision;
    let mut next = cached.clone();
    next.auto_compaction = Some(policy);
    next.revision = revision
        .checked_add(1)
        .ok_or_else(|| invalid("Session revision exhausted"))?;
    next.updated_at_ms = super::now().max(next.updated_at_ms);
    *cached = manager
        .directory
        .replace(&cached.owner, revision, next)
        .await
        .map_err(configuration_error)?;
    drop(cached);
    let record = managed.record.lock().await.clone();
    if let Some(selection) = model_selection(manager, settings) {
        super::model::select(manager, managed, record.revision, selection).await?;
    }
    let record = managed.record.lock().await.clone();
    let command = Command {
        v: 1,
        kind: microcrab_protocol::application::CommandKind::Command,
        request_id: uuid::Uuid::new_v4().to_string(),
        method: "permission.set".into(),
        session_id: Some(record.id),
        params: json!({"expected_revision":managed.session.permission_controller().snapshot().map_err(|_|WireError::new("revision_conflict","Permission changed"))?.revision,"overrides":effective["permissions"],"review":effective["review"]}),
    };
    super::commands::permission(manager, managed, &command).await?;
    if let Some(mode) = &settings.mode {
        managed
            .session
            .validate_mode(mode)
            .map_err(configuration_error)?;
        let mut cached = managed.record.lock().await;
        let revision = cached.revision;
        let mut next = cached.clone();
        next.mode = Some(mode.clone());
        next.revision = revision
            .checked_add(1)
            .ok_or_else(|| invalid("Session revision exhausted"))?;
        next.updated_at_ms = super::now().max(next.updated_at_ms);
        *cached = manager
            .directory
            .replace(&cached.owner, revision, next)
            .await
            .map_err(configuration_error)?;
        drop(cached);
        managed
            .session
            .select_mode(mode.clone())
            .await
            .map_err(configuration_error)?;
    }
    managed.naming.auto.store(
        settings.auto_naming.unwrap_or(manager.config.auto_rename),
        std::sync::atomic::Ordering::Release,
    );
    managed
        .session
        .replace_model_roles(roles.clone())
        .map_err(configuration_error)?;
    managed.child_factory.replace_model_roles(roles);
    *managed
        .applied_roles
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = super::model::AppliedRoles::from_settings(settings);
    let record = managed.record.lock().await.clone();
    let saved = manager
        .configuration
        .get(&record.owner, "session_effective", &record.id)
        .await
        .map_err(configuration_error)?;
    manager
        .configuration
        .compare_exchange(
            &record.owner,
            "session_effective",
            &record.id,
            saved.as_ref().map_or(0, |r| r.revision),
            Some(json!(settings)),
        )
        .await
        .map_err(configuration_error)?;
    Box::pin(manager.refresh(managed))
        .await
        .map_err(configuration_error)?;
    Ok(())
}
