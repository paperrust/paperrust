-- PaperRust: journal of media files that still have to be removed after documents were deleted for
-- good (emptying the trash). Expand-only, idempotent.
--
-- The rows are written in the SAME transaction that deletes the documents; the files are removed
-- only after that transaction committed, and the row is deleted once the files are gone. If the
-- transaction rolls back, the row vanishes with it and no file was touched. If the process dies
-- between commit and file removal, the row stays and the next "empty trash" run finishes the job
-- (pl_documents_write::file_cleanup::replay_pending).
--
-- Deliberately without a foreign key: the document row is gone when this row matters, and after
-- the restructuring stages (docs/DATAMODEL-V2.md) documents_document is a view.
-- Rollback: DROP TABLE IF EXISTS paperrust_file_cleanup;
CREATE TABLE IF NOT EXISTS paperrust_file_cleanup (
    document_id integer PRIMARY KEY,
    filename text NULL,
    archive_filename text NULL,
    mime_type text NOT NULL,
    created timestamptz NOT NULL DEFAULT now()
);
