//! One owner-scoped CAS record makes project edits and all sparse layers atomic on both backends.
use super::model::Configuration;
use crate::storage::domain::configuration::Configuration as Storage;
use microcrab_protocol::application::WireError;

const KIND: &str = "external_speakers";
const OP_KIND: &str = "external_speakers_op";
const TARGET: &str = "resources";
pub(super) fn conflict() -> WireError {
    WireError::new(
        "revision_conflict",
        "External speakers changed; reload before saving",
    )
}
fn error(error: microcrab_session::Error) -> WireError {
    if matches!(&error, microcrab_session::Error::Protocol(reason) if reason.public_reason() == Some("configuration revision conflict; reload before saving"))
    {
        conflict()
    } else {
        super::super::safe(error)
    }
}
fn publication_error(source: microcrab_session::Error, operation_id: &str) -> WireError {
    let cause = error(source);
    if cause.code == "revision_conflict" {
        return cause;
    }
    let mut uncertain = WireError::new(
        "outcome_unknown",
        format!(
            "External speaker publication outcome requires receipt observation: {}",
            cause.message
        ),
    );
    uncertain.details = Some(Box::new(serde_json::json!({
        "operation_id": operation_id,
        "cause": cause,
        "reconciliation": "observe_external_speaker_operation"
    })));
    uncertain
}
pub(super) async fn load(
    storage: &dyn Storage,
    owner: &str,
) -> Result<(u64, Configuration), WireError> {
    let record = storage.get(owner, KIND, TARGET).await.map_err(error)?;
    let revision = record.as_ref().map_or(0, |record| record.revision);
    let config: Configuration = record
        .and_then(|record| record.value)
        .map(serde_json::from_value)
        .transpose()
        .map_err(|_| {
            WireError::new(
                "configuration_unavailable",
                "Stored external speaker schema cannot be decoded",
            )
        })?
        .unwrap_or_default();
    Ok((revision, config))
}
pub(super) async fn load_operation(
    storage: &dyn Storage,
    owner: &str,
    operation_id: &str,
) -> Result<Option<super::model::Operation>, WireError> {
    let record = storage
        .get(owner, OP_KIND, operation_id)
        .await
        .map_err(error)?;
    record
        .and_then(|record| record.value)
        .map(serde_json::from_value)
        .transpose()
        .map_err(|_| {
            WireError::new(
                "configuration_unavailable",
                "Stored external speaker operation receipt cannot be decoded",
            )
        })
}
pub(super) async fn save_operation(
    storage: &dyn Storage,
    owner: &str,
    operation_id: &str,
    operation: &super::model::Operation,
) -> Result<(), WireError> {
    let value = serde_json::to_value(operation).map_err(|_| {
        WireError::new(
            "serialization_error",
            "Cannot encode external speaker operation receipt",
        )
    })?;
    match storage
        .compare_exchange(owner, OP_KIND, operation_id, 0, Some(value))
        .await
    {
        Ok(_) => Ok(()),
        Err(source) => {
            let mapped = error(source);
            if mapped.code == "revision_conflict"
                && let Ok(Some(_existing)) = load_operation(storage, owner, operation_id).await
            {
                return Ok(());
            }
            Err(mapped)
        }
    }
}
pub(super) async fn save(
    storage: &dyn Storage,
    owner: &str,
    revision: u64,
    config: &Configuration,
    operation_id: &str,
) -> Result<u64, WireError> {
    let value = configuration_value(config)?;
    Ok(storage
        .compare_exchange(owner, KIND, TARGET, revision, Some(value))
        .await
        .map_err(|source| publication_error(source, operation_id))?
        .revision)
}

/// Internal retirement has no management receipt; repeat after an uncertain
/// result by rereading under the owner fence and checking the exact scope.
pub(super) async fn retire_project(
    storage: &dyn Storage,
    owner: &str,
    project: &str,
) -> Result<(), WireError> {
    let (revision, mut config) = load(storage, owner).await?;
    if config.remove_project(project) {
        storage
            .compare_exchange(
                owner,
                KIND,
                TARGET,
                revision,
                Some(configuration_value(&config)?),
            )
            .await
            .map_err(|source| {
                let mut cause = error(source);
                if cause.code != "revision_conflict" {
                    cause.code = "outcome_unknown".into();
                }
                cause
            })?;
    }
    Ok(())
}

pub(super) fn configuration_value(config: &Configuration) -> Result<serde_json::Value, WireError> {
    serde_json::to_value(config).map_err(|_| {
        WireError::new(
            "serialization_error",
            "Cannot encode external speaker resource",
        )
    })
}

/// Caller holds the owner speaker gate and has resolved the exact Session/project.
/// Return only a witnessed credential that was already stored or whose CAS succeeded.
/// On a cross-manager conflict or uncertain publication, fail closed for this call;
/// fresh authentication must reload durable state before making another decision.
pub(super) async fn authenticate_witnessed(
    storage: &dyn Storage,
    owner: &str,
    project: Option<&str>,
    session: &str,
    bearer: &str,
    allow_migration: bool,
) -> Result<Option<super::model::SpeakerCredential>, WireError> {
    let (revision, mut config) = load(storage, owner).await?;
    let Some((credential, migrated)) =
        config.authenticate_witnessed(project, session, bearer, allow_migration)?
    else {
        return Ok(None);
    };
    if migrated {
        config.validate_scope(project, Some(session))?;
        let value = configuration_value(&config)?;
        storage
            .compare_exchange(owner, KIND, TARGET, revision, Some(value))
            .await
            .map_err(|_| {
                WireError::new(
                    "storage_unavailable",
                    "Cannot confirm durable external speaker credential migration",
                )
            })?;
    }
    Ok(Some(credential))
}
