-- Split clean vector prose from full-text content on current search documents.
-- Existing search_revisions vectors remain unchanged.
ALTER TABLE joppa.search_documents ADD COLUMN IF NOT EXISTS embed_content text;
