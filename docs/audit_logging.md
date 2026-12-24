# Audit Logging Implementation (Issue #20)

## Overview

This implementation provides a **tamper-evident audit logging system** for all critical changes in the Synapse Core financial system. It ensures strict audit trails for compliance with SOC2/ISO standards.

## Architecture

### Database Schema

`audit_logs` is a **range-partitioned parent table** keyed on `created_at`, with one child partition per month. Writes go through the partitioned path in `src/db/audit.rs` and `src/db/partition.rs`; the parent table itself holds no rows. The partition mechanics (partition naming, creation, and maintenance) are described in [docs/partitioning.md](partitioning.md) and are not repeated here.

The parent table is declared as:

```sql
CREATE TABLE audit_logs (
    id UUID NOT NULL DEFAULT gen_random_uuid(),
    entity_id UUID NOT NULL,
    entity_type VARCHAR(50) NOT NULL,
    action VARCHAR(50) NOT NULL,
    old_val JSONB,
    new_val JSONB,
    actor VARCHAR(255) NOT NULL DEFAULT 'system',
    timestamp TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (id, created_at)
) PARTITION BY RANGE (created_at);
```

**Key Design Decisions:**
- **Partitioned by time**: `created_at` is part of the primary key (`PRIMARY KEY (id, created_at)`), which PostgreSQL requires for partitioned tables. Monthly child partitions are created by `src/db/partition.rs`.
- **Append-Only**: Rows are never updated. There is no scheduled purge job registered in `src/services/scheduler.rs`; retention is handled by dropping old monthly partitions (see [docs/partitioning.md](partitioning.md)).
- **JSONB Storage**: Flexible diff format for any entity changes.
- **Indexed for Performance**: Indexes are defined on the parent table and inherited by every partition.
- **Timestamps**: `timestamp` and `created_at` both default to `NOW()` in the database. `AuditLog::log()` does not write either column, so both record the insert time. `created_at` is the partition key.
- **Actor Tracking**: Records who (system/user) made the change.

### Indexes

Indexes are created on the partitioned parent and automatically applied to each monthly partition:

```sql
CREATE INDEX idx_audit_logs_entity_id ON audit_logs(entity_id);
CREATE INDEX idx_audit_logs_entity_type ON audit_logs(entity_type);
CREATE INDEX idx_audit_logs_timestamp ON audit_logs(timestamp);
CREATE INDEX idx_audit_logs_actor ON audit_logs(actor);
CREATE INDEX idx_audit_logs_action ON audit_logs(action);
CREATE INDEX idx_audit_logs_entity_timestamp ON audit_logs(entity_id, timestamp DESC);
```

These indexes enable fast queries for audit trail reporting and forensic analysis. Because queries against the parent table are pruned to the relevant monthly partitions when a `created_at` predicate is supplied, always filter on `created_at` where possible.

## Implementation Details

### Files Changed

1. **migrations/20260220000001_audit_logs.sql**
   - Creates the audit_logs table with proper schema
   - Defines all required indexes

2. **src/db/audit.rs**
   - `AuditLog` struct: Represents an audit log entry
   - `AuditLog::log()`: Generic logging function; inserts `entity_id`, `entity_type`, `action`, `old_val`, `new_val` and `actor`
   - `AuditLog::log_status_change()`: Logs status transitions
   - `AuditLog::log_field_update()`: Logs field changes
   - `AuditLog::log_creation()`: Logs entity creation
   - `AuditLog::log_deletion()`: Logs entity deletion

3. **src/db/queries.rs**
   - Updated `insert_transaction()`: Logs transaction creation
   - Updated `update_transactions_settlement()`: Logs settlement assignment
   - Updated `insert_settlement()`: Logs settlement creation
   - `get_audit_logs()`: Retrieves the audit trail for one entity with keyset pagination

4. **src/db/mod.rs**
   - Added `pub mod audit;`

5. **Cargo.toml**
   - Added `bigdecimal = { version = "0.3", features = ["serde"] }`
   - Added `ipnet = "2.9"`

### Key Features

#### 1. Transaction Safety
All audit logs are recorded **in the same database transaction** as the entity change:

```rust
pub async fn insert_transaction(pool: &PgPool, tx: &Transaction) -> Result<Transaction> {
    let mut transaction = pool.begin().await?;
    
    // Insert transaction
    let result = sqlx::query_as::<_, Transaction>(...)
        .fetch_one(&mut *transaction)
        .await?;

    // Log creation in same transaction
    AuditLog::log_creation(
        &mut transaction,
        result.id,
        ENTITY_TRANSACTION,
        created_data,
        "system",
    )
    .await?;

    transaction.commit().await?;
    Ok(result)
}
```

If either the entity insertion or audit log fails, **both are rolled back**.

#### 2. Comprehensive Audit Trail

**Creation Events:**
```json
{
    "action": "created",
    "old_val": null,
    "new_val": {
        "stellar_account": "...",
        "amount": "1000.00",
        "asset_code": "USDC",
        "status": "pending"
    },
    "actor": "system"
}
```

**Status Updates:**
```json
{
    "action": "status_update",
    "old_val": { "status": "pending" },
    "new_val": { "status": "completed" },
    "actor": "system"
}
```

**Field Updates:**
```json
{
    "action": "settlement_id_update",
    "old_val": { "settlement_id": null },
    "new_val": { "settlement_id": "550e8400-e29b-41d4-a716-446655440000" },
    "actor": "system"
}
```

#### 3. Entity Types

Currently tracked entities:
- `ENTITY_TRANSACTION`: Transaction entities
- `ENTITY_SETTLEMENT`: Settlement entities

These are defined as constants in `src/db/audit.rs` for type safety.

### Audit Logging Points

#### Transaction Creation (insert_transaction)
Logs when a new transaction is created with all initial details.

#### Settlement Creation (insert_settlement)
Logs when a settlement is created with aggregated amounts and transaction counts.

#### Settlement Assignment (update_transactions_settlement)
Logs for each transaction when it's linked to a settlement, tracking the relationship change.

## Usage Examples

### Logging a Status Change
```rust
AuditLog::log_status_change(
    &mut tx,
    settlement.id,
    ENTITY_SETTLEMENT,
    "pending",
    "completed",
    "api-user-123",
).await?;
```

### Logging a Field Update
```rust
AuditLog::log_field_update(
    &mut tx,
    transaction.id,
    ENTITY_TRANSACTION,
    "amount",
    json!("1000.00"),
    json!("1050.00"),
    "admin",
).await?;
```

### Logging Entity Creation
```rust
AuditLog::log_creation(
    &mut tx,
    entity.id,
    ENTITY_TRANSACTION,
    json!({
        "stellar_account": "...",
        "amount": "1000.00",
        "asset_code": "USDC"
    }),
    "system",
).await?;
```

### Retrieving Audit Trail
```rust
// First page, newest first. Pass the (timestamp, id) of the last row of the
// previous page as the cursor to fetch the next page.
let logs = queries::get_audit_logs(
    &pool,
    entity_id,
    20,    // limit
    None,  // cursor: Option<(DateTime<Utc>, Uuid)>
).await?;

for (id, entity_id, entity_type, action, old_val, new_val, actor, timestamp) in logs {
    println!("{timestamp} {entity_id}: {entity_type} {action} by {actor}");
}
```

## Batched audit log writes

For non-transactional audit write paths that do not need to participate in a
business-entity transaction, `src/db/audit.rs` provides `AuditLogBatcher`.

- **Buffering:** records are queued in memory and flushed as a batch.
- **Size trigger:** when the buffer reaches `DEFAULT_AUDIT_BATCH_SIZE` (100),
  the batcher flushes automatically.
- **Time trigger:** the application spawns a periodic flush loop using
  `audit_flush_interval()` (default 5 seconds, configurable via
  `AUDIT_LOG_FLUSH_INTERVAL_SECS`).
- **Single connection/transaction per flush:** `PgAuditLogSink::write_batch`
  opens one database transaction and writes the whole batch before committing.
- **Failure behavior:** if a flush fails, the batch is restored to the buffer
  and the error is returned to the caller; records are not dropped silently.
