use super::*;
use crate::manager::model;
use microcrab_creator::UsageLedger;
use microcrab_creator::audit::{EffectiveRequest, Recorder, RecorderOptions};
use crate::storage::domain::Directory;

#[tokio::test]
async fn sqlite_statistics_requery_committed_sequence_and_replay_detached_consumption() {
    let root = tempfile::tempdir().unwrap();
    let config: Config = serde_json::from_value(json!({"storage":"sqlite","data_dir":root.path(),"provider":{"endpoint":"http://127.0.0.1:1/chat/completions","model":"test"},"auth":{"issuer":"http://127.0.0.1","authorization_endpoint":"http://127.0.0.1/authorize","token_endpoint":"http://127.0.0.1/token","jwks_uri":"http://127.0.0.1/jwks","client_id":"test","redirect_uri":"http://127.0.0.1/callback","allowed_origins":["http://127.0.0.1"],"jwt_secret":"test-key-at-least-thirty-two-characters"}})).unwrap();
    let record: SessionRecord = serde_json::from_value(json!({"version":1,"id":"root","owner":"owner","title":"Test","project_id":"project","project_root":".","agent":null,"mode":null,"model_selection":model::default_selection(&config),"permissions":[],"review":false,"revision":1,"archived":false,"created_at_ms":10,"updated_at_ms":10})).unwrap();
    let app_storage = crate::storage::app::AppStorage::open_sqlite(
        root.path().join("storage.sqlite"),
        "stats-sqlite",
        1024 * 1024,
    )
    .unwrap();
    let dir = crate::storage::orchestrator::directory::AppDirectory::new(app_storage.clone());
    let mut create_rec = record.clone();
    create_rec.revision = 0;
    dir.create(create_rec).await.unwrap();
    let statistics = Statistics::new(&config, app_storage.clone(), "owner", "root");
    let source = statistics.audit_source();
    let mut recorder = Recorder::open(source, RecorderOptions::default()).await.unwrap();
    let head = recorder
        .effective(EffectiveRequest {
            call_id: "call".into(),
            epoch: 0,
            turn: Some(1),
            round: Some(1),
            parent_request: None,
            history_head: None,
            subagent: None,
            request_body: "{}".into(),
        })
        .await
        .unwrap();
    recorder.publish(json!({"event":"request_prepared","call_id":"call","sent_request":"{}","started_at_unix_ms":100})).await.unwrap();
    let pending = statistics
        .read_attempt(Some(head.clone()), 0)
        .await
        .unwrap();
    assert_eq!(pending.sequence, Some(3));
    assert!(pending.timing_attempt.unwrap().usage.is_none());
    recorder.publish(json!({"event":"round_completed","call_id":"call","outcome":"accepted","usage":{"input_tokens":7,"output_tokens":0,"samples":1},"started_at_unix_ms":100,"elapsed_ms":10})).await.unwrap();
    let committed = statistics
        .read_attempt(Some(head.clone()), 0)
        .await
        .unwrap();
    assert_eq!(committed.sequence, Some(4));
    assert_eq!(
        committed.attempt.as_ref().unwrap().usage.as_ref().unwrap()["output_tokens"],
        0
    );
    let main = UsageLedger::open(
        microcrab_storage::usage::UsageStreamHandle::new(
            app_storage.runtime_port(),
            "owner",
            "root",
            "usage.jsonl",
        ),
    )
    .await
    .unwrap();
    app_storage.backend().ensure_child_session(microcrab_storage::ir::SessionScope {
        owner: record.owner.clone(),
        root_session: record.id.clone(),
        session_id: "child".into(),
        parent_session: Some(record.id.clone()),
        project_id: record.project_id.clone(),
    }, 11).await.unwrap();
    let child = UsageLedger::open(
        microcrab_storage::usage::UsageStreamHandle::new(
            app_storage.runtime_port(),
            "owner",
            "child",
            "usage.jsonl",
        ),
    )
    .await
    .unwrap();
    main.publish(Usage {
        input_tokens: Some(7),
        output_tokens: Some(0),
        samples: 1,
        ..Default::default()
    });
    child.publish(Usage {
        input_tokens: Some(10),
        output_tokens: Some(4),
        samples: 1,
        ..Default::default()
    });
    main.flush().await.unwrap();
    child.flush().await.unwrap();
    let measurement = microcrab_session::context::Context::new("system".into(), vec![], 1024)
        .unwrap()
        .measure()
        .unwrap();
    let detached = statistics
        .detached(&record, &measurement, Some(head), &[], None)
        .await
        .unwrap();
    assert_eq!(detached["usage"]["main"]["input_tokens"], 7);
    assert_eq!(detached["usage"]["aggregate"]["input_tokens"], 17);
    assert!(!root.path().join("sessions/root/audit.jsonl").exists());
    assert!(!root.path().join("sessions/root/usage.jsonl").exists());
}
