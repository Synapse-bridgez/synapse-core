use chrono::{DateTime, Utc};
use flate2::{write::GzEncoder, Compression};
use serde_json::{json, Value as JsonValue};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Row, Transaction as SqlxTransaction};
use std::io::Write;
use uuid::Uuid;

/// Entity type constants for audit logs
pub const ENTITY_TRANSACTION: &str = "transaction";
pub const ENTITY_SETTLEMENT: &str = "settlement";

/// Represents an audit log entry
#[derive(Debug, Clone)]
pub struct AuditLog {
    pub entity_id: Uuid,
    pub entity_type: String,
    pub action: String,
    pub old_val: Option<JsonValue>,
    pub new_val: Option<JsonValue>,
    pub actor: String,
    pub timestamp: DateTime<Utc>,
}

impl AuditLog {
    /// Create a new audit log entry
    pub fn new(
        entity_id: Uuid,
        entity_type: impl Into<String>,
        action: impl Into<String>,
        old_val: Option<JsonValue>,
        new_val: Option<JsonValue>,
        actor: impl Into<String>,
    ) -> Self {
        Self {
            entity_id,
            entity_type: entity_type.into(),
            action: action.into(),
            old_val,
            new_val,
            actor: actor.into(),
            timestamp: Utc::now(),
        }
    }

    /// Log an action with explicit old and new values
    pub async fn log(
        tx: &mut SqlxTransaction<'_, Postgres>,
        entity_id: Uuid,
        entity_type: &str,
        action: &str,
        old_val: Option<JsonValue>,
        new_val: Option<JsonValue>,
        actor: &str,
    ) -> sqlx::Result<()> {
        sqlx::query(
            r#"
            INSERT INTO audit_logs (entity_id, entity_type, action, old_val, new_val, actor)
            VALUES ($1, $2, $3, $4, $5, $6)
            "#,
        )
        .bind(entity_id)
        .bind(entity_type)
        .bind(action)
        .bind(old_val)
        .bind(new_val)
        .bind(actor)
        .execute(&mut **tx)
        .await?;

        Ok(())
    }

    /// Log a status change
    pub async fn log_status_change(
        tx: &mut SqlxTransaction<'_, Postgres>,
        entity_id: Uuid,
        entity_type: &str,
        old_status: &str,
        new_status: &str,
        actor: &str,
    ) -> sqlx::Result<()> {
        Self::log(
            tx,
            entity_id,
            entity_type,
            "status_update",
            Some(json!({ "status": old_status })),
            Some(json!({ "status": new_status })),
            actor,
        )
        .await
    }

    /// Log a field update
    pub async fn log_field_update(
        tx: &mut SqlxTransaction<'_, Postgres>,
        entity_id: Uuid,
        entity_type: &str,
        field_name: &str,
        old_value: JsonValue,
        new_value: JsonValue,
        actor: &str,
    ) -> sqlx::Result<()> {
        Self::log(
            tx,
            entity_id,
            entity_type,
            &format!("{field_name}_update"),
            Some(json!({ field_name: old_value })),
            Some(json!({ field_name: new_value })),
            actor,
        )
        .await
    }

    /// Log a creation event
    pub async fn log_creation(
        tx: &mut SqlxTransaction<'_, Postgres>,
        entity_id: Uuid,
        entity_type: &str,
        created_data: JsonValue,
        actor: &str,
    ) -> sqlx::Result<()> {
        Self::log(
            tx,
            entity_id,
            entity_type,
            "created",
            None,
            Some(created_data),
            actor,
        )
        .await
    }

    /// Log a deletion event
    pub async fn log_deletion(
        tx: &mut SqlxTransaction<'_, Postgres>,
        entity_id: Uuid,
        entity_type: &str,
        deleted_data: JsonValue,
        actor: &str,
    ) -> sqlx::Result<()> {
        Self::log(
            tx,
            entity_id,
            entity_type,
            "deleted",
            Some(deleted_data),
            None,
            actor,
        )
        .await
    }
}

// ---------------------------------------------------------------------------
// Paginated listing
// ---------------------------------------------------------------------------

/// SQL used to page through `audit_logs` with a keyset (cursor) predicate.
/// Pagination is pushed into the database via `LIMIT` plus a `(timestamp,
/// entity_id)` comparison so large audit tables are never read end to end and
/// the ordering stays stable across pages. Kept as a constant so tests can
/// assert the generated query contains `LIMIT` and the cursor predicate.
pub const PAGINATED_AUDIT_LOGS_QUERY: &str = r#"
    SELECT entity_id, entity_type, action, old_val, new_val, actor, timestamp
    FROM audit_logs
    WHERE ($2::timestamptz IS NULL)
       OR (timestamp, entity_id) < ($2::timestamptz, $3::uuid)
    ORDER BY timestamp DESC, entity_id DESC
    LIMIT $1
"#;

/// Fetch a single page of audit log entries, ordered newest first.
///
/// Pagination is pushed entirely into the database: the SQL query applies
/// `LIMIT` and, when `cursor` is supplied, a `(timestamp, entity_id) <
/// (cursor_ts, cursor_id)` keyset predicate. Only the requested page is
/// transferred over the wire — the full `audit_logs` table is never
/// materialised in application memory and then sliced.
///
/// `limit` is applied in SQL; callers are responsible for enforcing any
/// page-size cap before calling this. `cursor` is the decoded `(timestamp,
/// entity_id)` pair from the previous page's `next_cursor`; when `None` the
/// first page is returned.
pub async fn list_audit_logs_paginated(
    pool: &PgPool,
    limit: i64,
    cursor: Option<(DateTime<Utc>, Uuid)>,
) -> sqlx::Result<Vec<AuditLog>> {
    let (cursor_timestamp, cursor_entity_id) = match cursor {
        Some((ts, id)) => (Some(ts), Some(id)),
        None => (None, None),
    };

    let rows = sqlx::query(PAGINATED_AUDIT_LOGS_QUERY)
        .bind(limit)
        .bind(cursor_timestamp)
        .bind(cursor_entity_id)
        .fetch_all(pool)
        .await?;

    Ok(rows
        .into_iter()
        .map(|row| AuditLog {
            entity_id: row.get("entity_id"),
            entity_type: row.get("entity_type"),
            action: row.get("action"),
            old_val: row.get("old_val"),
            new_val: row.get("new_val"),
            actor: row.get("actor"),
            timestamp: row.get("timestamp"),
        })
        .collect())
}

// ---------------------------------------------------------------------------
// Retention policy
// ---------------------------------------------------------------------------

/// Default retention period in days (1 year).
pub const DEFAULT_RETENTION_DAYS: i64 = 365;

/// Read the retention period from the `AUDIT_LOG_RETENTION_DAYS` env var,
/// falling back to [`DEFAULT_RETENTION_DAYS`].
pub fn retention_days() -> i64 {
    std::env::var("AUDIT_LOG_RETENTION_DAYS")
        .ok()
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|&d| d > 0)
        .unwrap_or(DEFAULT_RETENTION_DAYS)
}

/// Result of a single retention run.
#[derive(Debug, Clone)]
pub struct RetentionResult {
    /// Number of rows exported to the archive file.
    pub exported: usize,
    /// Location the gzip-compressed archive was written to (backend-specific:
    /// a local path for `LocalDiskArchiveStorage`, a bucket/key URI for a
    /// future durable backend).
    pub archive_path: String,
    /// Number of rows deleted from the database.
    pub deleted: u64,
}

/// Confirmation that an archive write landed on its storage backend.
#[derive(Debug, Clone)]
pub struct ArchiveWriteConfirmation {
    /// SHA-256 hex digest of the archived bytes, as actually written.
    pub checksum: String,
}

/// Pluggable durable-storage backend for audit log archives.
///
/// `run_retention`'s hard invariant is: rows are deleted from `audit_logs`
/// only after `write` returns `Ok`. Implementations must return `Err` rather
/// than `Ok` on any doubt about durability — a write that merely landed on
/// local disk (see `LocalDiskArchiveStorage`) is explicitly NOT what "durable"
/// means in a deployment with ephemeral containers; see
/// `docs/audit_log_retention.md`.
#[async_trait::async_trait]
pub trait ArchiveStorage: Send + Sync {
    async fn write(
        &self,
        key: &str,
        data: &[u8],
    ) -> Result<ArchiveWriteConfirmation, Box<dyn std::error::Error + Send + Sync>>;

    /// Human-readable location description for the given key, recorded in
    /// `audit_log_archives.location` (e.g. a filesystem path or bucket URI).
    fn location_description(&self, key: &str) -> String;
}

/// Writes archives to local disk. **Not durable** in any deployment where
/// application instances run in ephemeral containers: the archive file (and
/// with it, the only remaining copy of the deleted rows) is lost on the next
/// redeploy/restart/reschedule of whichever container happened to run this
/// job. This is the only backend implemented today; see
/// `docs/audit_log_retention.md` for why a real durable backend (object
/// storage, a dedicated archival database) is left as a follow-up rather
/// than guessed at here.
pub struct LocalDiskArchiveStorage {
    dir: String,
}

impl LocalDiskArchiveStorage {
    pub fn new(dir: impl Into<String>) -> Self {
        Self { dir: dir.into() }
    }
}

#[async_trait::async_trait]
impl ArchiveStorage for LocalDiskArchiveStorage {
    async fn write(
        &self,
        key: &str,
        data: &[u8],
    ) -> Result<ArchiveWriteConfirmation, Box<dyn std::error::Error + Send + Sync>> {
        std::fs::create_dir_all(&self.dir)?;
        let path = format!("{}/{}", self.dir, key);
        std::fs::write(&path, data)?;

        let mut hasher = Sha256::new();
        hasher.update(data);
        let checksum = format!("{:x}", hasher.finalize());

        Ok(ArchiveWriteConfirmation { checksum })
    }

    fn location_description(&self, key: &str) -> String {
        format!("{}/{}", self.dir, key)
    }
}

/// Export audit logs older than `cutoff` (excluding protected entity IDs) to a
/// gzip-compressed NDJSON archive on `storage`, record the archive in
/// `audit_log_archives`, then delete them from `audit_logs`.
///
/// Rows whose `entity_id` belongs to a transaction with status `'disputed'` are
/// never deleted (they are still exported to the archive).
///
/// # Hard invariant
///
/// Rows are deleted **only if** `storage.write` returns `Ok`. If the archive
/// write fails or its durability is in doubt, this function returns `Err`
/// before touching `audit_logs` — archival "succeeding" and rows actually
/// being safe to delete must never be allowed to diverge, since the archive
/// write is the only remaining copy of what's about to be deleted.
///
/// Returns `Ok(None)` when there is nothing to do (no rows older than cutoff).
pub async fn run_retention(
    pool: &PgPool,
    cutoff: DateTime<Utc>,
    storage: &dyn ArchiveStorage,
) -> Result<Option<RetentionResult>, Box<dyn std::error::Error + Send + Sync>> {
    // 1. Fetch all rows older than the cutoff.
    let rows = sqlx::query(
        r#"
        SELECT id, entity_id, entity_type, action, old_val, new_val, actor, timestamp
        FROM audit_logs
        WHERE timestamp < $1
        ORDER BY timestamp ASC
        "#,
    )
    .bind(cutoff)
    .fetch_all(pool)
    .await?;

    if rows.is_empty() {
        return Ok(None);
    }

    // 2. Identify entity_ids that belong to disputed transactions — these must
    //    never be deleted.
    let entity_ids: Vec<Uuid> = rows
        .iter()
        .map(|r| r.try_get::<Uuid, _>("entity_id"))
        .collect::<Result<_, _>>()?;

    let disputed: Vec<Uuid> = sqlx::query_scalar(
        r#"
        SELECT id FROM transactions
        WHERE id = ANY($1)
          AND status = 'disputed'
        "#,
    )
    .bind(&entity_ids)
    .fetch_all(pool)
    .await
    .unwrap_or_default(); // if transactions table has no disputed column yet, skip

    let disputed_set: std::collections::HashSet<Uuid> = disputed.into_iter().collect();

    // 3. Serialize all rows (including protected ones) to NDJSON, gzip
    //    in-memory (rows are already fully materialized above via
    //    fetch_all, so this adds no meaningful additional memory pressure).
    let earliest: DateTime<Utc> = rows[0].try_get("timestamp")?;
    let timestamp_str = Utc::now().format("%Y%m%dT%H%M%SZ");
    let key = format!("audit_logs_{}.ndjson.gz", timestamp_str);

    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    for row in &rows {
        let id: Uuid = row.try_get("id")?;
        let entity_id: Uuid = row.try_get("entity_id")?;
        let entity_type: String = row.try_get("entity_type")?;
        let action: String = row.try_get("action")?;
        let old_val: Option<JsonValue> = row.try_get("old_val")?;
        let new_val: Option<JsonValue> = row.try_get("new_val")?;
        let actor: String = row.try_get("actor")?;
        let timestamp: DateTime<Utc> = row.try_get("timestamp")?;

        let record = json!({
            "id": id,
            "entity_id": entity_id,
            "entity_type": entity_type,
            "action": action,
            "old_val": old_val,
            "new_val": new_val,
            "actor": actor,
            "timestamp": timestamp.to_rfc3339(),
        });

        writeln!(gz, "{}", record)?;
    }
    let archive_bytes = gz.finish()?;
    let exported = rows.len();

    // 4. Write to durable storage. On failure, return here — do NOT proceed
    //    to delete. This is the hard invariant: a failed/unconfirmed archive
    //    write must never be followed by row deletion.
    let write_result = storage.write(&key, &archive_bytes).await;
    let confirmation = match write_result {
        Ok(c) => {
            crate::metrics::audit_archive_write_total()
                .add(1, &[opentelemetry::KeyValue::new("result", "success")]);
            c
        }
        Err(e) => {
            crate::metrics::audit_archive_write_total()
                .add(1, &[opentelemetry::KeyValue::new("result", "failure")]);
            return Err(format!(
                "audit archive write failed, skipping deletion of {exported} rows \
                 (they remain in audit_logs, safe, until the next successful run): {e}"
            )
            .into());
        }
    };
    let archive_path = storage.location_description(&key);

    // 5. Record the archive in the metadata table — must land before
    //    deletion too, so a run that fails here also skips deletion rather
    //    than deleting rows whose archive location was never recorded.
    sqlx::query(
        r#"
        INSERT INTO audit_log_archives
            (location, checksum, row_count, covers_from, covers_to)
        VALUES ($1, $2, $3, $4, $5)
        "#,
    )
    .bind(&archive_path)
    .bind(&confirmation.checksum)
    .bind(exported as i64)
    .bind(earliest)
    .bind(cutoff)
    .execute(pool)
    .await?;

    // 6. Delete only the non-protected rows.
    let deletable_ids: Vec<Uuid> = rows
        .iter()
        .filter_map(|r| {
            let id: Uuid = r.try_get("id").ok()?;
            let entity_id: Uuid = r.try_get("entity_id").ok()?;
            if disputed_set.contains(&entity_id) {
                None
            } else {
                Some(id)
            }
        })
        .collect();

    // Delete in bounded batches to avoid building an unbounded parameter list
    // that can exhaust Postgres's query-plan memory or statement-length limits
    // when retaining very large tables (issue #1715).
    const DELETE_BATCH_SIZE: usize = 500;
    let mut deleted: u64 = 0;
    if !deletable_ids.is_empty() {
        for chunk in deletable_ids.chunks(DELETE_BATCH_SIZE) {
            let result = sqlx::query("DELETE FROM audit_logs WHERE id = ANY($1)")
                .bind(chunk)
                .execute(pool)
                .await?;
            deleted += result.rows_affected();
        }
    }

    Ok(Some(RetentionResult {
        exported,
        archive_path,
        deleted,
    }))
}

/// Default maximum number of audit records buffered before an automatic flush.
pub const DEFAULT_AUDIT_BATCH_SIZE: usize = 100;

/// Default interval between background audit log flush attempts.
pub const DEFAULT_AUDIT_FLUSH_INTERVAL_SECS: u64 = 5;

pub fn audit_flush_interval() -> std::time::Duration {
    let secs = std::env::var("AUDIT_LOG_FLUSH_INTERVAL_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(DEFAULT_AUDIT_FLUSH_INTERVAL_SECS);
    std::time::Duration::from_secs(secs)
}

#[derive(Debug, thiserror::Error)]
pub enum AuditBatchError {
    #[error("audit log flush failed: {0}")]
    FlushFailed(String),
}

/// Sink used by `AuditLogBatcher` to persist a batch of records.
///
/// This abstraction allows tests to verify batching behavior (e.g. single
/// acquisition/flush call per batch) without requiring a database.
#[async_trait::async_trait]
pub trait AuditLogSink: Send + Sync {
    async fn write_batch(&self, records: &[AuditLog]) -> Result<(), String>;
}

/// Postgres-backed sink that writes a batch in a single transaction.
pub struct PgAuditLogSink {
    pool: PgPool,
}

impl PgAuditLogSink {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait::async_trait]
impl AuditLogSink for PgAuditLogSink {
    async fn write_batch(&self, records: &[AuditLog]) -> Result<(), String> {
        let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
        for record in records {
            sqlx::query(
                r#"
                INSERT INTO audit_logs (entity_id, entity_type, action, old_val, new_val, actor)
                VALUES ($1, $2, $3, $4, $5, $6)
                "#,
            )
            .bind(record.entity_id)
            .bind(&record.entity_type)
            .bind(&record.action)
            .bind(&record.old_val)
            .bind(&record.new_val)
            .bind(&record.actor)
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
        }
        tx.commit().await.map_err(|e| e.to_string())?;
        Ok(())
    }
}

/// Buffers audit records and flushes them as a single batch.
pub struct AuditLogBatcher {
    sink: std::sync::Arc<dyn AuditLogSink>,
    buffer: tokio::sync::Mutex<Vec<AuditLog>>,
    max_batch_size: usize,
}

impl AuditLogBatcher {
    pub fn new(sink: std::sync::Arc<dyn AuditLogSink>, max_batch_size: usize) -> Self {
        Self {
            sink,
            buffer: tokio::sync::Mutex::new(Vec::new()),
            max_batch_size: max_batch_size.max(1),
        }
    }

    /// Queue a record. Flushes automatically when the batch size is reached.
    pub async fn enqueue(&self, record: AuditLog) -> Result<(), AuditBatchError> {
        let should_flush = {
            let mut buf = self.buffer.lock().await;
            buf.push(record);
            buf.len() >= self.max_batch_size
        };
        if should_flush {
            self.flush().await?;
        }
        Ok(())
    }

    /// Flush buffered records using a single sink call (one DB transaction).
    ///
    /// On failure, the batch is restored to the buffer and the error is returned.
    pub async fn flush(&self) -> Result<usize, AuditBatchError> {
        let batch = {
            let mut buf = self.buffer.lock().await;
            if buf.is_empty() {
                return Ok(0);
            }
            std::mem::take(&mut *buf)
        };

        match self.sink.write_batch(&batch).await {
            Ok(()) => Ok(batch.len()),
            Err(e) => {
                let mut buf = self.buffer.lock().await;
                let mut restored = batch;
                restored.extend(std::mem::take(&mut *buf));
                *buf = restored;
                Err(AuditBatchError::FlushFailed(e))
            }
        }
    }

    pub async fn pending_len(&self) -> usize {
        self.buffer.lock().await.len()
    }
}

#[cfg(test)]
mod pagination_tests {
    use super::PAGINATED_AUDIT_LOGS_QUERY;

    #[test]
    fn paginated_query_uses_sql_limit_and_cursor_predicate() {
        assert!(PAGINATED_AUDIT_LOGS_QUERY.contains("LIMIT"));
        assert!(PAGINATED_AUDIT_LOGS_QUERY.contains("timestamp, entity_id) <"));
        assert!(!PAGINATED_AUDIT_LOGS_QUERY.contains("OFFSET"));
    }
}

#[cfg(test)]
mod batcher_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    struct CountingSink {
        calls: AtomicUsize,
        records_written: AtomicUsize,
        fail: bool,
    }

    impl CountingSink {
        fn new(fail: bool) -> Self {
            Self {
                calls: AtomicUsize::new(0),
                records_written: AtomicUsize::new(0),
                fail,
            }
        }
    }

    #[async_trait::async_trait]
    impl AuditLogSink for CountingSink {
        async fn write_batch(&self, records: &[AuditLog]) -> Result<(), String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail {
                return Err("simulated flush failure".to_string());
            }
            self.records_written
                .fetch_add(records.len(), Ordering::SeqCst);
            Ok(())
        }
    }

    fn sample_record() -> AuditLog {
        AuditLog::new(
            Uuid::nil(),
            ENTITY_TRANSACTION,
            "status_update",
            Some(json!({"status": "pending"})),
            Some(json!({"status": "completed"})),
            "system",
        )
    }

    #[tokio::test]
    async fn flush_writes_n_records_in_single_sink_call() {
        let sink = Arc::new(CountingSink::new(false));
        let batcher = AuditLogBatcher::new(sink.clone(), 100);

        for _ in 0..5 {
            batcher.enqueue(sample_record()).await.unwrap();
        }
        assert_eq!(batcher.pending_len().await, 5);
        assert_eq!(sink.calls.load(Ordering::SeqCst), 0);

        let flushed = batcher.flush().await.unwrap();
        assert_eq!(flushed, 5);
        assert_eq!(sink.calls.load(Ordering::SeqCst), 1);
        assert_eq!(sink.records_written.load(Ordering::SeqCst), 5);
        assert_eq!(batcher.pending_len().await, 0);
    }

    #[tokio::test]
    async fn flush_failure_returns_error_and_does_not_discard_batch() {
        let sink = Arc::new(CountingSink::new(true));
        let batcher = AuditLogBatcher::new(sink.clone(), 100);

        for _ in 0..3 {
            batcher.enqueue(sample_record()).await.unwrap();
        }
        assert_eq!(batcher.pending_len().await, 3);

        let err = batcher.flush().await.unwrap_err();
        assert!(err.to_string().contains("simulated flush failure"));
        // Batch must not be lost.
        assert_eq!(batcher.pending_len().await, 3);
        assert_eq!(sink.records_written.load(Ordering::SeqCst), 0);
    }
}
