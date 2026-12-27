//! Relaxes unique constraint on `refund_cases.workflow_id` so sequential workflow runs can persist distinct historical cases.

use sea_orm_migration::prelude::*;

const UP_SQL: &str = "\
ALTER TABLE refund_cases DROP CONSTRAINT IF EXISTS refund_cases_workflow_id_key;
CREATE INDEX IF NOT EXISTS idx_refund_cases_workflow_id ON refund_cases (workflow_id, created_at DESC);";

const DOWN_SQL: &str = "\
DROP INDEX IF EXISTS idx_refund_cases_workflow_id;
ALTER TABLE refund_cases ADD CONSTRAINT refund_cases_workflow_id_key UNIQUE (workflow_id);";

sql_migration!(UP_SQL, DOWN_SQL);
