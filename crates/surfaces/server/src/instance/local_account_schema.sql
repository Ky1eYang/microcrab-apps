CREATE TABLE local_account (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    installation_id BLOB NOT NULL CHECK (typeof(installation_id) = 'blob' AND length(installation_id) = 16 AND installation_id != zeroblob(16)),
    operation_id BLOB NOT NULL UNIQUE CHECK (typeof(operation_id) = 'blob' AND length(operation_id) = 16 AND operation_id != zeroblob(16)),
    subject TEXT NOT NULL CHECK (length(subject) >= 1 AND length(subject) <= 128),
    username TEXT NOT NULL CHECK (length(username) >= 1 AND length(username) <= 64),
    display_name TEXT NOT NULL CHECK (length(display_name) >= 1 AND length(display_name) <= 128),
    password_hash TEXT NOT NULL CHECK (length(password_hash) >= 1 AND length(password_hash) <= 512),
    credential_version INTEGER NOT NULL CHECK (credential_version >= 1),
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms >= 0)
);
CREATE TABLE local_browser_grants (
    grant_id BLOB PRIMARY KEY CHECK (typeof(grant_id) = 'blob' AND length(grant_id) = 16 AND grant_id != zeroblob(16)),
    owner TEXT NOT NULL CHECK (length(owner) >= 1 AND length(owner) <= 128),
    credential_version INTEGER NOT NULL CHECK (credential_version >= 1),
    issued_at_ms INTEGER NOT NULL CHECK (issued_at_ms >= 0),
    revoked_at_ms INTEGER CHECK (revoked_at_ms IS NULL OR revoked_at_ms >= 0)
);
CREATE INDEX ix_local_browser_grants_owner ON local_browser_grants(owner, revoked_at_ms);
