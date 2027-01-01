singleton = 1
AND typeof(installation_id) = 'blob' AND length(installation_id) = 16 AND installation_id != zeroblob(16)
AND typeof(startup) = 'blob' AND length(startup) > 0
AND typeof(revision) = 'integer'
AND (authority_id IS NULL OR (typeof(authority_id) = 'blob' AND length(authority_id) = 16 AND authority_id != zeroblob(16)))
AND (operation_id IS NULL OR (typeof(operation_id) = 'blob' AND length(operation_id) = 16 AND operation_id != zeroblob(16)))
AND (binding_id IS NULL OR (typeof(binding_id) = 'blob' AND length(binding_id) = 16 AND binding_id != zeroblob(16)))
AND (
    (phase = 'draft' AND revision = 0 AND authority_kind IS NULL AND authority_id IS NULL AND operation_id IS NULL AND binding_id IS NULL)
    OR (authority_kind IS NOT NULL AND authority_kind IN ('local', 'oidc') AND authority_id IS NOT NULL AND (
        (phase = 'configuring' AND revision >= 1 AND operation_id IS NULL AND binding_id IS NULL)
        OR (phase = 'applying' AND revision >= 2 AND operation_id IS NOT NULL AND binding_id IS NULL)
        OR (phase = 'ready' AND revision >= 3 AND operation_id IS NOT NULL AND binding_id IS NOT NULL)
    ))
)
