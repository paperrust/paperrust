-- pl_api_v2.0003_paperrust_role_audit – append-only history of the roles API (PR-345, contract
-- docs/contract/pl-api-v2.md "Rollen"). Expand-only and idempotent: runs on the first call of the roles
-- API (pl_api_v2::roles::ensure) and via `manage migrate` once registered there.
--
-- paperrust_role_assignment keeps only the *current* role per user/group (one row, overwritten). This
-- table keeps every confirmed change: who, when, which target, and the effective state before and after.
-- Rows are only ever inserted, in the same transaction as the change they describe. No foreign keys: the
-- history must survive the deletion of the role, the user and the group.
--
--   action       assign | role_create | role_change | role_delete | mode
--   subject      'user' | 'group' for assign, otherwise NULL
--   old_state /  assign (user):  {"is_superuser", "is_staff", "permissions": [...]}
--   new_state    assign (group): {"permissions": [...]}
--                role_*:         {"name", "description", "permissions": [...]} (NULL = did not exist)
--                mode:           {"mode": "classic" | "custom"}
-- Rollback: DROP TABLE paperrust_role_audit;
SELECT pg_advisory_xact_lock(hashtext('paperrust_role'));

CREATE TABLE IF NOT EXISTS paperrust_role_audit (
    id bigserial PRIMARY KEY,
    at timestamptz NOT NULL DEFAULT now(),
    actor_id bigint,
    action varchar(16) NOT NULL CHECK (action IN ('assign', 'role_create', 'role_change', 'role_delete', 'mode')),
    subject varchar(5) CHECK (subject IS NULL OR subject IN ('user', 'group')),
    subject_id bigint,
    role_id bigint,
    old_state jsonb,
    new_state jsonb
);
CREATE INDEX IF NOT EXISTS paperrust_role_audit_subject ON paperrust_role_audit (subject, subject_id, id) WHERE subject IS NOT NULL;
CREATE INDEX IF NOT EXISTS paperrust_role_audit_role ON paperrust_role_audit (role_id, id) WHERE role_id IS NOT NULL;
