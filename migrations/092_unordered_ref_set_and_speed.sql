-- From this epoch on, multiple reference fields in a document contract compare by resolved
-- target set without regard to array order, so reordering references keeps PASS and parent_hash.
INSERT INTO joppa.replay_epochs(workspace, rule, first_position)
SELECT w.id, 'unordered_reference_contract', (SELECT COALESCE(max(e.position), 0) + 1 FROM joppa.events e WHERE e.workspace = w.id)
FROM joppa.workspaces w
ON CONFLICT (workspace, rule) DO NOTHING;

-- Speed up title substring matches in joppa_search via pg_trgm GIN index on lower(title).
CREATE EXTENSION IF NOT EXISTS pg_trgm;
CREATE INDEX IF NOT EXISTS search_documents_title_trgm
    ON joppa.search_documents USING gin (lower(title) gin_trgm_ops);

-- Vacuum high-churn state_entries and object_links after 2% dead tuples to prevent bloat.
ALTER TABLE joppa.state_entries SET (autovacuum_vacuum_scale_factor = 0.02, autovacuum_analyze_scale_factor = 0.01);
ALTER TABLE joppa.object_links SET (autovacuum_vacuum_scale_factor = 0.02, autovacuum_analyze_scale_factor = 0.01);
