-- The change time of each data field of each object (node_filter_fields.rs). A row keeps the
-- time of the last revision that changed the value of the field: the first revision sets each
-- field that it has, and a removal of the field is a change. The objects projection updates
-- the rows from new revisions (objects_project.rs). The backfill runs once, when the table is
-- new, and reads each stored revision with the revision before it.
DO $$
BEGIN
    IF to_regclass('joppa.field_changes') IS NOT NULL THEN
        RETURN;
    END IF;
    CREATE TABLE joppa.field_changes (
        workspace text NOT NULL,
        address text NOT NULL,
        field text NOT NULL,
        at timestamptz NOT NULL,
        PRIMARY KEY (workspace,address,field)
    );
    CREATE INDEX field_changes_at ON joppa.field_changes(workspace,field,at,address);
    REVOKE ALL ON joppa.field_changes FROM PUBLIC;
    INSERT INTO joppa.field_changes(workspace,address,field,at)
    SELECT r.workspace,r.address,k.key,max(r.at)
    FROM (
        SELECT workspace,address,revision,at,data,
            lag(data) OVER (PARTITION BY workspace,address ORDER BY revision) AS previous
        FROM (
            SELECT workspace,address,revision,(document->>'at')::timestamptz AS at,
                CASE WHEN jsonb_typeof(document->'data')='object' THEN document->'data' ELSE '{}'::jsonb END AS data
            FROM joppa.object_revisions
            WHERE document->>'at' ~ '^\d{4}-\d{2}-\d{2}[T ]'
        ) d
    ) r
    CROSS JOIN LATERAL (
        SELECT jsonb_object_keys(r.data) UNION SELECT jsonb_object_keys(COALESCE(r.previous,'{}'::jsonb))
    ) k(key)
    WHERE (r.previous IS NOT NULL OR r.revision=1)
        AND r.data->k.key IS DISTINCT FROM r.previous->k.key
    GROUP BY r.workspace,r.address,k.key;
END $$;
