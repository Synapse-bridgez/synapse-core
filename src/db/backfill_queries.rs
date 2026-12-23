//! Database queries used exclusively by the fiat→swap backfill job (#1475).
//!
//! All writes use `ON CONFLICT DO NOTHING` so re-running the job against
//! already-processed rows is safe.  Callers that need idempotency at the
//! swap-order level should additionally check `swap_backfill_state` before
//! inserting into `swap_quotes` / `swap_orders`.

use chrono::{DateTime, Utc};
use sqlx::types::BigDecimal;
use sqlx::{PgExecutor, Result};
use std::str::FromStr;
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Amount validation
// ---------------------------------------------------------------------------

/// Typed error returned when a caller-supplied backfill amount is invalid.
///
/// Kept separate from `sqlx::Error` so callers can distinguish bad input from
/// a failed database write (issue #1874).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackfillAmountError {
    /// The amount string could not be parsed as a decimal.
    Unparseable(String),
    /// The amount parsed successfully but was zero or negative.
    NonPositive(String),
}

impl std::fmt::Display for BackfillAmountError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BackfillAmountError::Unparseable(raw) => {
                write!(f, "invalid backfill amount: could not parse {raw:?}")
            }
            BackfillAmountError::NonPositive(raw) => {
                write!(f, "invalid backfill amount: {raw:?} must be positive")
            }
        }
    }
}

impl std::error::Error for BackfillAmountError {}

/// Validate a decimal amount string for the backfill path.
///
/// Rejects anything that fails to parse or parses to `<= 0` before any query
/// is issued.  Returns the parsed `BigDecimal` on success.
pub fn validate_backfill_amount(raw: &str) -> std::result::Result<BigDecimal, BackfillAmountError> {
    let parsed = BigDecimal::from_str(raw.trim())
        .map_err(|_| BackfillAmountError::Unparseable(raw.to_string()))?;
    if parsed <= BigDecimal::from(0) {
        return Err(BackfillAmountError::NonPositive(raw.to_string()));
    }
    Ok(parsed)
}

// ---------------------------------------------------------------------------
// Source: Phase 1 transactions
// ---------------------------------------------------------------------------

/// A Phase 1 transaction row as read during backfill.  Only the columns
/// required to construct a swap hand-off are selected; the full `Transaction`
/// model is not used to avoid pulling in async-graphql derives.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct BackfillSourceRow {
    pub id: Uuid,
    pub stellar_account: String,
    /// Fiat amount.  Nullable: rows with a null amount are skipped by the
    /// backfill instead of aborting the batch (issue #1623).
    pub amount: Option<BigDecimal>,
    pub asset_code: String,
    pub callback_status: Option<String>,
    pub anchor_transaction_id: Option<String>,
    pub memo: Option<String>,
    pub memo_type: Option<String>,
    pub metadata: Option<serde_json::Value>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Fetch a batch of eligible Phase 1 transactions that have not yet been
/// backfilled.  "Eligible" means `status = 'completed'` and the row's id is
/// not already present in `swap_backfill_state` (regardless of dry-run flag).
///
/// Rows are returned in ascending `id` order so the caller can use the last
/// seen id as a cursor for the next batch, enabling restart-from-checkpoint.
pub async fn fetch_eligible_batch<'e>(
    executor: impl PgExecutor<'e>,
    after_id: Option<Uuid>,
    batch_size: i64,
) -> Result<Vec<BackfillSourceRow>> {
    // Use a correlated NOT EXISTS rather than a LEFT JOIN / IS NULL so the
    // query planner can short-circuit on the first matching backfill row.
    if let Some(cursor) = after_id {
        sqlx::query_as::<_, BackfillSourceRow>(
            "SELECT t.id, t.stellar_account, t.amount, t.asset_code, \
                    t.callback_status, t.anchor_transaction_id, \
                    t.memo, t.memo_type, t.metadata, t.created_at, t.updated_at \
             FROM transactions t \
             WHERE t.status = 'completed' \
               AND t.id > $1 \
               AND NOT EXISTS ( \
                   SELECT 1 FROM swap_backfill_state s \
                   WHERE s.transaction_id = t.id \
               ) \
             ORDER BY t.id \
             LIMIT $2",
        )
        .bind(cursor)
        .bind(batch_size)
        .fetch_all(executor)
        .await
    } else {
        sqlx::query_as::<_, BackfillSourceRow>(
            "SELECT t.id, t.stellar_account, t.amount, t.asset_code, \
                    t.callback_status, t.anchor_transaction_id, \
                    t.memo, t.memo_type, t.metadata, t.created_at, t.updated_at \
             FROM transactions t \
             WHERE t.status = 'completed' \
               AND NOT EXISTS ( \
                   SELECT 1 FROM swap_backfill_state s \
                   WHERE s.transaction_id = t.id \
               ) \
             ORDER BY t.id \
             LIMIT $1",
        )
        .bind(batch_size)
        .fetch_all(executor)
        .await
    }
}

/// Count of eligible (not yet processed) completed transactions.
/// Used by --dry-run to report expected work before any write.
pub async fn count_eligible<'e>(executor: impl PgExecutor<'e>) -> Result<i64> {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM transactions t \
         WHERE t.status = 'completed' \
           AND NOT EXISTS ( \
               SELECT 1 FROM swap_backfill_state s \
               WHERE s.transaction_id = t.id \
           )",
    )
    .fetch_one(executor)
    .await
}

// ---------------------------------------------------------------------------
// Checkpoint: swap_backfill_state
// ---------------------------------------------------------------------------

/// Record that `transaction_id` was processed in this run.  The primary-key
/// conflict guard makes this safe to call on re-runs.
pub async fn record_backfill_state<'e>(
    executor: impl PgExecutor<'e>,
    transaction_id: Uuid,
    swap_order_id: Option<Uuid>,
    dry_run: bool,
    run_id: &str,
    outcome: &str,
    error_detail: Option<&str>,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO swap_backfill_state \
           (transaction_id, swap_order_id, dry_run, backfill_run_id, outcome, error_detail) \
         VALUES ($1, $2, $3, $4, $5, $6) \
         ON CONFLICT (transaction_id) DO NOTHING",
    )
    .bind(transaction_id)
    .bind(swap_order_id)
    .bind(dry_run)
    .bind(run_id)
    .bind(outcome)
    .bind(error_detail)
    .execute(executor)
    .await
    .map(|_| ())
}

/// Progress summary for the current run — counts by outcome.
pub async fn backfill_progress<'e>(
    executor: impl PgExecutor<'e>,
    run_id: &str,
) -> Result<BackfillProgress> {
    sqlx::query_as::<_, BackfillProgress>(
        "SELECT \
           COALESCE(SUM(CASE WHEN outcome = 'created' THEN 1 ELSE 0 END), 0) AS created, \
           COALESCE(SUM(CASE WHEN outcome = 'skipped' THEN 1 ELSE 0 END), 0) AS skipped, \
           COALESCE(SUM(CASE WHEN outcome = 'error'   THEN 1 ELSE 0 END), 0) AS errors \
         FROM swap_backfill_state \
         WHERE backfill_run_id = $1",
    )
    .bind(run_id)
    .fetch_one(executor)
    .await
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct BackfillProgress {
    pub created: i64,
    pub skipped: i64,
    pub errors: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_zero_amount() {
        assert_eq!(
            validate_backfill_amount("0"),
            Err(BackfillAmountError::NonPositive("0".to_string()))
        );
        assert_eq!(
            validate_backfill_amount("0.00"),
            Err(BackfillAmountError::NonPositive("0.00".to_string()))
        );
    }

    #[test]
    fn rejects_negative_amount() {
        assert_eq!(
            validate_backfill_amount("-1.5"),
            Err(BackfillAmountError::NonPositive("-1.5".to_string()))
        );
    }

    #[test]
    fn rejects_non_numeric_amount() {
        assert_eq!(
            validate_backfill_amount("abc"),
            Err(BackfillAmountError::Unparseable("abc".to_string()))
        );
        assert_eq!(
            validate_backfill_amount(""),
            Err(BackfillAmountError::Unparseable(String::new()))
        );
    }

    #[test]
    fn accepts_positive_amount() {
        let parsed = validate_backfill_amount("12.34").expect("valid amount");
        assert_eq!(parsed, BigDecimal::from_str("12.34").unwrap());
    }
}
