CREATE TABLE instance_limits (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    revision INTEGER NOT NULL CHECK (revision >= 1),
    limits_json TEXT NOT NULL CHECK (length(limits_json) >= 2),
    operation_id BLOB NOT NULL CHECK (typeof(operation_id) = 'blob' AND length(operation_id) = 16 AND operation_id != zeroblob(16)),
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms >= 0)
);
