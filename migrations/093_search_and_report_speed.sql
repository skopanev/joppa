-- Add trigram and local_id search indexes, and store per-report dimension field summaries.
DO $$
BEGIN
    IF to_regclass('joppa.search_revisions_title_trgm') IS NULL THEN
        CREATE INDEX search_revisions_title_trgm
            ON joppa.search_revisions USING gin (lower(title) gin_trgm_ops);
    END IF;
    IF to_regclass('joppa.search_documents_local_id') IS NULL THEN
        CREATE INDEX search_documents_local_id
            ON joppa.search_documents (workspace, local_id);
    END IF;
    IF to_regclass('joppa.test_report_dims') IS NULL THEN
        CREATE TABLE joppa.test_report_dims (
            report_id bigint PRIMARY KEY REFERENCES joppa.test_reports(id) ON DELETE CASCADE,
            total_rows integer NOT NULL,
            fields jsonb NOT NULL
        );
    END IF;
END $$;

-- Backfill only reports that have no summary row yet so repeat migrations stay fast.
WITH missing AS (
    SELECT r.id
    FROM joppa.test_reports r
    LEFT JOIN joppa.test_report_dims d ON d.report_id = r.id
    WHERE d.report_id IS NULL
),
counts AS (
    SELECT t.report_id, count(*)::integer AS total_rows
    FROM missing m
    JOIN joppa.test_results t ON t.report_id = m.id
    GROUP BY t.report_id
),
field_stats AS (
    SELECT t.report_id, e.key,
           count(*) FILTER (WHERE jsonb_typeof(e.value) = 'string' AND length(e.value #>> '{}') <= 128)::integer AS n,
           count(*) FILTER (WHERE jsonb_typeof(e.value) <> 'null' AND (jsonb_typeof(e.value) <> 'string' OR length(e.value #>> '{}') > 128)) AS bad,
           count(DISTINCT (e.value #>> '{}')) FILTER (WHERE jsonb_typeof(e.value) = 'string' AND length(e.value #>> '{}') <= 128) AS d,
           jsonb_agg(DISTINCT (e.value #>> '{}')) FILTER (WHERE jsonb_typeof(e.value) = 'string' AND length(e.value #>> '{}') <= 128) AS vals
    FROM missing m
    JOIN joppa.test_results t ON t.report_id = m.id
    CROSS JOIN LATERAL jsonb_each(t.fields) e(key, value)
    WHERE t.fields IS NOT NULL AND t.fields <> '{}'::jsonb
    GROUP BY t.report_id, e.key
),
per_report AS (
    SELECT report_id,
           jsonb_object_agg(
               key,
               jsonb_build_object(
                   'n', n,
                   'v', CASE WHEN bad = 0 AND d <= 64 THEN vals ELSE NULL END
               )
           ) AS fields
    FROM field_stats
    GROUP BY report_id
)
INSERT INTO joppa.test_report_dims(report_id, total_rows, fields)
SELECT m.id, COALESCE(c.total_rows, 0), COALESCE(p.fields, '{}'::jsonb)
FROM missing m
LEFT JOIN counts c ON c.report_id = m.id
LEFT JOIN per_report p ON p.report_id = m.id
ON CONFLICT (report_id) DO NOTHING;
