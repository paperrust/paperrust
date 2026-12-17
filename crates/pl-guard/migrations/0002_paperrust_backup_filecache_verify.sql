-- pl-guard: checksum cache of the backup gets a change marker and a verification time
-- (audit finding PR-161: size + modification time alone do not prove unchanged content).
-- Expand-only, idempotent. Existing rows keep NULL: the change time is filled in on the next
-- run, the content is read again once within the verification period.
-- Rollback: ALTER TABLE paperrust_backup_filecache DROP COLUMN IF EXISTS ctime_ns, DROP COLUMN IF EXISTS verified_at;

ALTER TABLE paperrust_backup_filecache ADD COLUMN IF NOT EXISTS ctime_ns bigint;
ALTER TABLE paperrust_backup_filecache ADD COLUMN IF NOT EXISTS verified_at timestamptz;
