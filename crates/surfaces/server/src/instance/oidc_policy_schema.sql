CREATE TABLE oidc_group_policy (
    revision INTEGER PRIMARY KEY CHECK (revision >= 1),
    installation_id BLOB NOT NULL CHECK (typeof(installation_id) = 'blob' AND length(installation_id) = 16 AND installation_id != zeroblob(16)),
    operation_id BLOB NOT NULL UNIQUE CHECK (typeof(operation_id) = 'blob' AND length(operation_id) = 16 AND operation_id != zeroblob(16)),
    issuer TEXT NOT NULL CHECK (length(issuer) >= 1 AND length(issuer) <= 2048),
    claim_name TEXT NOT NULL CHECK (length(claim_name) >= 1 AND length(claim_name) <= 128),
    admin_groups_json TEXT NOT NULL CHECK (length(admin_groups_json) >= 2),
    status TEXT NOT NULL CHECK (status IN ('active', 'superseded')),
    activated_at_ms INTEGER NOT NULL CHECK (activated_at_ms >= 0)
);
CREATE UNIQUE INDEX ix_oidc_group_policy_single_active
    ON oidc_group_policy(status) WHERE status = 'active';

CREATE TABLE oidc_login_grants (
    grant_id BLOB PRIMARY KEY CHECK (typeof(grant_id) = 'blob' AND length(grant_id) = 16 AND grant_id != zeroblob(16)),
    owner TEXT NOT NULL CHECK (length(owner) >= 1 AND length(owner) <= 128),
    issuer TEXT NOT NULL CHECK (length(issuer) >= 1 AND length(issuer) <= 2048),
    subject TEXT NOT NULL CHECK (length(subject) >= 1 AND length(subject) <= 1024),
    policy_revision INTEGER CHECK (policy_revision IS NULL OR policy_revision >= 1),
    is_admin INTEGER NOT NULL CHECK (is_admin IN (0, 1)),
    evaluated_at_ms INTEGER NOT NULL CHECK (evaluated_at_ms >= 0),
    eval_source TEXT NOT NULL CHECK (eval_source IN ('id_token', 'unmapped', 'downgraded')),
    revoked_at_ms INTEGER CHECK (revoked_at_ms IS NULL OR revoked_at_ms >= 0)
);
CREATE INDEX ix_oidc_login_grants_owner ON oidc_login_grants(owner, revoked_at_ms);

CREATE TABLE oidc_policy_test_evidence (
    evidence_id BLOB PRIMARY KEY CHECK (typeof(evidence_id) = 'blob' AND length(evidence_id) = 16 AND evidence_id != zeroblob(16)),
    issuer TEXT NOT NULL CHECK (length(issuer) >= 1 AND length(issuer) <= 2048),
    subject TEXT NOT NULL CHECK (length(subject) >= 1 AND length(subject) <= 1024),
    owner TEXT NOT NULL CHECK (length(owner) >= 1 AND length(owner) <= 128),
    claim_name TEXT NOT NULL CHECK (length(claim_name) >= 1 AND length(claim_name) <= 128),
    admin_groups_json TEXT NOT NULL CHECK (length(admin_groups_json) >= 2),
    matched_group TEXT NOT NULL CHECK (length(matched_group) >= 1 AND length(matched_group) <= 256),
    base_policy_revision INTEGER CHECK (base_policy_revision IS NULL OR base_policy_revision >= 1),
    evaluated_at_ms INTEGER NOT NULL CHECK (evaluated_at_ms >= 0),
    expires_at_ms INTEGER NOT NULL CHECK (expires_at_ms > evaluated_at_ms),
    consumed_at_ms INTEGER CHECK (consumed_at_ms IS NULL OR consumed_at_ms >= 0)
);
