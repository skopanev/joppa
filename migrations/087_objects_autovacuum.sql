-- Vacuum and analyze objects after 2% of its rows change, so an index read of a list finds
-- few dead rows and does not visit the table for them.
ALTER TABLE joppa.objects SET (autovacuum_vacuum_scale_factor = 0.02, autovacuum_analyze_scale_factor = 0.02);
