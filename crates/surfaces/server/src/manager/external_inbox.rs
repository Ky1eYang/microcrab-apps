//! Authenticated external admission. Teamwork and the HTTP adapter share this ledger.
use super::{Manager, external_speakers::CredentialUse, safe};
use microcrab_protocol::application::WireError;
use microcrab_session::state::communication::{
    SessionInteraction,
    inbox::{ExternalCredentialIncarnation, ExternalDialogueReceipt, ExternalInputBinding},
};
use std::sync::Arc;

mod access;
#[cfg(test)]
pub(crate) mod read_probe;
pub(crate) mod reply;
pub(crate) use access::A2aSessionAuth;
use access::{Access, ReadCache};

pub(super) fn denied() -> WireError {
    WireError::new(
        "unauthenticated",
        "External speaker key is not bound to the target Session",
    )
}
fn missing() -> WireError {
    WireError::new(
        "operation_not_found",
        "External operation has no committed receipt; this does not prove a pending append failed",
    )
}
fn backend(error: microcrab_session::Error) -> WireError {
    tracing::warn!(reason = %error.diagnostic_reason(), "External admission storage read failed");
    WireError::new(
        "storage_unavailable",
        "External inbox storage is unavailable",
    )
}
fn auth_error(error: WireError) -> WireError {
    match error.code.as_str() {
        "unauthenticated" | "not_found" => denied(),
        "io" | "protocol" | "configuration_unavailable" | "storage_unavailable" => WireError::new(
            "storage_unavailable",
            "External speaker configuration is unavailable",
        ),
        _ => error,
    }
}
fn enqueue_error(error: microcrab_session::Error, operation: &str) -> WireError {
    use microcrab_session::{Error, observation::diagnostics::EffectKnowledge};
    if matches!(&error, Error::Diagnostic(diagnostic) if diagnostic.effects == EffectKnowledge::MayHaveOccurred && diagnostic.retryable == Some(false))
    {
        tracing::warn!(reason = %error.diagnostic_reason(), "External admission requires receipt observation");
        let mut uncertain = WireError::new(
            "outcome_unknown",
            "External enqueue requires receipt observation before retrying",
        );
        uncertain.details = Some(Box::new(serde_json::json!({"operation_id":operation})));
        return uncertain;
    }
    if matches!(&error, Error::Config(reason) if reason.public_reason() == Some("operation id already names a different communication admission"))
        || matches!(&error, Error::Denied(reason) if reason.public_reason() == Some("no matching legacy external admission"))
    {
        return WireError::new(
            "operation_conflict",
            "Operation does not match the committed external admission",
        );
    }
    safe(error)
}

fn conflict() -> WireError {
    WireError::new(
        "operation_conflict",
        "Operation does not match the committed external admission",
    )
}

struct Submission {
    operation: String,
    body: String,
    binding: Option<ExternalInputBinding>,
}

impl Manager {
    /// Internal Teamwork messages have no client protocol correlation.
    pub(in crate::manager) async fn external_inbox(
        &self,
        session_id: String,
        bearer: String,
        operation: String,
        body: Option<String>,
    ) -> Result<ExternalDialogueReceipt, WireError> {
        let auth = self.authenticate_a2a_session(&session_id, &bearer).await?;
        if let Some(body) = body {
            return self
                .submit_external(
                    auth,
                    bearer,
                    Submission {
                        operation,
                        body,
                        binding: None,
                    },
                )
                .await;
        }
        let access = self
            .external_access(&session_id, &bearer, Some(&auth))
            .await?;
        self.external_receipt(&access, &operation, None)
            .await?
            .ok_or_else(missing)
    }

    pub(crate) async fn submit_bound_external(
        &self,
        auth: A2aSessionAuth,
        bearer: String,
        operation: String,
        body: String,
        binding: ExternalInputBinding,
    ) -> Result<ExternalDialogueReceipt, WireError> {
        self.submit_external(
            auth,
            bearer,
            Submission {
                operation,
                body,
                binding: Some(binding),
            },
        )
        .await
    }

    async fn submit_external(
        &self,
        auth: A2aSessionAuth,
        bearer: String,
        submission: Submission,
    ) -> Result<ExternalDialogueReceipt, WireError> {
        let permit = self
            .permits
            .session
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| WireError::new("closed", "Manager unavailable"))?;
        let manager = self
            .self_ref
            .upgrade()
            .ok_or_else(|| WireError::new("closed", "Manager unavailable"))?;
        self.track(async move {
            let _permit = permit;
            manager
                .external_inbox_owned(auth, &bearer, submission)
                .await
        })?
        .await
        .map_err(|_| {
            WireError::new(
                "outcome_unknown",
                "External admission owner stopped before acknowledgement",
            )
        })?
    }

    /// A miss is provisional. An occupied key without a provable match is never re-admitted.
    async fn external_receipt(
        &self,
        access: &Access,
        operation: &str,
        submission: Option<&Submission>,
    ) -> Result<Option<ExternalDialogueReceipt>, WireError> {
        let mut cache = ReadCache::default();
        let Some((row, _)) = self
            .read_external_row(access, &mut cache, Some(operation), None)
            .await?
        else {
            return Ok(None);
        };
        let proof = access.auth.incarnation().ok_or_else(missing)?;
        let identity = &access.auth.identity;
        let original = row
            .authenticated_external_operation(identity, &proof)
            .map_err(backend)?
            .ok_or_else(missing)?;
        if let Some(request) = submission {
            let matches = match &request.binding {
                Some(binding) => row.matches_external_input(identity, &request.body, binding),
                None => row.matches_unbound_external_input(identity, &request.body),
            }
            .map_err(backend)?;
            if !matches {
                return Err(conflict());
            }
        }
        let (dialogue_id, _) = original.dialogue.ok_or_else(missing)?;
        Ok(Some(ExternalDialogueReceipt {
            receipt: original.receipt,
            dialogue_id,
        }))
    }

    async fn external_inbox_owned(
        self: Arc<Self>,
        auth: A2aSessionAuth,
        bearer: &str,
        request: Submission,
    ) -> Result<ExternalDialogueReceipt, WireError> {
        let id = &auth.session_id;
        let (record, _marker) = {
            let access = self.external_access(id, bearer, Some(&auth)).await?;
            if let Some(receipt) = self
                .external_receipt(&access, &request.operation, Some(&request))
                .await?
            {
                return Ok(receipt);
            }
            let project = access.record.project_id.as_deref().ok_or_else(denied)?;
            let marker = self.external_messaging_marker(&access.record.owner, project);
            (access.record, marker)
        };
        // Activation can itself require the owner gate. Preserve the initial credential
        // incarnation across that gap and observe any winner before the durable append.
        let managed = self.activate_delivery(record).await?;
        let access = self.external_access(id, bearer, Some(&auth)).await?;
        if let Some(receipt) = self
            .external_receipt(&access, &request.operation, Some(&request))
            .await?
        {
            return Ok(receipt);
        }
        let current = &access.record;
        let identity = managed
            .session
            .communication_identity()
            .ok_or_else(denied)?;
        if identity.interaction != SessionInteraction::Persistent
            || identity.parent_session_id.is_some()
            || access
                .auth
                .agent
                .as_ref()
                .is_some_and(|agent| agent != &identity.agent_id)
        {
            return Err(denied());
        }
        self.synchronize_external_speakers_locked(
            &current.owner,
            current.project_id.as_deref(),
            id,
            &managed.session,
        )
        .await?;
        self.validate_delivery(current, &managed).await?;
        let proof = self
            .external_speaker_credential_locked(current, bearer, CredentialUse::Admit)
            .await
            .map_err(auth_error)?
            .ok_or_else(denied)?;
        if proof.identity != auth.identity || auth.witness.is_some_and(|w| w != *proof.witness()) {
            return Err(denied());
        }
        let incarnation = ExternalCredentialIncarnation::new(*proof.witness());
        let Submission {
            operation,
            body,
            binding,
        } = request;
        let result = match binding {
            Some(binding) => {
                managed
                    .session
                    .enqueue_authenticated_external_bound(
                        operation.clone(),
                        proof.identity,
                        body,
                        incarnation,
                        binding,
                    )
                    .await
            }
            None => {
                managed
                    .session
                    .enqueue_authenticated_external(
                        operation.clone(),
                        proof.identity,
                        body,
                        incarnation,
                    )
                    .await
            }
        };
        result.map_err(|error| enqueue_error(error, &operation))
    }
}
