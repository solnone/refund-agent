//! Adds composite and partial indexes matching hot operational query predicates.

use sea_orm_migration::prelude::*;

const UP_SQL: &str = "\
CREATE INDEX IF NOT EXISTS idx_notification_outbox_terminal_updated
    ON notification_outbox (updated_at ASC)
    WHERE status IN ('SENT', 'DEAD_LETTER');

CREATE INDEX IF NOT EXISTS idx_refund_cases_status_updated
    ON refund_cases (status, updated_at DESC, id DESC);

CREATE INDEX IF NOT EXISTS idx_refund_cases_customer_updated
    ON refund_cases (customer_line_id, updated_at DESC, id DESC);

CREATE INDEX IF NOT EXISTS idx_audit_logs_entity_id
    ON audit_logs (entity_type, entity_id, id ASC);";

const DOWN_SQL: &str = "\
DROP INDEX IF EXISTS idx_audit_logs_entity_id;
DROP INDEX IF EXISTS idx_refund_cases_customer_updated;
DROP INDEX IF EXISTS idx_refund_cases_status_updated;
DROP INDEX IF EXISTS idx_notification_outbox_terminal_updated;";

sql_migration!(UP_SQL, DOWN_SQL);
