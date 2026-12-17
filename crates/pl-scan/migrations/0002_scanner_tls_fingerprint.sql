-- PR-168: an https scanner is bound to the certificate it presented when an administrator
-- registered it (SHA-256 of the DER certificate, lower-case hex). NULL = plain http, or an https
-- scanner registered before this column existed (it must be confirmed once, see
-- docs/contract/pl-scan.md). Expand-only, idempotent.
-- Rollback: ALTER TABLE paperrust_scanner DROP COLUMN IF EXISTS tls_fingerprint;

ALTER TABLE paperrust_scanner ADD COLUMN IF NOT EXISTS tls_fingerprint varchar(64);
