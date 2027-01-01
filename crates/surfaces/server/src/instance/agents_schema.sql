CREATE TABLE shared_agents (
    agent_id TEXT NOT NULL CHECK (length(agent_id) > 0 AND length(agent_id) <= 128),
    revision INTEGER NOT NULL CHECK (revision >= 1),
    status TEXT NOT NULL CHECK (status IN ('active', 'retired', 'superseded')),
    is_default INTEGER NOT NULL CHECK (is_default IN (0, 1)),
    sha256 TEXT NOT NULL CHECK (length(sha256) = 64),
    blob_path TEXT NOT NULL CHECK (length(blob_path) > 0),
    source_kind TEXT NOT NULL CHECK (source_kind IN ('seed', 'upload')),
    display_name TEXT NOT NULL CHECK (length(display_name) > 0 AND length(display_name) <= 128),
    abi_version TEXT,
    declared_imports_json TEXT NOT NULL CHECK (length(declared_imports_json) >= 2),
    modes_json TEXT NOT NULL CHECK (length(modes_json) >= 2),
    operation_id BLOB NOT NULL CHECK (typeof(operation_id) = 'blob' AND length(operation_id) = 16 AND operation_id != zeroblob(16)),
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms >= 0),
    PRIMARY KEY (agent_id, revision)
);

CREATE UNIQUE INDEX ix_shared_agents_single_default
    ON shared_agents(is_default)
    WHERE status = 'active' AND is_default = 1;
