CREATE TABLE storage_binding (
    revision INTEGER PRIMARY KEY,
    installation_id BLOB NOT NULL CHECK (typeof(installation_id) = 'blob' AND length(installation_id) = 16 AND installation_id != zeroblob(16)),
    operation_id BLOB NOT NULL UNIQUE CHECK (typeof(operation_id) = 'blob' AND length(operation_id) = 16 AND operation_id != zeroblob(16)),
    binding_id BLOB NOT NULL CHECK (typeof(binding_id) = 'blob' AND length(binding_id) = 16 AND binding_id != zeroblob(16)),
    backend_kind TEXT NOT NULL CHECK (backend_kind IN ('sqlite', 'file', 'postgres')),
    target_json TEXT NOT NULL CHECK (length(target_json) > 0),
    secret_ref TEXT,
    namespace TEXT NOT NULL CHECK (length(namespace) > 0),
    status TEXT NOT NULL CHECK (status IN ('prepared', 'bound', 'active')),
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0)
);
CREATE UNIQUE INDEX ix_storage_binding_single_active
    ON storage_binding(status) WHERE status = 'active';
