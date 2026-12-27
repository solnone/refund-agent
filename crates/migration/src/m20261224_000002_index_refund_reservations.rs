//! Indexes the order-to-transaction lookup used during refund reservation.

use sea_orm_migration::prelude::*;

const UP_SQL: &str = "\
CREATE INDEX IF NOT EXISTS idx_refund_cases_order_id ON refund_cases (order_id);
CREATE INDEX IF NOT EXISTS idx_refund_tx_case_status ON refund_transactions (case_id, status);";

const DOWN_SQL: &str = "\
DROP INDEX IF EXISTS idx_refund_tx_case_status;
DROP INDEX IF EXISTS idx_refund_cases_order_id;";

sql_migration!(UP_SQL, DOWN_SQL);
