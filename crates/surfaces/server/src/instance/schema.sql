CREATE TABLE installation (
    singleton INTEGER PRIMARY KEY,
    installation_id BLOB NOT NULL,
    startup BLOB NOT NULL,
    revision INTEGER NOT NULL,
    phase TEXT NOT NULL,
    authority_kind TEXT,
    authority_id BLOB,
    operation_id BLOB,
    binding_id BLOB,
    CHECK ({valid})
)
