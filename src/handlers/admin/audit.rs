use crate::db::queries::{search_audit_logs, AuditLogRow, AuditSearchParams};
use crate::error::AppError;
use crate::utils::cursor::{decode_cursor, encode_cursor};
use crate::ApiState;
use axum::{
    extract::{Query, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Query params
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct AuditSearchQuery {
    pub actor: Option<String>,
    pub action: Option<String>,
    /// Inclusive lower bound on the audit timestamp (RFC 3339).
    pub from: Option<String>,
    /// Inclusive upper bound on the audit timestamp (RFC 3339).
    pub to: Option<String>,
    pub from_date: Option<DateTime<Utc>>,
    pub to_date: Option<DateTime<Utc>>,
    pub entity_type: Option<String>,
    /// Opaque cursor returned by a previous response.
    pub cursor: Option<String>,
    #[serde(default = "default_limit")]
    pub limit: i64,
    /// When `true` the endpoint streams a CSV file instead of JSON.
    #[serde(default)]
    pub export: bool,
}

/// Default page size when the client does not supply `limit`.
const DEFAULT_PAGE_SIZE: i64 = 50;

/// Hard upper bound on the page size; larger requests are clamped.
const MAX_PAGE_SIZE: i64 = 200;

fn default_limit() -> i64 {
    DEFAULT_PAGE_SIZE
}

/// Clamp a requested page size into the documented `[1, MAX_PAGE_SIZE]` range.
fn clamp_page_size(limit: i64) -> i64 {
    limit.clamp(1, MAX_PAGE_SIZE)
}

/// Parse an optional RFC 3339 timestamp, returning a 400 on malformed input.
fn parse_timestamp(field: &str, value: Option<&str>) -> Result<Option<DateTime<Utc>>, AppError> {
    match value {
        None => Ok(None),
        Some(raw) => DateTime::parse_from_rfc3339(raw)
            .map(|dt| Some(dt.with_timezone(&Utc)))
            .map_err(|_| {
                AppError::BadRequest(format!(
                    "invalid `{field}` timestamp: expected RFC 3339, got `{raw}`"
                ))
            }),
    }
}

// ---------------------------------------------------------------------------
// Response types
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct AuditSearchResponse {
    pub total: i64,
    pub data: Vec<AuditLogEntry>,
    /// Opaque cursor to pass as `?cursor=` for the next page.
    /// `null` when there are no more results.
    pub next_cursor: Option<String>,
}

/// A single audit log entry as returned by the API.
///
/// `timestamp` is always an ISO 8601 / RFC 3339 string with an explicit UTC
/// offset (e.g. `2026-04-26T12:00:00+00:00`), never a naive local time.
#[derive(Debug, Serialize)]
pub struct AuditLogEntry {
    pub id: Uuid,
    pub entity_id: Uuid,
    pub entity_type: String,
    pub action: String,
    pub old_val: Option<serde_json::Value>,
    pub new_val: Option<serde_json::Value>,
    pub actor: String,
    pub timestamp: String,
}

impl From<AuditLogRow> for AuditLogEntry {
    fn from(row: AuditLogRow) -> Self {
        let timestamp: DateTime<Utc> = row.timestamp;
        Self {
            id: row.id,
            entity_id: row.entity_id,
            entity_type: row.entity_type,
            action: row.action,
            old_val: row.old_val,
            new_val: row.new_val,
            actor: row.actor,
            timestamp: timestamp.to_rfc3339(),
        }
    }
}

// ---------------------------------------------------------------------------
// CSV serialisation
// ---------------------------------------------------------------------------

fn rows_to_csv(rows: &[AuditLogRow]) -> Result<String, csv::Error> {
    let mut wtr = csv::Writer::from_writer(vec![]);
    wtr.write_record([
        "id",
        "entity_id",
        "entity_type",
        "action",
        "old_val",
        "new_val",
        "actor",
        "timestamp",
    ])?;
    for row in rows {
        wtr.write_record([
            row.id.to_string(),
            row.entity_id.to_string(),
            row.entity_type.clone(),
            row.action.clone(),
            row.old_val
                .as_ref()
                .map(|v| v.to_string())
                .unwrap_or_default(),
            row.new_val
                .as_ref()
                .map(|v| v.to_string())
                .unwrap_or_default(),
            row.actor.clone(),
            row.timestamp.to_rfc3339(),
        ])?;
    }
    wtr.flush()?;
    let inner = wtr
        .into_inner()
        .map_err(|e| csv::Error::from(std::io::Error::other(e.to_string())))?;
    Ok(String::from_utf8_lossy(&inner).into_owned())
}

// ---------------------------------------------------------------------------
// Handler
// ---------------------------------------------------------------------------

/// GET /admin/audit/search
///
/// Search audit logs across all entities with optional filters.
/// Supports cursor-based pagination and CSV export via `?export=true`.
///
/// Admin authentication required (Bearer token).
pub async fn search_audit_logs_handler(
    State(state): State<ApiState>,
    Query(q): Query<AuditSearchQuery>,
) -> Result<Response, AppError> {
    crate::metrics::admin_audit_search_requests_total().add(1, &[]);

    let limit = clamp_page_size(q.limit);

    // Honour the documented `from`/`to` filters. Malformed timestamps are a
    // client error (400) rather than silently ignored. The legacy
    // `from_date`/`to_date` params remain supported as a fallback.
    let from = match parse_timestamp("from", q.from.as_deref())? {
        Some(ts) => Some(ts),
        None => q.from_date,
    };
    let to = match parse_timestamp("to", q.to.as_deref())? {
        Some(ts) => Some(ts),
        None => q.to_date,
    };

    // `decode_cursor` returns `Option<(DateTime<Utc>, Uuid)>` (an invalid
    // cursor is simply treated as "no cursor").
    let cursor = q.cursor.as_deref().and_then(decode_cursor);

    let params = AuditSearchParams {
        actor: q.actor.as_deref(),
        action: q.action.as_deref(),
        from_date: from,
        to_date: to,
        entity_type: q.entity_type.as_deref(),
        limit,
        cursor,
    };

    // Pagination is pushed into SQL via `search_audit_logs`: the query applies
    // a `LIMIT` and an optional keyset cursor predicate on `(timestamp, id)`,
    // so only the requested page is fetched from the database — the full result
    // set is never materialised in memory and then sliced.
    let (total, rows) = search_audit_logs(&state.app_state.db, &params)
        .await
        .map_err(|e| AppError::DatabaseError(e.to_string()))?;

    // CSV export path
    if q.export {
        let csv_body = rows_to_csv(&rows).map_err(|e| AppError::Internal(e.to_string()))?;
        return Ok((
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "text/csv; charset=utf-8"),
                (
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"audit_logs.csv\"",
                ),
            ],
            csv_body,
        )
            .into_response());
    }

    // Build next cursor from the last row
    let next_cursor = if rows.len() == limit as usize {
        rows.last().map(|r| encode_cursor(r.timestamp, r.id))
    } else {
        None
    };

    Ok(Json(AuditSearchResponse {
        total,
        data: rows.into_iter().map(AuditLogEntry::from).collect(),
        next_cursor,
    })
    .into_response())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn test_cursor_roundtrip() {
        let ts = Utc.with_ymd_and_hms(2026, 4, 26, 12, 0, 0).unwrap();
        let id = Uuid::new_v4();
        let encoded = encode_cursor(ts, id);
        let (decoded_ts, decoded_id) = decode_cursor(&encoded).expect("decode should succeed");
        assert_eq!(decoded_id, id);
        // Nanosecond precision roundtrip
        assert_eq!(decoded_ts.timestamp_nanos_opt(), ts.timestamp_nanos_opt());
    }

    #[test]
    fn test_decode_cursor_invalid() {
        assert!(decode_cursor("not-valid-base64!!!").is_none());
        assert!(decode_cursor("").is_none());
    }

    #[test]
    fn test_rows_to_csv_empty() {
        let csv = rows_to_csv(&[]).expect("empty CSV should succeed");
        assert!(csv.contains("id,entity_id,entity_type"));
    }

    #[test]
    fn test_rows_to_csv_with_row() {
        let row = AuditLogRow {
            id: Uuid::nil(),
            entity_id: Uuid::nil(),
            entity_type: "transaction".into(),
            action: "status_update".into(),
            old_val: Some(serde_json::json!({"status": "pending"})),
            new_val: Some(serde_json::json!({"status": "completed"})),
            actor: "admin".into(),
            timestamp: Utc::now(),
        };
        let csv = rows_to_csv(&[row]).expect("CSV should succeed");
        assert!(csv.contains("status_update"));
        assert!(csv.contains("transaction"));
        assert!(csv.contains("admin"));
    }

    #[test]
    fn test_default_limit() {
        assert_eq!(default_limit(), 50);
    }

    #[test]
    fn test_page_size_is_clamped() {
        assert_eq!(clamp_page_size(0), 1);
        assert_eq!(clamp_page_size(-10), 1);
        assert_eq!(clamp_page_size(25), 25);
        assert_eq!(clamp_page_size(MAX_PAGE_SIZE), MAX_PAGE_SIZE);
        assert_eq!(clamp_page_size(MAX_PAGE_SIZE + 1), MAX_PAGE_SIZE);
        assert_eq!(clamp_page_size(10_000), MAX_PAGE_SIZE);
    }

    #[test]
    fn test_multi_page_walk_cursor_advances() {
        // Simulate a two-page walk over a descending list of rows.
        let rows: Vec<AuditLogRow> = (0..5)
            .map(|i| AuditLogRow {
                id: Uuid::from_u128(i as u128 + 1),
                entity_id: Uuid::nil(),
                entity_type: "transaction".into(),
                action: "status_update".into(),
                old_val: None,
                new_val: None,
                actor: "admin".into(),
                timestamp: Utc.with_ymd_and_hms(2026, 4, 26, 12, 0, i as u32).unwrap(),
            })
            .collect();

        let page_size = clamp_page_size(2) as usize;
        let first_page = &rows[..page_size];
        let next_cursor = first_page
            .last()
            .map(|r| encode_cursor(r.timestamp, r.id))
            .expect("first page should yield a cursor");

        let (cursor_ts, cursor_id) = decode_cursor(&next_cursor).expect("cursor decodes");
        assert_eq!(cursor_id, first_page.last().unwrap().id);
        assert_eq!(
            cursor_ts.timestamp_nanos_opt(),
            first_page.last().unwrap().timestamp.timestamp_nanos_opt()
        );

        // Second page starts strictly after the cursor position.
        let second_page: Vec<&AuditLogRow> = rows
            .iter()
            .filter(|r| (r.timestamp, r.id) < (cursor_ts, cursor_id))
            .take(page_size)
            .collect();
        assert_eq!(second_page.len(), page_size);
        assert_ne!(second_page[0].id, first_page[0].id);
    }

    #[test]
    fn test_entry_timestamp_is_rfc3339_utc() {
        let row = AuditLogRow {
            id: Uuid::nil(),
            entity_id: Uuid::nil(),
            entity_type: "transaction".into(),
            action: "status_update".into(),
            old_val: None,
            new_val: None,
            actor: "admin".into(),
            timestamp: Utc.with_ymd_and_hms(2026, 4, 26, 12, 0, 0).unwrap(),
        };
        let entry = AuditLogEntry::from(row);
        assert_eq!(entry.timestamp, "2026-04-26T12:00:00+00:00");
        assert!(entry.timestamp.contains('Z') || entry.timestamp.contains('+'));
        let json = serde_json::to_string(&entry).expect("serialise entry");
        assert!(json.contains("2026-04-26T12:00:00+00:00"));
    }
}
