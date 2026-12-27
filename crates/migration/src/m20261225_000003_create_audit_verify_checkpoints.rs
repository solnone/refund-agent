//! Creates `audit_verify_checkpoints` so `AuditChainMonitor` resumes verification across restarts.

use sea_orm_migration::prelude::*;

const UP_SQL: &str = "\
CREATE TABLE IF NOT EXISTS audit_verify_checkpoints (
    shard_id SMALLINT PRIMARY KEY CHECK (shard_id >= 0 AND shard_id < 64),
    last_verified_id BIGINT NOT NULL CHECK (last_verified_id >= 0),
    last_verified_hash VARCHAR(64) NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);";

const DOWN_SQL: &str = "DROP TABLE IF EXISTS audit_verify_checkpoints;";

sql_migration!(UP_SQL, DOWN_SQL);
