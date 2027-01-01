CREATE TABLE instance_change_receipts (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    operation_id BLOB NOT NULL CHECK (typeof(operation_id) = 'blob' AND length(operation_id) = 16 AND operation_id != zeroblob(16)),
    action TEXT NOT NULL CHECK (length(action) > 0 AND length(action) <= 64),
    object_label TEXT NOT NULL CHECK (length(object_label) > 0 AND length(object_label) <= 128),
    actor_ref TEXT NOT NULL CHECK (length(actor_ref) > 0 AND length(actor_ref) <= 64),
    outcome TEXT NOT NULL CHECK (outcome IN ('succeeded', 'failed')),
    revision INTEGER NOT NULL CHECK (revision >= 0),
    payload_hash TEXT NOT NULL DEFAULT '',
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0)
);

CREATE UNIQUE INDEX ix_instance_change_receipts_op
    ON instance_change_receipts(operation_id, action);
