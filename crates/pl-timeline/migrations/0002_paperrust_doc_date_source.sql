-- PaperRust timeline (audit PR-198): which row the detected dates were read from.
-- A document with versions has its text in the active version (newest version outside the trash),
-- not in the root row. `source_id` = documents_document.id of that row; NULL in rows written before
-- this column existed (they read the root). The detection is outdated when the active source
-- changes: version added, active version deleted or restored.
-- Expand-only (only an own paperrust_* table, no foreign key), idempotent.
-- Rollback: ALTER TABLE paperrust_doc_date_state DROP COLUMN IF EXISTS source_id;

ALTER TABLE paperrust_doc_date_state ADD COLUMN IF NOT EXISTS source_id integer;
