-- Vacuum and analyze high-churn projection tables after 2% of rows change, so dead rows
-- do not bloat indexes or trigger slow scans.
ALTER TABLE joppa.search_documents SET (autovacuum_vacuum_scale_factor = 0.02, autovacuum_analyze_scale_factor = 0.01);
ALTER TABLE joppa.search_revisions SET (autovacuum_vacuum_scale_factor = 0.02, autovacuum_analyze_scale_factor = 0.01);
ALTER TABLE joppa.field_changes SET (autovacuum_vacuum_scale_factor = 0.02, autovacuum_analyze_scale_factor = 0.01);
