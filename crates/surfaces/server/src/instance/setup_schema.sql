CREATE TABLE instance_settings (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    installation_id BLOB NOT NULL CHECK (typeof(installation_id) = 'blob' AND length(installation_id) = 16 AND installation_id != zeroblob(16)),
    revision INTEGER NOT NULL CHECK (revision >= 1),
    public_origin TEXT,
    cookie_secure INTEGER NOT NULL CHECK (cookie_secure IN (0, 1)),
    jwt_secret_ref TEXT NOT NULL CHECK (length(jwt_secret_ref) > 0),
    oidc_config_json TEXT,
    oidc_client_secret_ref TEXT,
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms >= 0)
);

CREATE TABLE instance_secrets (
    secret_ref TEXT PRIMARY KEY CHECK (length(secret_ref) > 0),
    purpose TEXT NOT NULL CHECK (purpose IN ('jwt_secret', 'oidc_client_secret', 'postgres_url', 'shared_provider_api_key')),
    nonce BLOB NOT NULL CHECK (typeof(nonce) = 'blob' AND length(nonce) = 12),
    ciphertext BLOB NOT NULL CHECK (typeof(ciphertext) = 'blob' AND length(ciphertext) > 16),
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms >= 0)
);

CREATE TABLE shared_providers (
    provider_id TEXT NOT NULL CHECK (length(provider_id) > 0 AND provider_id NOT LIKE 'user:%'),
    revision INTEGER NOT NULL CHECK (revision >= 1),
    status TEXT NOT NULL CHECK (status IN ('staged', 'active', 'disabled', 'superseded')),
    is_default INTEGER NOT NULL CHECK (is_default IN (0, 1)),
    config_json TEXT NOT NULL CHECK (length(config_json) > 0),
    api_key_secret_ref TEXT,
    operation_id BLOB NOT NULL CHECK (typeof(operation_id) = 'blob' AND length(operation_id) = 16 AND operation_id != zeroblob(16)),
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms >= 0),
    PRIMARY KEY (provider_id, revision)
);

CREATE UNIQUE INDEX ix_shared_providers_single_default
    ON shared_providers(is_default)
    WHERE status = 'active' AND is_default = 1;

CREATE TABLE setup_draft (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    draft_revision INTEGER NOT NULL CHECK (draft_revision >= 0),
    public_origin TEXT,
    storage_backend TEXT NOT NULL CHECK (storage_backend IN ('sqlite', 'file', 'postgres')),
    storage_target_json TEXT NOT NULL CHECK (length(storage_target_json) > 0),
    storage_secret_ref TEXT,
    storage_checked_hash TEXT,
    provider_mode TEXT NOT NULL CHECK (provider_mode IN ('skip', 'configured')),
    provider_draft_json TEXT,
    provider_secret_ref TEXT,
    provider_checked_hash TEXT,
    pending_apply_operation_id BLOB CHECK (pending_apply_operation_id IS NULL OR (typeof(pending_apply_operation_id) = 'blob' AND length(pending_apply_operation_id) = 16 AND pending_apply_operation_id != zeroblob(16))),
    pending_binding_id BLOB CHECK (pending_binding_id IS NULL OR (typeof(pending_binding_id) = 'blob' AND length(pending_binding_id) = 16 AND pending_binding_id != zeroblob(16))),
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms >= 0)
);

CREATE TABLE setup_operations (
    operation_id BLOB PRIMARY KEY CHECK (typeof(operation_id) = 'blob' AND length(operation_id) = 16 AND operation_id != zeroblob(16)),
    kind TEXT NOT NULL CHECK (kind IN ('claim_local', 'claim_oidc', 'apply')),
    status TEXT NOT NULL CHECK (status IN ('accepted', 'binding', 'completed', 'failed')),
    binding_id BLOB CHECK (binding_id IS NULL OR (typeof(binding_id) = 'blob' AND length(binding_id) = 16 AND binding_id != zeroblob(16))),
    result_json TEXT,
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms >= 0)
);
