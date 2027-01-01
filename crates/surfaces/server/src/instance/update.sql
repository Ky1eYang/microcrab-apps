CREATE TRIGGER installation_transition BEFORE UPDATE ON installation
WHEN NEW.installation_id != OLD.installation_id
    OR NEW.startup != OLD.startup
    OR NEW.revision != OLD.revision + 1
    OR (OLD.authority_id IS NOT NULL AND (
        NEW.authority_id IS NOT OLD.authority_id OR NEW.authority_kind IS NOT OLD.authority_kind
    ))
    OR (OLD.operation_id IS NOT NULL AND NEW.operation_id IS NOT OLD.operation_id)
    OR (OLD.binding_id IS NOT NULL AND NEW.binding_id IS NOT OLD.binding_id)
    OR NOT (
        (OLD.phase = 'draft' AND NEW.phase = 'configuring')
        OR (OLD.phase = 'configuring' AND NEW.phase IN ('configuring', 'applying'))
        OR (OLD.phase = 'applying' AND NEW.phase IN ('applying', 'ready'))
        OR (OLD.phase = 'ready' AND NEW.phase = 'ready')
    )
BEGIN
    SELECT RAISE(ABORT, 'installation transition rejected');
END
