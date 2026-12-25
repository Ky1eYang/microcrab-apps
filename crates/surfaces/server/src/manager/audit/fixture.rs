//! Isolated, injected Apps storage for audit and statistics tests.
use crate::storage::domain::Directory;
use crate::storage::{app::AppStorage, orchestrator::directory::AppDirectory};
use microcrab_storage::audit::AuditHandle;
use std::path::Path;

pub(in crate::manager) async fn store(root: &Path, sid: &str) -> AppStorage {
    let storage = AppStorage::open_file(root.join("store"), "audit-test", 4 * 1024 * 1024).unwrap();
    let record = serde_json::from_value(serde_json::json!({
        "version": 1, "id": sid, "owner": "owner", "title": "Test",
        "project_id": null, "project_root": ".", "agent": null, "mode": null,
        "permissions": [], "review": false, "revision": 0, "archived": false,
        "created_at_ms": 10, "updated_at_ms": 10
    }))
    .unwrap();
    AppDirectory::new(storage.clone())
        .create(record)
        .await
        .unwrap();
    storage
}

pub(in crate::manager) async fn source(root: &Path) -> AuditHandle {
    super::source_with_storage(&store(root, "s").await, "owner", "s", "s")
}
