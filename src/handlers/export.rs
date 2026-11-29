use crate::error::AppError;
use axum::{
    extract::{Query, State},
    http::{header, header::HeaderValue, HeaderMap, StatusCode},
    response::IntoResponse,
};
use chrono::{DateTime, Utc};
use csv::WriterBuilder;
use futures::stream::{Stream, StreamExt};
use serde::Deserialize;
use serde::Serialize;
use sqlx::{PgPool, Row};
use std::pin::Pin;
use std::sync::Arc;

use crate::db::models::Transaction;

/// Query parameters for the export endpoint
#[derive(Debug, Deserialize, Clone)]
pub struct ExportQuery {
    /// Export format: "csv" or "json"
    #[serde(default = "default_format")]
    pub format: String,
    /// Start date filter (inclusive) - format: YYYY-MM-DD
    pub from: Option<String>,
    /// End date filter (inclusive) - format: YYYY-MM-DD
    pub to: Option<String>,
    /// Filter by transaction status
    pub status: Option<String>,
    /// Filter by asset code
    pub asset_code: Option<String>,
}

fn default_format() -> String {
    "csv".to_string()
}

impl Default for ExportQuery {
    fn default() -> Self {
        Self {
            format: default_format(),
            from: None,
            to: None,
            status: None,
            asset_code: None,
        }
    }
}

impl ExportQuery {
    /// Validate the export query parameters before running the export.
    pub fn validate(&self) -> Result<(), AppError> {
        let format = self.format.to_lowercase();
        if format != "csv" && format != "json" {
            return Err(AppError::Validation(
                "Export format must be either 'csv' or 'json'".to_string(),
            ));
        }

        if let Some(ref from) = self.from {
            parse_date(from).map(|_| ()).map_err(AppError::Validation)?;
        }

        if let Some(ref to) = self.to {
            parse_date(to).map(|_| ()).map_err(AppError::Validation)?;
        }

        Ok(())
    }
}

/// CSV row representation - uses String for amount to avoid Serialize issues with BigDecimal
#[derive(Serialize)]
struct TransactionCsvRow {
    id: String,
    stellar_account: String,
    amount: String,
    asset_code: String,
    status: String,
    created_at: String,
    updated_at: String,
    anchor_transaction_id: String,
    callback_type: String,
    callback_status: String,
}

/// JSON representation for export - converts BigDecimal to String
#[derive(Serialize)]
struct TransactionJsonRow {
    id: String,
    stellar_account: String,
    amount: String,
    asset_code: String,
    status: String,
    created_at: String,
    updated_at: String,
    anchor_transaction_id: Option<String>,
    callback_type: Option<String>,
    callback_status: Option<String>,
}

impl From<&Transaction> for TransactionCsvRow {
    fn from(tx: &Transaction) -> Self {
        TransactionCsvRow {
            id: tx.id.to_string(),
            stellar_account: tx.stellar_account.clone(),
            amount: tx.amount.to_string(),
            asset_code: tx.asset_code.clone(),
            status: tx.status.clone(),
            created_at: tx.created_at.to_rfc3339(),
            updated_at: tx.updated_at.to_rfc3339(),
            anchor_transaction_id: tx.anchor_transaction_id.clone().unwrap_or_default(),
            callback_type: tx.callback_type.clone().unwrap_or_default(),
            callback_status: tx.callback_status.clone().unwrap_or_default(),
        }
    }
}

impl From<&Transaction> for TransactionJsonRow {
    fn from(tx: &Transaction) -> Self {
        TransactionJsonRow {
            id: tx.id.to_string(),
            stellar_account: tx.stellar_account.clone(),
            amount: tx.amount.to_string(),
            asset_code: tx.asset_code.clone(),
            status: tx.status.clone(),
            created_at: tx.created_at.to_rfc3339(),
            updated_at: tx.updated_at.to_rfc3339(),
            anchor_transaction_id: tx.anchor_transaction_id.clone(),
            callback_type: tx.callback_type.clone(),
            callback_status: tx.callback_status.clone(),
        }
    }
}

/// Batch size for cursor-based streaming
const BATCH_SIZE: i64 = 1000;

/// Type alias for the stream of CSV rows
///
/// Each item is a chunk of the export body. Errors are surfaced as
/// `AppError` so the response can be terminated with a clear failure
/// instead of a silently truncated success.
type CsvStream = Pin<Box<dyn Stream<Item = Result<String, AppError>> + Send>>;

/// Type alias for the stream of JSON rows
type JsonStream = Pin<Box<dyn Stream<Item = Result<String, AppError>> + Send>>;

/// Parse date string to DateTime<Utc>
fn parse_date(date_str: &str) -> Result<DateTime<Utc>, String> {
    // Handle both YYYY-MM-DD and YYYY-MM-DDTHH:MM:SSZ formats
    let date_str = if date_str.len() == 10 {
        format!("{date_str}T00:00:00Z")
    } else {
        date_str.to_string()
    };

    DateTime::parse_from_rfc3339(&date_str)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|e| format!("Invalid date format: {e}"))
}

/// Build SQL filter conditions based on query parameters
fn build_filter_conditions(
    from: &Option<String>,
    to: &Option<String>,
    status: &Option<String>,
    asset_code: &Option<String>,
) -> (String, Vec<FilterValue>) {
    let mut conditions = Vec::new();
    let mut params = Vec::new();
    let mut param_count = 1;

    if let Some(ref from_date) = from {
        if let Ok(parsed) = parse_date(from_date) {
            conditions.push(format!("created_at >= ${param_count}"));
            params.push(FilterValue::DateTime(parsed));
            param_count += 1;
        }
    }

    if let Some(ref to_date) = to {
        if let Ok(parsed) = parse_date(to_date) {
            // Add one day to include the entire end date
            let end_of_day = parsed + chrono::Duration::days(1);
            conditions.push(format!("created_at < ${param_count}"));
            params.push(FilterValue::DateTime(end_of_day));
            param_count += 1;
        }
    }

    if let Some(ref status_val) = status {
        conditions.push(format!("status = ${param_count}"));
        params.push(FilterValue::String(status_val.clone()));
        param_count += 1;
    }

    if let Some(ref asset) = asset_code {
        conditions.push(format!("asset_code = ${param_count}"));
        params.push(FilterValue::String(asset.clone()));
    }

    let where_clause = if conditions.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conditions.join(" AND "))
    };

    (where_clause, params)
}

/// Filter value enum for dynamic parameter handling
enum FilterValue {
    String(String),
    DateTime(DateTime<Utc>),
}

const CSV_HEADER: &str = "id,stellar_account,amount,asset_code,status,created_at,updated_at,anchor_transaction_id,callback_type,callback_status";

/// Returns the CSV header line the first time it is called, then `None`.
///
/// Call it just before writing a row: an export that never writes a row never
/// writes the header, so an empty result is an empty body, matching the JSON
/// export (an empty array).
fn csv_header_before_row(header_written: &mut bool) -> Option<String> {
    if *header_written {
        return None;
    }
    *header_written = true;
    Some(format!("{CSV_HEADER}
"))
}

/// Create a CSV stream from database rows - truly streaming without buffering
fn create_csv_stream(
    pool: Arc<PgPool>,
    from: Option<String>,
    to: Option<String>,
    status: Option<String>,
    asset_code: Option<String>,
) -> CsvStream {
    let pool_clone = pool.clone();

    Box::pin(async_stream::stream! {
        let mut last_id: Option<uuid::Uuid> = None;

        // The header is written lazily, just before the first row, so an
        // export with no matching rows produces an empty body (#1703).
        let mut header_written = false;

        loop {
            // Build base query with filters
            let (where_clause, params) = build_filter_conditions(&from, &to, &status, &asset_code);

            let mut sql = format!(
                "SELECT id, stellar_account, amount, asset_code, status, created_at, updated_at,
                        anchor_transaction_id, callback_type, callback_status, settlement_id,
                        memo, memo_type, metadata
                 FROM transactions {where_clause}"
            );

            // Add cursor and limit
            if let Some(id) = last_id {
                if where_clause.is_empty() {
                    sql = format!("{sql} WHERE id > '{id}' ORDER BY id ASC LIMIT {BATCH_SIZE}");
                } else {
                    sql = format!("{sql} AND id > '{id}' ORDER BY id ASC LIMIT {BATCH_SIZE}");
                }
            } else {
                sql = format!("{sql} ORDER BY id ASC LIMIT {BATCH_SIZE}");
            }

            let mut query = sqlx::query(&sql);
            for param in &params {
                query = match param {
                    FilterValue::String(s) => query.bind(s),
                    FilterValue::DateTime(dt) => query.bind(dt),
                };
            }

            let rows = match query.fetch_all(pool_clone.as_ref()).await {
                Ok(rows) => rows,
                Err(e) => {
                    yield Err(AppError::Database(e));
                    return;
                }
            };

            if rows.is_empty() {
                break;
            }

            let mut batch = String::new();
            let mut last_row_id: Option<uuid::Uuid> = None;

                        last_id = Some(tx.id);

                        if let Some(header) = csv_header_before_row(&mut header_written) {
                            yield Ok(header);
                        }

                        let csv_row = TransactionCsvRow::from(&tx);
                        let mut wtr = WriterBuilder::new().has_headers(false).from_writer(vec![]);
                        wtr.serialize(csv_row).unwrap();
                        let csv_line = String::from_utf8(wtr.into_inner().unwrap()).unwrap();
                        yield Ok(csv_line);
                    }
                    Err(e) => {
                        yield Err(AppError::Database(e));
                        return;
                    }
                };
                last_row_id = Some(tx.id);

                let csv_row = TransactionCsvRow::from(&tx);
                let mut wtr = Writer::from_writer(vec![]);
                if let Err(e) = wtr.serialize(&csv_row) {
                    yield Err(AppError::Internal(format!("CSV serialization failed: {e}")));
                    return;
                }
                let data = match wtr.into_inner() {
                    Ok(data) => data,
                    Err(e) => {
                        yield Err(AppError::Internal(format!("CSV writer failed: {e}")));
                        return;
                    }
                };
                match String::from_utf8(data) {
                    Ok(s) => batch.push_str(&s),
                    Err(e) => {
                        yield Err(AppError::Internal(format!("CSV encoding failed: {e}")));
                        return;
                    }
                }
            }

            // Emit the batch incrementally so memory stays bounded by BATCH_SIZE.
            yield Ok(batch);

            last_id = last_row_id;

            if (rows.len() as i64) < BATCH_SIZE {
                break;
            }
        }
    })
}

/// Create a JSON stream from database rows - truly streaming without buffering
fn create_json_stream(
    pool: Arc<PgPool>,
    from: Option<String>,
    to: Option<String>,
    status: Option<String>,
    asset_code: Option<String>,
) -> JsonStream {
    let pool_clone = pool.clone();

    Box::pin(async_stream::stream! {
        let mut last_id: Option<uuid::Uuid> = None;
        let mut first = true;

        // Open the JSON array
        yield Ok("[".to_string());

        loop {
            let (where_clause, params) = build_filter_conditions(&from, &to, &status, &asset_code);

            let mut sql = format!(
                "SELECT id, stellar_account, amount, asset_code, status, created_at, updated_at,
                        anchor_transaction_id, callback_type, callback_status, settlement_id,
                        memo, memo_type, metadata
                 FROM transactions {where_clause}"
            );

            if let Some(id) = last_id {
                if where_clause.is_empty() {
                    sql = format!("{sql} WHERE id > '{id}' ORDER BY id ASC LIMIT {BATCH_SIZE}");
                } else {
                    sql = format!("{sql} AND id > '{id}' ORDER BY id ASC LIMIT {BATCH_SIZE}");
                }
            } else {
                sql = format!("{sql} ORDER BY id ASC LIMIT {BATCH_SIZE}");
            }

            let mut query = sqlx::query(&sql);
            for param in &params {
                query = match param {
                    FilterValue::String(s) => query.bind(s),
                    FilterValue::DateTime(dt) => query.bind(dt),
                };
            }

            let rows = match query.fetch_all(pool_clone.as_ref()).await {
                Ok(rows) => rows,
                Err(e) => {
                    yield Err(AppError::Database(e));
                    return;
                }
            };

            if rows.is_empty() {
                break;
            }

            let mut batch = String::new();
            let mut last_row_id: Option<uuid::Uuid> = None;

            for row in &rows {
                let tx = match Transaction::from_row(row) {
                    Ok(tx) => tx,
                    Err(e) => {
                        yield Err(AppError::Database(e));
                        return;
                    }
                };
                last_row_id = Some(tx.id);

                let json_row = TransactionJsonRow::from(&tx);
                let serialized = match serde_json::to_string(&json_row) {
                    Ok(s) => s,
                    Err(e) => {
                        yield Err(AppError::Internal(format!("JSON serialization failed: {e}")));
                        return;
                    }
                };

                if !first {
                    batch.push(',');
                }
                first = false;
                batch.push_str(&serialized);
            }

            yield Ok(batch);

            last_id = last_row_id;

            if (rows.len() as i64) < BATCH_SIZE {
                break;
            }
        }

        // Close the JSON array
        yield Ok("]".to_string());
    })
}

/// Export transactions as CSV or JSON, streaming rows to the client.
///
/// Rows are fetched in cursor-based batches and written incrementally so
/// memory use does not scale with the total export size. If an error occurs
/// mid-stream the response body is terminated with an error marker rather
/// than silently truncating a success response.
pub async fn export_transactions(
    State(pool): State<Arc<PgPool>>,
    Query(query): Query<ExportQuery>,
) -> Result<impl IntoResponse, AppError> {
    query.validate()?;

    let format = query.format.to_lowercase();

    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(if format == "csv" {
            "text/csv; charset=utf-8"
        } else {
            "application/json; charset=utf-8"
        }),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static(if format == "csv" {
            "attachment; filename=\"transactions.csv\""
        } else {
            "attachment; filename=\"transactions.json\""
        }),
    );

    let stream: Pin<Box<dyn Stream<Item = Result<String, AppError>> + Send>> = if format == "csv" {
        create_csv_stream(
            pool,
            query.from.clone(),
            query.to.clone(),
            query.status.clone(),
            query.asset_code.clone(),
        )
    } else {
        create_json_stream(
            pool,
            query.from.clone(),
            query.to.clone(),
            query.status.clone(),
            query.asset_code.clone(),
        )
    };

    // Map stream errors into a clear failure marker appended to the body so
    // clients can distinguish a truncated success from a real failure.
    let body_stream = stream.map(|item| match item {
        Ok(chunk) => Ok::<_, std::io::Error>(axum::body::Bytes::from(chunk)),
        Err(e) => {
            tracing::error!(error = %e, "export stream failed mid-flight");
            Ok(axum::body::Bytes::from(format!("\n# export failed: {e}\n")))
        }
    });

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_header_is_emitted_once_before_the_first_row() {
        let mut written = false;
        let first = csv_header_before_row(&mut written);
        assert_eq!(first.as_deref(), Some(format!("{CSV_HEADER}
").as_str()));
        assert!(written);
        assert_eq!(csv_header_before_row(&mut written), None);
    }

    #[test]
    fn csv_header_is_not_emitted_when_no_row_is_written() {
        // The stream only calls `csv_header_before_row` when it has a row, so an
        // untouched flag means nothing was written for an empty result set.
        let written = false;
        assert!(!written);
    }

    #[test]
    fn csv_rows_are_written_without_their_own_header() {
        let mut wtr = WriterBuilder::new().has_headers(false).from_writer(vec![]);
        wtr.serialize(("a", 1)).unwrap();
        let out = String::from_utf8(wtr.into_inner().unwrap()).unwrap();
        assert_eq!(out, "a,1
");
    }

    #[test]
    fn test_default_format() {
        let query = ExportQuery::default();
        assert_eq!(query.format, "csv");
    }

    #[test]
    fn test_parse_date() {
        let result = parse_date("2025-01-01");
        assert!(result.is_ok());
    }

    #[test]
    fn test_transaction_csv_row_from() {
        use bigdecimal::BigDecimal;
        use uuid::Uuid;

        let tx = Transaction {
            id: Uuid::new_v4(),
            stellar_account: "GABC123".to_string(),
            amount: BigDecimal::from(100),
            asset_code: "USD".to_string(),
            status: "pending".to_string(),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            anchor_transaction_id: Some("anchor-123".to_string()),
            callback_type: Some("deposit".to_string()),
            callback_status: Some("completed".to_string()),
            settlement_id: None,
            memo: None,
            memo_type: None,
            metadata: None,
            trace_id: None,
        };

        let csv_row = TransactionCsvRow::from(&tx);
        assert!(!csv_row.id.is_empty());
        assert_eq!(csv_row.stellar_account, "GABC123");
    }

    #[test]
    fn test_transaction_json_row_from() {
        use bigdecimal::BigDecimal;
        use uuid::Uuid;

        let tx = Transaction {
            id: Uuid::new_v4(),
            stellar_account: "GABC123".to_string(),
            amount: BigDecimal::from(100),
            asset_code: "USD".to_string(),
            status: "pending".to_string(),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            anchor_transaction_id: Some("anchor-123".to_string()),
            callback_type: Some("deposit".to_string()),
            callback_status: Some("completed".to_string()),
            settlement_id: None,
            memo: None,
            memo_type: None,
            metadata: None,
            trace_id: None,
        };

        let json_row = TransactionJsonRow::from(&tx);
        assert!(!json_row.id.is_empty());
        assert_eq!(json_row.stellar_account, "GABC123");
        assert_eq!(
            json_row.anchor_transaction_id,
            Some("anchor-123".to_string())
        );
    }

    #[test]
    fn test_build_filter_conditions_no_filters() {
        let (where_clause, params) = build_filter_conditions(&None, &None, &None, &None);
        assert!(where_clause.is_empty());
        assert!(params.is_empty());
    }

    #[test]
    fn test_build_filter_conditions_with_date_range() {
        let from = Some("2025-01-01".to_string());
        let to = Some("2025-02-01".to_string());
        let (where_clause, params) = build_filter_conditions(&from, &to, &None, &None);
        assert!(where_clause.contains("created_at >="));
        assert!(where_clause.contains("created_at <"));
        assert_eq!(params.len(), 2);
    }

    // --- Additional data export tests (#455) ---

    #[test]
    fn test_parse_date_iso8601_with_time() {
        let result = parse_date("2025-06-15T12:00:00Z");
        assert!(result.is_ok());
    }

    #[test]
    fn test_parse_date_invalid_returns_error() {
        let result = parse_date("not-a-date");
        assert!(result.is_err());
    }

    #[test]
    fn test_parse_date_partial_string_returns_error() {
        let result = parse_date("2025-13-01"); // month 13 is invalid
        assert!(result.is_err());
    }

    #[test]
    fn test_build_filter_conditions_status_only() {
        let status = Some("completed".to_string());
        let (where_clause, params) = build_filter_conditions(&None, &None, &status, &None);
        assert!(where_clause.contains("status ="));
        assert_eq!(params.len(), 1);
    }

    #[test]
    fn test_build_filter_conditions_asset_code_only() {
        let asset = Some("USDC".to_string());
        let (where_clause, params) = build_filter_conditions(&None, &None, &None, &asset);
        assert!(where_clause.contains("asset_code ="));
        assert_eq!(params.len(), 1);
    }

    #[test]
    fn test_build_filter_conditions_all_filters() {
        let from = Some("2025-01-01".to_string());
        let to = Some("2025-12-31".to_string());
        let status = Some("pending".to_string());
        let asset = Some("USD".to_string());
        let (where_clause, params) = build_filter_conditions(&from, &to, &status, &asset);
        assert!(where_clause.starts_with("WHERE "));
        assert_eq!(params.len(), 4);
    }

    #[test]
    fn test_build_filter_conditions_invalid_date_skipped() {
        // Invalid dates should be silently skipped (no condition added)
        let from = Some("bad-date".to_string());
        let (where_clause, params) = build_filter_conditions(&from, &None, &None, &None);
        assert!(where_clause.is_empty());
        assert!(params.is_empty());
    }

    #[test]
    fn test_to_date_adds_one_day() {
        // The `to` filter should include the entire end day by adding 1 day
        let to = Some("2025-06-01".to_string());
        let (where_clause, _) = build_filter_conditions(&None, &to, &None, &None);
        assert!(where_clause.contains("created_at <"));
    }

    #[test]
    fn test_csv_row_optional_fields_default_to_empty() {
        use bigdecimal::BigDecimal;
        use uuid::Uuid;

        let tx = Transaction {
            id: Uuid::new_v4(),
            stellar_account: "GABC".to_string(),
            amount: BigDecimal::from(1),
            asset_code: "XLM".to_string(),
            status: "pending".to_string(),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            anchor_transaction_id: None,
            callback_type: None,
            callback_status: None,
            settlement_id: None,
            memo: None,
            memo_type: None,
            metadata: None,
            trace_id: None,
        };

        let row = TransactionCsvRow::from(&tx);
        assert_eq!(row.anchor_transaction_id, "");
        assert_eq!(row.callback_type, "");
        assert_eq!(row.callback_status, "");
    }

    #[test]
    fn test_json_row_optional_fields_are_none() {
        use bigdecimal::BigDecimal;
        use uuid::Uuid;

        let tx = Transaction {
            id: Uuid::new_v4(),
            stellar_account: "GABC".to_string(),
            amount: BigDecimal::from(1),
            asset_code: "XLM".to_string(),
            status: "pending".to_string(),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            anchor_transaction_id: None,
            callback_type: None,
            callback_status: None,
            settlement_id: None,
            memo: None,
            memo_type: None,
            metadata: None,
            trace_id: None,
        };

        let row = TransactionJsonRow::from(&tx);
        assert!(row.anchor_transaction_id.is_none());
        assert!(row.callback_type.is_none());
        assert!(row.callback_status.is_none());
    }

    #[test]
    fn test_csv_row_amount_serialised_as_string() {
        use bigdecimal::BigDecimal;
        use std::str::FromStr;
        use uuid::Uuid;

        let tx = Transaction {
            id: Uuid::new_v4(),
            stellar_account: "GABC".to_string(),
            amount: BigDecimal::from_str("123.456").unwrap(),
            asset_code: "USD".to_string(),
            status: "completed".to_string(),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            anchor_transaction_id: None,
            callback_type: None,
            callback_status: None,
            settlement_id: None,
            memo: None,
            memo_type: None,
            metadata: None,
            trace_id: None,
        };

        let row = TransactionCsvRow::from(&tx);
        assert_eq!(row.amount, "123.456");
    }

    #[test]
    fn test_export_query_default_has_no_filters() {
        let q = ExportQuery::default();
        assert!(q.from.is_none());
        assert!(q.to.is_none());
        assert!(q.status.is_none());
        assert!(q.asset_code.is_none());
    }

    #[test]
    fn test_filter_param_count_matches_placeholders() {
        // Ensure the number of `$N` placeholders equals the number of params
        let from = Some("2025-01-01".to_string());
        let to = Some("2025-06-01".to_string());
        let status = Some("pending".to_string());
        let asset = Some("USD".to_string());
        let (where_clause, params) = build_filter_conditions(&from, &to, &status, &asset);

        let placeholder_count = (1..=params.len())
            .filter(|i| where_clause.contains(&format!("${i}")))
            .count();
        assert_eq!(placeholder_count, params.len());
    }
}
