-- Keep semantic vectors for current documents only.
-- Historical revisions stay searchable through full-text terms and titles.
DROP INDEX IF EXISTS joppa.search_revisions_waiting;
DROP INDEX IF EXISTS joppa.search_revisions_hash;
UPDATE joppa.search_revisions
SET embedding = NULL, embedding_profile = NULL, attempts = 0, last_error = NULL
WHERE embedding IS NOT NULL;
