//! Adds per-lease fencing token to `idempotency_keys` and `(action, id DESC)` index on `audit_logs`.

use sea_orm_migration::prelude::*;

const UP_SQL: &str = "\
ALTER TABLE idempotency_keys
    ADD COLUMN IF NOT EXISTS lease_token UUID;

COMMENT ON COLUMN idempotency_keys.lease_token
    IS 'Per-acquisition fencing token preventing stale timed-out workers from releasing or overwriting a newer lease';

CREATE INDEX IF NOT EXISTS idx_audit_logs_action_id
    ON audit_logs (action, id DESC);";

const DOWN_SQL: &str = "\
DROP INDEX IF EXISTS idx_audit_logs_action_id;
ALTER TABLE idempotency_keys DROP COLUMN IF EXISTS lease_token;";

sql_migration!(UP_SQL, DOWN_SQL);
