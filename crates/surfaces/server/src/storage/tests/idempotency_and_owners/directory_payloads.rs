//! Exercise the production Directory adapter in all three durable matrices.
use super::*;
use crate::storage::domain::directory::OperationSettlement;
use microcrab_permission::{Action, Matcher, Permission};
use microcrab_session::context::system::PromptConfig;

const OWNER: &str = "directory-owner";
const SID: &str = "directory-segments";
const OTHER_SID: &str = "directory-other";
const OP: &str = "directory-turn";
const SECOND_OP: &str = "directory-other-turn";

fn session(revision: u64) -> SessionRecord {
    let mut record = sample_session(OWNER, SID, revision);
    record.prompt_config = Some(PromptConfig {
        client_prompt: "frozen prompt".repeat(400),
        ..Default::default()
    });
    record.permissions = (0..32)
        .map(|index| Permission {
            agent: None,
            mode: None,
            tool: Some(Matcher::Exact(format!("directory-tool-{index}"))),
            args: vec![],
            action: if revision >= 4 {
                Action::Deny
            } else {
                Action::Ask
            },
        })
        .collect();
    record
}

fn result(position: u64) -> serde_json::Value {
    let text = "shared response\n".repeat(256);
    json!({"position": position, "content": text, "nested": [{"text": text}]})
}

async fn check_compact(
    store: &AppStorage,
    sid: &str,
    manifest: Digest32,
    original: &[u8],
    segment: &[u8],
) {
    let domain = ContentDomain::Session {
        owner: OWNER.into(),
        session_id: sid.into(),
    };
    let backend = store.backend();
    let bytes = backend.get_bytes(&domain, manifest).await.unwrap().unwrap();
    assert!(bytes.len() < segment.len());
    let body = backend
        .get_bytes(&domain, Digest32::of_bytes(segment))
        .await
        .unwrap();
    assert_eq!(body.as_deref(), Some(segment));
    assert!(
        backend
            .get_bytes(&domain, Digest32::of_bytes(original))
            .await
            .unwrap()
            .is_none()
    );
}

async fn check_session(store: &AppStorage, record: &SessionRecord) {
    let owner = OwnerScope::new(OWNER).unwrap();
    let desc = store
        .backend()
        .get_session(&owner, &record.id)
        .await
        .unwrap()
        .unwrap();
    let original = serde_json::to_vec(record).unwrap();
    if let Some(prompt) = &record.prompt_config {
        check_compact(
            store,
            &record.id,
            desc.settings.unwrap(),
            &original,
            &serde_json::to_vec(prompt).unwrap(),
        )
        .await;
    }
    check_compact(
        store,
        &record.id,
        desc.settings.unwrap(),
        &original,
        &serde_json::to_vec(&record.permissions).unwrap(),
    )
    .await;
    let dir = AppDirectory::new(store.clone());
    assert_eq!(
        dir.get(OWNER, &record.id).await.unwrap().as_ref(),
        Some(record)
    );
}

async fn check_result(store: &AppStorage, operation: &OperationRecord) {
    let owner = OwnerScope::new(OWNER).unwrap();
    let entry = store
        .backend()
        .get_operation(&owner, &operation.id)
        .await
        .unwrap()
        .unwrap();
    let value = operation.result.as_ref().unwrap();
    check_compact(
        store,
        &operation.session_id,
        entry.result.unwrap(),
        &serde_json::to_vec(value).unwrap(),
        value["content"].as_str().unwrap().as_bytes(),
    )
    .await;
    let dir = AppDirectory::new(store.clone());
    assert_eq!(
        dir.get_operation(OWNER, &operation.id)
            .await
            .unwrap()
            .as_ref(),
        Some(operation)
    );
}

async fn check_identity(store: &AppStorage, original: &OperationRecord) {
    let dir = AppDirectory::new(store.clone());
    let owner = OwnerScope::new(OWNER).unwrap();
    let backend = store.backend();
    assert!(matches!(
        backend.expire_operation_result(&owner, OP).await,
        Err(StoreError::Conflict(_))
    ));

    let unpublished = "unpublished replacement".repeat(200);
    for change in ["sid", "method", "hash", "created", "revision"] {
        let mut replacement = original.clone();
        replacement.revision += 1;
        replacement.result = Some(json!({"content": unpublished}));
        match change {
            "sid" => replacement.session_id = OTHER_SID.into(),
            "method" => replacement.method = "session.delete".into(),
            "hash" => replacement.payload_hash = "b".repeat(64),
            "created" => replacement.created_at_ms -= 1,
            "revision" => replacement.revision += 1,
            _ => unreachable!(),
        }
        replacement.validate().unwrap();
        assert!(
            dir.replace_operation(OWNER, original.revision, replacement)
                .await
                .is_err(),
            "{change}"
        );
    }
    let digest = Digest32::of_bytes(unpublished.as_bytes());
    for sid in [SID, OTHER_SID] {
        let domain = ContentDomain::Session {
            owner: OWNER.into(),
            session_id: sid.into(),
        };
        assert!(backend.get_bytes(&domain, digest).await.unwrap().is_none());
    }
    check_result(store, original).await;
}

async fn check_expired(store: &AppStorage) {
    let dir = AppDirectory::new(store.clone());
    assert!(matches!(
        dir.get_operation(OWNER, SECOND_OP).await,
        Err(microcrab_session::Error::ExpiredResult(_))
    ));
    assert!(
        dir.get_operation("other", SECOND_OP)
            .await
            .unwrap()
            .is_none()
    );
    let listed = dir.list_operations(OWNER, SID).await.unwrap();
    let old = listed.iter().find(|op| op.id == SECOND_OP).unwrap();
    assert_eq!(old.status, "cancelled");
    assert_eq!(old.revision, 2);
    assert!(old.result.is_none());
}

async fn check_shared_result(store: &AppStorage, original: &OperationRecord) {
    let dir = AppDirectory::new(store.clone());
    let owner = OwnerScope::new(OWNER).unwrap();
    let backend = store.backend();
    let mut second = sample_op(OWNER, SID, SECOND_OP);
    second.payload_hash = "c".repeat(64);
    second.status = "cancelled".into();
    second.result = original.result.clone();
    dir.create_operation(second.clone()).await.unwrap();
    check_result(store, &second).await;
    let first = backend.get_operation(&owner, OP).await.unwrap().unwrap();
    let mut expected = backend
        .get_operation(&owner, SECOND_OP)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(first.binding, expected.binding);
    assert_eq!(first.result, expected.result);
    assert_eq!(expected.error_code.as_deref(), Some("status:cancelled"));

    // A terminal receipt is immutable even with the correct revision.
    second.revision += 1;
    assert!(
        dir.replace_operation(OWNER, 1, second.clone())
            .await
            .is_err()
    );
    let unrelated = OwnerScope::new("other").unwrap();
    assert!(matches!(
        backend.expire_operation_result(&unrelated, SECOND_OP).await,
        Err(StoreError::DeniedScope(_))
    ));
    let (left, right) = tokio::join!(
        backend.expire_operation_result(&owner, SECOND_OP),
        backend.expire_operation_result(&owner, SECOND_OP)
    );
    let (left, right) = (left.unwrap(), right.unwrap());
    assert_ne!(left.replayed, right.replayed);
    expected.result = None;
    expected.result_expired = true;
    expected.rev += 1;
    assert_eq!(left.value, expected);
    assert_eq!(right.value, expected);
    second.revision += 1;
    assert!(dir.replace_operation(OWNER, 2, second).await.is_err());
    check_expired(store).await;
    check_result(store, original).await;
}

#[cfg(any(feature = "storage-sqlite", feature = "storage-postgres"))]
#[test]
fn directory_sql_expiry_code_is_reversible() {
    use crate::storage::orchestrator::envelopes::{decode_code, encode_code};
    for code in [
        None,
        Some(""),
        Some("expired_result"),
        Some("status:cancelled"),
        Some("mc/receipt/1/expired"),
        Some("mc/receipt/1/expired/status:completed"),
        Some("mc/receipt/1/raw/mc/receipt/1/expired"),
    ] {
        for expired in [false, true] {
            let code = code.map(str::to_owned);
            let encoded = encode_code(code.clone(), expired);
            assert_eq!(decode_code(encoded).unwrap(), (code, expired));
        }
    }
}

pub(super) async fn verify(store: &AppStorage) {
    let dir = AppDirectory::new(store.clone());
    dir.create(session(1)).await.unwrap();
    check_session(store, &session(1)).await;
    let mut other = session(1);
    other.id = OTHER_SID.into();
    other.prompt_config = None;
    dir.create(other.clone()).await.unwrap();
    check_session(store, &other).await;
    let other_domain = ContentDomain::Session {
        owner: OWNER.into(),
        session_id: OTHER_SID.into(),
    };
    let prompt = serde_json::to_vec(&session(1).prompt_config.unwrap()).unwrap();
    let digest = Digest32::of_bytes(&prompt);
    assert!(
        store
            .backend()
            .get_bytes(&other_domain, digest)
            .await
            .unwrap()
            .is_none()
    );
    dir.replace(OWNER, 1, session(2)).await.unwrap();
    check_session(store, &session(2)).await;

    let mut op = sample_op(OWNER, SID, OP);
    op.result = Some(result(1));
    dir.create_operation(op.clone()).await.unwrap();
    check_identity(store, &op).await;
    op.result = Some(result(2));
    op.revision = 2;
    dir.replace_operation(OWNER, 1, op.clone()).await.unwrap();
    check_result(store, &op).await;
    op.result = Some(result(3));
    op.revision = 3;
    op.status = "completed".into();
    op.updated_at_ms = 103;
    let settlement = OperationSettlement {
        expected_session_revision: 2,
        session: session(3),
        expected_operation_revision: 2,
        operation: op.clone(),
        journal_cursor: None,
    };
    let mut invalid = settlement.clone();
    invalid.session.permissions[0].tool = Some(Matcher::Regex("not-a-tool-selector".into()));
    let invalid_digest =
        Digest32::of_bytes(&serde_json::to_vec(&invalid.session.permissions).unwrap());
    assert!(matches!(
        dir.settle_operation(OWNER, invalid).await,
        Err(microcrab_session::Error::Config(_))
    ));
    let domain = ContentDomain::Session {
        owner: OWNER.into(),
        session_id: SID.into(),
    };
    assert!(
        store
            .backend()
            .get_bytes(&domain, invalid_digest)
            .await
            .unwrap()
            .is_none()
    );
    let mut forged = settlement.clone();
    forged.operation.created_at_ms -= 1;
    assert!(dir.settle_operation(OWNER, forged).await.is_err());
    let mut skipped = settlement.clone();
    skipped.session.revision += 1;
    assert!(dir.settle_operation(OWNER, skipped).await.is_err());
    let mut skipped = settlement.clone();
    skipped.operation.revision += 1;
    assert!(dir.settle_operation(OWNER, skipped).await.is_err());
    check_session(store, &session(2)).await;
    dir.settle_operation(OWNER, settlement.clone())
        .await
        .unwrap();
    check_session(store, &session(3)).await;
    check_result(store, &op).await;

    // Replaying a prior turn must not overwrite a later settings revision.
    let mut latest = session(4);
    latest.title = "newer settings".into();
    dir.replace(OWNER, 3, latest.clone()).await.unwrap();
    let replay = dir
        .settle_operation(OWNER, settlement.clone())
        .await
        .unwrap();
    assert_eq!(replay, (latest.clone(), op.clone()));
    let mut conflict = settlement;
    let rejected = "uncommitted".repeat(512);
    conflict.operation.result.as_mut().unwrap()["content"] = json!(rejected);
    assert!(dir.settle_operation(OWNER, conflict).await.is_err());
    let digest = Digest32::of_bytes(rejected.as_bytes());
    assert!(
        store
            .backend()
            .get_bytes(&domain, digest)
            .await
            .unwrap()
            .is_none()
    );
    check_session(store, &latest).await;
    check_shared_result(store, &op).await;
    assert!(dir.get("other", SID).await.unwrap().is_none());
    assert!(dir.get_operation("other", OP).await.unwrap().is_none());

    // Unmarked result JSON is application data even when it resembles a reference.
    let mut raw = sample_op(OWNER, SID, "directory-raw");
    raw.result = Some(json!({
        "shell": null,
        "refs": [{"path": "", "digest": digest, "encoding": "text"}],
        "original": digest,
        "newline": false
    }));
    dir.create_operation(raw.clone()).await.unwrap();
    assert_eq!(dir.get_operation(OWNER, &raw.id).await.unwrap(), Some(raw));
}

pub(super) async fn verify_reopened(store: &AppStorage) {
    check_expired(store).await;
    let mut latest = session(4);
    latest.title = "newer settings".into();
    check_session(store, &latest).await;
    let dir = AppDirectory::new(store.clone());
    let op = dir.get_operation(OWNER, OP).await.unwrap().unwrap();
    assert_eq!(op.result, Some(result(3)));
}
