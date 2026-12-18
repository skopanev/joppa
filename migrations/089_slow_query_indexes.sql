-- Partial indexes for hot production reads that scanned full tables or large primary keys.
CREATE INDEX IF NOT EXISTS objects_manual_valid_until
    ON joppa.objects (workspace, (test_status->>'valid_until'))
    WHERE test_status->>'status' = 'green' AND test_status->>'valid_until' IS NOT NULL;

CREATE INDEX IF NOT EXISTS state_entries_meta_admin
    ON joppa.state_entries ((value->>'admin'), workspace)
    WHERE section = 'meta' AND key = '' AND value->'deleted_at' IS NULL;
