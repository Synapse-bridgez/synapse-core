//! Domain-level mapping for the Phase 1 → Phase 2 fiat backfill (#1475).
//!
//! Translates a [`BackfillSourceRow`] (a completed Phase 1 transaction) into
//! the [`SwapQuote`] and [`SwapOrder`] rows that represent it in the Phase 2
//! swap domain.  This module contains only the mapping logic; I/O lives in
//! the runner (`scripts/` or `xtask`).
//!
//! # Idempotency
//! The idempotency key `"swap:{transaction_id}"` is the same key that
//! [`SwapHandoff::from_transaction`] uses for live traffic.  The database
//! `ON CONFLICT DO NOTHING` in `swap_backfill_state` is the first guard; any
//! `INSERT` into `swap_quotes` / `swap_orders` that arrives after a live
//! hand-off or a previous backfill pass will find the same conflict key and
//! do nothing.

use crate::db::backfill_queries::BackfillSourceRow;
use crate::db::models::{SwapOrder, SwapQuote};
// OracleQuote is re-exported here so callers that extend the backfill runner
// with live pricing (e.g. attaching a price at the time of the backfill pass)
// can import both the mapping helpers and the oracle quote type from the same
// module path without an extra `use crate::swap::oracle` import.
#[allow(unused_imports)]
use crate::swap::oracle::OracleQuote;
use crate::validation::schemas::validate_amount;
use chrono::{Duration, Utc};
use sqlx::types::BigDecimal;
use uuid::Uuid;

/// A unit-rate quote synthesised for a historical fiat deposit.  The rate is
/// set to 1:1 because Phase 1 transactions did not have a swap rate — the
/// backfill records them as already-executed fills at par.
const BACKFILL_SYNTHETIC_RATE: &str = "1.0";

/// Fee amount recorded for backfilled orders — zero because the Phase 1 path
/// did not have a swap fee.
const BACKFILL_FEE_AMOUNT: &str = "0.0";

/// How long the synthetic quote is considered "valid" when written.
/// Backfilled quotes are already expired by design (the swap already happened);
/// this TTL is just the DB value that makes the schema constraint pass.
const BACKFILL_QUOTE_TTL_SECS: i64 = 60;

/// Destination asset used for backfilled orders that have no explicit target.
/// Phase 1 transactions were fiat → Stellar, so XLM is a reasonable canonical
/// destination; operators can override this via the `--dest-asset` CLI flag.
pub const DEFAULT_DEST_ASSET: &str = "XLM";

/// Typed error returned when a caller-supplied backfill amount is invalid
/// (fails to parse as a decimal or is not strictly positive).  Distinct from
/// database errors so callers can tell bad input apart from a failed write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackfillAmountError {
    /// The amount string could not be parsed as a decimal.
    Unparseable(String),
    /// The amount parsed but was zero or negative.
    NonPositive(String),
}

impl std::fmt::Display for BackfillAmountError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BackfillAmountError::Unparseable(raw) => {
                write!(f, "backfill amount is not a valid decimal: {raw}")
            }
            BackfillAmountError::NonPositive(raw) => {
                write!(f, "backfill amount must be positive: {raw}")
            }
        }
    }
}

impl std::error::Error for BackfillAmountError {}

/// Validate a caller-supplied decimal amount string, rejecting anything that
/// fails to parse or parses to `<= 0`.  Returns the parsed [`BigDecimal`] on
/// success so callers can reuse it without re-parsing.
pub fn validate_backfill_amount(raw: &str) -> Result<BigDecimal, BackfillAmountError> {
    let parsed = raw
        .parse::<BigDecimal>()
        .map_err(|_| BackfillAmountError::Unparseable(raw.to_owned()))?;
    if parsed <= BigDecimal::from(0) {
        return Err(BackfillAmountError::NonPositive(raw.to_owned()));
    }
    Ok(parsed)
}

/// All data produced from a single Phase 1 transaction.
#[derive(Debug)]
pub struct BackfillRecord {
    pub quote: SwapQuote,
    pub order: SwapOrder,
}

/// Outcome of mapping one source row during a backfill batch.
#[derive(Debug)]
pub enum BackfillOutcome {
    /// The row was mapped into a quote + order pair.
    Created(BackfillRecord),
    /// The row has no usable fiat amount and was skipped (issue #1623).
    SkippedNullAmount,
    /// The row's amount failed validation (zero or negative, issue #1811).
    /// Carries the record identifier so the runner can report it.
    RejectedInvalidAmount { record_id: Uuid, reason: String },
}

/// Tally of a backfill batch: how many rows were created, how many were
/// skipped because their fiat amount was null, and how many were rejected
/// because their amount was zero or negative.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct BackfillBatchSummary {
    pub created: usize,
    pub skipped_null_amount: usize,
    pub rejected_invalid_amount: usize,
}

impl BackfillBatchSummary {
    /// Total number of source rows considered by the batch.
    pub fn total(&self) -> usize {
        self.created + self.skipped_null_amount + self.rejected_invalid_amount
    }
}

/// Map a batch of source rows, skipping (and counting) rows whose fiat amount
/// is null or invalid instead of aborting the whole batch.
///
/// A null amount cannot be represented as a `BigDecimal`, so such rows are
/// reported as [`BackfillOutcome::SkippedNullAmount`] and never reach the
/// quote/order mapping.  Rows with a zero or negative amount are rejected via
/// the shared live-swap amount constraint and reported as
/// [`BackfillOutcome::RejectedInvalidAmount`] with their record identifier;
/// each rejected identifier is logged.  The returned summary lets the runner
/// report the counts at the end of the run.
pub fn map_batch(
    rows: &[BackfillSourceRow],
    dest_asset: &str,
) -> (Vec<BackfillRecord>, BackfillBatchSummary) {
    let mut records = Vec::with_capacity(rows.len());
    let mut summary = BackfillBatchSummary::default();

    for row in rows {
        match map_row(row, dest_asset) {
            BackfillOutcome::Created(record) => {
                summary.created += 1;
                records.push(record);
            }
            BackfillOutcome::SkippedNullAmount => {
                summary.skipped_null_amount += 1;
            }
            BackfillOutcome::RejectedInvalidAmount { record_id, reason } => {
                summary.rejected_invalid_amount += 1;
                tracing::warn!(
                    record_id = %record_id,
                    reason = %reason,
                    "rejecting backfill record with invalid amount"
                );
            }
        }
    }

    (records, summary)
}

/// Map a single source row, returning [`BackfillOutcome::SkippedNullAmount`]
/// when the row's fiat amount is null, or
/// [`BackfillOutcome::RejectedInvalidAmount`] when the amount is zero or
/// negative.
pub fn map_row(row: &BackfillSourceRow, dest_asset: &str) -> BackfillOutcome {
    let Some(amount) = row.amount.as_ref() else {
        return BackfillOutcome::SkippedNullAmount;
    };

    if let Err(reason) = validate_amount(amount) {
        return BackfillOutcome::RejectedInvalidAmount {
            record_id: row.id,
            reason,
        };
    }

    BackfillOutcome::Created(map_transaction_to_backfill_record(row, dest_asset))
}

/// Map a completed Phase 1 transaction into a synthetic quote + order pair.
///
/// Both rows share the same `created_at` as the source transaction so
/// partition routing lands them in the correct monthly partition.  The
/// idempotency key on the order is `"swap:{transaction_id}"` — identical to
/// the live hand-off path.
pub fn map_transaction_to_backfill_record(
    row: &BackfillSourceRow,
    dest_asset: &str,
) -> BackfillRecord {
    let now = row.created_at; // anchor to the source row's timestamp
    let amount = row
        .amount
        .clone()
        .expect("map_transaction_to_backfill_record requires a non-null amount; use map_row");
    let rate = BACKFILL_SYNTHETIC_RATE
        .parse::<BigDecimal>()
        .expect("BACKFILL_SYNTHETIC_RATE is a valid decimal");
    let fee = BACKFILL_FEE_AMOUNT
        .parse::<BigDecimal>()
        .expect("BACKFILL_FEE_AMOUNT is a valid decimal");

    // Synthetic destination amount = source amount * rate = source amount (1:1)
    let dest_amount = amount.clone();

    let quote = SwapQuote {
        id: Uuid::new_v4(),
        tenant_id: None,
        stellar_account: row.stellar_account.clone(),
        source_asset: row.asset_code.clone(),
        destination_asset: dest_asset.to_owned(),
        source_amount: amount.clone(),
        destination_amount: dest_amount.clone(),
        rate: rate.clone(),
        fee_amount: fee.clone(),
        expires_at: now + Duration::seconds(BACKFILL_QUOTE_TTL_SECS),
        created_at: now,
        metadata: build_quote_metadata(row),
    };

    let order = SwapOrder {
        id: Uuid::new_v4(),
        tenant_id: None,
        stellar_account: row.stellar_account.clone(),
        quote_id: quote.id,
        quote_created_at: quote.created_at,
        source_asset: row.asset_code.clone(),
        destination_asset: dest_asset.to_owned(),
        source_amount: row.amount.clone(),
        // Backfilled orders are fully filled: filled_amount == source_amount
        filled_amount: row.amount.clone(),
        // "filled" is the terminal success status in the Phase 2 domain
        status: "filled".to_string(),
        created_at: now,
        updated_at: row.updated_at,
        metadata: build_order_metadata(row),
    };

    BackfillRecord { quote, order }
}

fn build_quote_metadata(row: &BackfillSourceRow) -> Option<serde_json::Value> {
    Some(serde_json::json!({
        "backfill": true,
        "source": "phase1_fiat_transaction",
        "transaction_id": row.id.to_string(),
        "anchor_transaction_id": row.anchor_transa

/* … truncated 5494 chars — edit only what you need near the top … */
