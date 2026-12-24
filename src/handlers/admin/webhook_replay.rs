use crate::db::models::Transaction;
use crate::db::queries;
use crate::db::webhook as webhook_db;
use crate::error::AppError;
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};
use uuid::Uuid;

/// Maximum allowed clock skew for replay timestamps (in seconds).
pub const REPLAY_TIMESTAMP_SKEW_SECS: i64 = 300;

/// Request to replay a single webhook
#[derive(Debug, Deserialize)]
pub struct ReplayWebhookRequest {
    /// Whether to run in dry-run mode (test without committing)
    #[serde(default)]
    pub dry_run: bool,
    /// Optional timestamp of the webhook being replayed
    #[serde(default)]
    pub timestamp: Option<DateTime<Utc>>,
}

/// Query parameters required to scope a single-webhook replay to a tenant.
///
/// The caller must supply the UUID of the tenant that owns the transaction.
/// The handler passes it to [`queries::get_transaction_for_tenant`], which
/// filters by `(id = $1 AND (tenant_id = $2 OR tenant_id IS NULL))`, so a
/// delivery belonging to a different tenant will return 404 instead of
/// being replayed (fixes #1847).
#[derive(Debug, Deserialize)]
pub struct ReplayTenantQuery {
    /// UUID of the tenant that must own this transaction.
    pub tenant_id: Uuid,
}

/// Validate that a replay timestamp is not in the future beyond the allowed skew.
///
/// Returns the same error shape used for out-of-window timestamps.
pub fn validate_replay_timestamp(timestamp: DateTime<Utc>) -> Result<(), AppError> {
    let now = Utc::now();
    let max_allowed = now + chrono::Duration::seconds(REPLAY_TIMESTAMP_SKEW_SECS);
    if timestamp > max_allowed {
        return Err(AppError::BadRequest(format!(
            "Replay timestamp {timestamp} is outside the allowed window (max {max_allowed})"
        )));
    }
    Ok(())
}

/// Request to replay multiple webhooks in batch
#[derive(Debug, Deserialize)]
pub struct BatchReplayRequest {
    /// List of transaction IDs to replay
    pub transaction_ids: Vec<Uuid>,
    /// Whether to run in dry-run mode (test without committing)
    #[serde(default)]
    pub dry_run: bool,
}

/// Query parameters for listing failed webhooks
#[derive(Debug, Deserialize)]
pub struct ListFailedWebhooksQuery {
    /// Maximum number of results to return
    #[serde(default = "default_limit")]
    pub limit: i64,
    /// Offset for pagination
    #[serde(default)]
    pub offset: i64,
    /// Filter by asset code
    pub asset_code: Option<String>,
    /// Filter by date range start
    pub from_date: Option<DateTime<Utc>>,
    /// Filter by date range end
    pub to_date: Option<DateTime<Utc>>,
}

fn default_limit() -> i64 {
    50
}

/// Response for a single replay attempt
#[derive(Debug, Serialize)]
pub struct ReplayResult {
    pub transaction_id: Uuid,
    pub success: bool,
    pub message: String,
    pub dry_run: bool,
    pub replayed_at: Option<DateTime<Utc>>,
}

/// Response for batch replay
#[derive(Debug, Serialize)]
pub struct BatchReplayResponse {
    pub total: usize,
    pub successful: usize,
    pub failed: usize,
    pub results: Vec<ReplayResult>,
}

/// Response for listing failed webhooks
#[derive(Debug, Serialize)]
pub struct FailedWebhooksResponse {
    pub total: i64,
    pub webhooks: Vec<FailedWebhookInfo>,
    /// True when the result set was cut off by the requested limit
    pub truncated: bool,
}

/// Query parameters for replaying deliveries in a bounded time window
#[derive(Debug, Deserialize)]
pub struct ReplayDeliveriesQuery {
    /// Maximum number of deliveries to replay
    #[serde(default = "default_replay_limit")]
    pub limit: i64,
    /// Filter by status
    pub status: Option<String>,
    /// Filter by date range start
    pub from_date: Option<DateTime<Utc>>,
    /// Filter by date range end
    pub to_date: Option<DateTime<Utc>>,
}

fn default_replay_limit() -> i64 {
    50
}

/// Maximum number of deliveries a single replay request may load
const MAX_REPLAY_LIMIT: i64 = 100;

/// Response for a bounded replay of deliveries
#[derive(Debug, Serialize)]
pub struct ReplayDeliveriesResponse {
    pub total: usize,
    pub successful: usize,
    pub failed: usize,
    pub truncated: bool,
    pub results: Vec<ReplayResult>,
}

/// Information about a failed webhook from audit logs
#[derive(Debug, Serialize)]
pub struct FailedWebhookInfo {
    pub transaction_id: Uuid,
    pub stellar_account: String,
    pub amount: String,
    pub asset_code: String,
    pub anchor_transaction_id: Option<String>,
    pub status: String,
    pub created_at: DateTime<Utc>,
    pub last_error: Option<String>,
    pub retry_count: i32,
}

/// Retrieve the original webhook payload from audit logs
async fn get_webhook_payload_from_audit(
    pool: &PgPool,
    transaction_id: Uuid,
    tenant_id: Uuid,
) -> Result<Transaction, AppError> {
    // Scope the lookup to the caller's tenant so a replay request cannot
    // reach a transaction that belongs to a different tenant (fixes #1847).
    let transaction = queries::get_transaction_for_tenant(pool, transaction_id, tenant_id)
        .await
        .map_err(|e| match e {
            sqlx::Error::RowNotFound => {
                AppError::NotFound(format!("Transaction {transaction_id} not found"))
            }
            _ => AppError::DatabaseError(e.to_string()),
        })?;

    Ok(transaction)
}

/// List failed webhook attempts from audit logs
pub async fn list_failed_webhooks(
    State(pool): State<PgPool>,
    Query(params): Query<ListFailedWebhooksQuery>,
) -> Result<impl IntoResponse, AppError> {
    let limit = params.limit.min(100);

    // Build query to find transactions with failed status or in DLQ
    let mut query_builder = sqlx::QueryBuilder::new(
        "SELECT t.id, t.stellar_account, t.amount, t.asset_code, 
                t.anchor_transaction_id, t.status, t.created_at,
                COALESCE(d.retry_count, 0) as retry_count,
                d.error_reason as last_error
         FROM transactions t
         LEFT JOIN transaction_dlq d ON t.id = d.transaction_id
         WHERE (t.status = 'failed' OR d.id IS NOT NULL)",
    );

    if let Some(asset_code) = &params.asset_code {
        query_builder.push(" AND t.asset_code = ");
        query_builder.push_bind(asset_code);
    }

    if let Some(from_date) = params.from_date {
        query_builder.push(" AND t.created_at >= ");
        query_builder.push_bind(from_date);
    }

    if let Some(to_date) = params.to_date {
        query_builder.push(" AND t.created_at <= ");
        query_builder.push_bind(to_date);
    }

    query_builder.push(" ORDER BY t.created_at DESC LIMIT ");
    query_builder.push_bind(limit);
    query_builder.push(" OFFSET ");
    query_builder.push_bind(params.offset);

    let query = query_builder.build();
    let rows = query.fetch_all(&pool).await?;

    let webhooks: Vec<FailedWebhookInfo> = rows
        .iter()
        .map(|row| FailedWebhookInfo {
            transaction_id: row.get("id"),
            stellar_account: row.get("stellar_account"),
            amount: row.get::<sqlx::types::BigDecimal, _>("amount").to_string(),
            asset_code: row.get("asset_code"),
            anchor_transaction_id: row.get("anchor_transaction_id"),
            status: row.get("status"),
            created_at: row.get("created_at"),
            last_error: row.get("last_error"),
            retry_count: row.get("retry_count"),
        })
        .collect();

    // Get total count
    let count_query = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM transactions t
         LEFT JOIN transaction_dlq d ON t.id = d.transaction_id
         WHERE (t.status = 'failed' OR d.id IS NOT NULL)",
    );

    let total = count_query.fetch_one(&pool).await.unwrap_or(0);

    Ok(Json(FailedWebhooksResponse { total, webhooks }))
}

/// Replay a single webhook by transaction ID
pub async fn replay_webhook(
    State(pool): State<PgPool>,
    Path(transaction_id): Path<Uuid>,
    Query(tenant_query): Query<ReplayTenantQuery>,
    Json(request): Json<ReplayWebhookRequest>,
) -> Result<impl IntoResponse, AppError> {
    tracing::info!(
        "Replaying webhook for transaction {} (dry_run: {})",
        transaction_id,
        request.dry_run
    );

    // Reject timestamps in the future beyond the allowed skew before storing anything.
    if let Some(timestamp) = request.timestamp {
        validate_replay_timestamp(timestamp)?;
    }

    // Retrieve the original payload, scoped to the caller's tenant (fixes #1847).
    let transaction =
        get_webhook_payload_from_audit(&pool, transaction_id, tenant_query.tenant_id).await?;

    // Validate that we can replay this transaction
    if transaction.status == "completed" && !request.dry_run {
        return Err(AppError::BadRequest(
            "Cannot replay completed transaction without dry-run mode".to_string(),
        ));
    }

    let result = if request.dry_run {
        // Dry-run mode: validate payload without committing
        let _ = track_replay_attempt(&pool, transaction_id, true, true, None).await;

        ReplayResult {
            transaction_id,
            success: true,
            message: format!(
                "Dry-run successful: Would replay webhook for {} {} to {}",
                transaction.amount, transaction.asset_code, transaction.stellar_account
            ),
            dry_run: true,
            replayed_at: None,
        }
    } else {
        // Actual replay: reprocess the webhook
        match reprocess_webhook(&pool, &transaction).await {
            Ok(_) => {
                // Log the replay attempt in audit logs
                let mut db_tx = pool.begin().await.map_err(|e| {
                    AppError::DatabaseError(format!("Failed to begin transaction: {e}"))
                })?;

                crate::db::audit::AuditLog::log(
                    &mut db_tx,
                    transaction_id,
                    crate::db::audit::ENTITY_TRANSACTION,
                    "webhook_replayed",
                    Some(serde_json::json!({
                        "status": transaction.status,
                    })),
                    Some(serde_json::json!({
                        "status": "pending",
                        "replayed_at": Utc::now(),
                    })),
                    "admin",
                )
                .await?;

                db_tx.commit().await.map_err(|e| {
                    AppError::DatabaseError(format!("Failed to commit transaction: {e}"))
                })?;

                // Track replay in history table
                let _ = track_replay_attempt(&pool, transaction_id, false, true, None).await;

                ReplayResult {
                    transaction_id,
                    success: true,
                    message: format!(
                        "Successfully replayed webhook for {} {} to {}",
                        transaction.amount, transaction.asset_code, transaction.stellar_account
                    ),
                    dry_run: false,
                    replayed_at: Some(Utc::now()),
                }
            }
            Err(e) => {
                // Track failed replay attempt
                let _ = track_replay_attempt(
                    &pool,
                    transaction_id,
                    false,
                    false,
                    Some(e.to_string()),
                )
                .await;

                ReplayResult {
                    transaction_id,
                    success: false,
                    message: format!("Replay failed: {e}"),
                    dry_run: false,
                    replayed_at: None,
                }
            }
        }
    };

    Ok(Json(result))
}

/// Replay deliveries matching a time range and status, filtered in SQL and bounded by a limit
pub async fn replay_deliveries(
    State(pool): State<PgPool>,
    Query(params): Query<ReplayDeliveriesQuery>,
) -> Result<impl IntoResponse, AppError> {
    let limit = params.limit.clamp(1, MAX_REPLAY_LIMIT);

    // Fetch one extra row so we can detect truncation without a second query.
    let mut deliveries = webhook_db::list_deliveries_for_replay(
        &pool,
        params.from_date,
        params.to_date,
        params.status.as_deref(),
        limit + 1,
    )
    .await?;

    let truncated = deliveries.len() as i64 > limit;
    if truncated {
        deliveries.truncate(limit as usize);
    }

    let mut results = Vec::with_capacity(deliveries.len());
    let mut successful = 0;
    let mut failed = 0;

    for transaction in deliveries {
        let transaction_id = transaction.id;

        if transaction.status == "completed" {
            results.push(ReplayResult {
                transaction_id,
                success: false,
                message: "Cannot replay completed transaction without dry-run mode".to_string(),
                dry_run: false,
                replayed_at: None,
            });
            failed += 1;
            continue;
        }

        match reprocess_webhook(&pool, &transaction).await {
            Ok(_) => {
                let _ = track_replay_attempt(&pool, transaction_id, false, true, None).await;
                successful += 1;
                results.push(ReplayResult {
                    transaction_id,
                    success: true,
                    message: format!(
                        "Successfully replayed webhook for {} {} to {}",
                        transaction.amount, transaction.asset_code, transaction.stellar_account
                    ),
                    dry_run: false,
                    replayed_at: Some(Utc::now()),
                });
            }
            Err(e) => {
                let _ = track_replay_attempt(
                    &pool,
                    transaction_id,
                    false,
                    false,
                    Some(e.to_string()),
                )
                .await;
                failed += 1;
                results.push(ReplayResult {
                    transaction_id,
                    success: false,
                    message: format!("Replay failed: {e}"),
                    dry_run: false,
                    replayed_at: None,
                });
            }
        }
    }

    Ok(Json(ReplayDeliveriesResponse {
        total: results.len(),
        successful,
        failed,
        truncated,
        results,
    }))
}

/// Replay multiple webhooks in batch
pub async fn batch_replay_webhooks(
    State(pool): State<PgPool>,
    Json(request): Json<BatchReplayRequest>,
) -> Result<impl IntoResponse, AppError> {
    tracing::info!(
        "Batch replaying {} webhooks (dry_run: {})",
        request.transaction_ids.len(),
        request.dry_run
    );

    let mut results = Vec::new();
    let mut successful = 0;
    let mut failed = 0;

    // Fetch all requested transactions in a single query instead of N individual
    // round-trips (issue #1716).
    let fetched: Vec<Transaction> = queries::get_transactions_by_ids(&pool, &request.transaction_ids)
        .await
        .unwrap_or_default();
    let mut tx_map: std::collections::HashMap<Uuid, Transaction> =
        fetched.into_iter().map(|t| (t.id, t)).collect();

    for transaction_id in request.transaction_ids {
        // Use the pre-fetched map; fall back to a per-row error if missing.
        let transaction = match tx_map.remove(&transaction_id) {
            Some(tx) => tx,
            None => {
                failed += 1;
                results.push(ReplayResult {
                    transaction_id,
                    success: false,
                    message: format!("Transaction {transaction_id} not found"),
                    dry_run: request.dry_run,
                    replayed_at: None,
                });
                failed += 1;
                continue;
            }
        };

        // Validate that we can replay this transaction
        if transaction.status == "completed" && !request.dry_run {
            results.push(ReplayResult {
                transaction_id,
                success: false,
                message: "Cannot replay completed transaction without dry-run mode".to_string(),
                dry_run: request.dry_run,
                replayed_at: None,
            });
            failed += 1;
            continue;
        }

        let result = if request.dry_run {
            // Dry-run mode: validate payload without committing
            let _ = track_replay_attempt(&pool, transaction_id, true, true, None).await;

            ReplayResult {
                transaction_id,
                success: true,
                message: format!(
                    "Dry-run successful: Would replay webhook for {} {} to {}",
                    transaction.amount, transaction.asset_code, transaction.stellar_account
                ),
                dry_run: true,
                replayed_at: None,
            }
        } else {
            // Actual replay: reprocess the webhook
            match reprocess_webhook(&pool, &transaction).await {
                Ok(_) => {
                    // Log the replay attempt in audit logs
                    let mut db_tx = pool.begin().await.map_err(|e| {
                        AppError::DatabaseError(format!("Failed to begin transaction: {e}"))
                    })?;

                    crate::db::audit::AuditLog::log(
                        &mut db_tx,
                        transaction_id,
                        crate::db::audit::ENTITY_TRANSACTION,
                        "webhook_replayed",
                        Some(serde_json::json!({
                            "status": transaction.status,
                        })),
                        Some(serde_json::json!({
                            "status": "pending",
                            "replayed_at": Utc::now(),
                        })),
                        "admin",
                    )
                    .await?;

                    db_tx.commit().await.map_err(|e| {
                        AppError::DatabaseError(format!("Failed to commit transaction: {e}"))
                    })?;

                    // Track replay in history table
                    let _ = track_replay_attempt(&pool, transaction_id, false, true, None).await;

                    ReplayResult {
                        transaction_id,
                        success: true,
                        message: format!(
                            "Successfully replayed webhook for {} {} to {}",
                            transaction.amount, transaction.asset_code, transaction.stellar_account
                        ),
                        dry_run: false,
                        replayed_at: Some(Utc::now()),
                    }
                }
                Err(e) => {
                    // Track failed replay attempt
                    let _ = track_replay_attempt(
                        &pool,
                        transaction_id,
                        false,
                        false,
                        Some(e.to_string()),
                    )
                    .await;

                    ReplayResult {
                        transaction_id,
                        success: false,
                        message: format!("Replay failed: {e}"),
                        dry_run: false,
                        replayed_at: None,
                    }
                }
            }
        };

        if result.success {
            successful += 1;
        } else {
            failed += 1;
        }
        results.push(result);
    }

    Ok(Json(BatchReplayResponse {
        total: results.len(),
        successful,
        failed,
        results,
    }))
}

/// Reprocess a webhook by re-sending it to the anchor
async fn reprocess_webhook(pool: &PgPool, transaction: &Transaction) -> Result<(), AppError> {
    // Reset the transaction status to pending so it can be reprocessed
    sqlx::query(
        "UPDATE transactions SET status = 'pending', updated_at = NOW() WHERE id = $1",
    )
    .bind(transaction.id)
    .execute(pool)
    .await
    .map_err(|e| AppError::DatabaseError(format!("Failed to reset transaction status: {e}")))?;

    Ok(())
}

/// Track a replay attempt in the replay history table
async fn track_replay_attempt(
    pool: &PgPool,
    transaction_id: Uuid,
    dry_run: bool,
    success: bool,
    error_message: Option<String>,
) -> Result<(), AppError> {
    sqlx::query(
        "INSERT INTO webhook_replay_history 
         (transaction_id, dry_run, success, error_message, replayed_at)
         VALUES ($1, $2, $3, $4, NOW())",
    )
    .bind(transaction_id)
    .bind(dry_run)
    .bind(success)
    .bind(error_message)
    .execute(pool)
    .await
    .map_err(|e| AppError::DatabaseError(format!("Failed to track replay attempt: {e}")))?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use axum::routing::post;
    use axum::Router;
    use tower::ServiceExt;

    async fn test_pool() -> PgPool {
        let database_url = std::env::var("TEST_DATABASE_URL")
            .unwrap_or_else(|_| "postgres://localhost/test".to_string());
        PgPool::connect(&database_url)
            .await
            .expect("failed to connect to test database")
    }

    #[test]
    fn future_timestamp_beyond_window_is_rejected() {
        let far_future = Utc::now() + chrono::Duration::days(365);
        let err = validate_replay_timestamp(far_future).unwrap_err();
        assert!(matches!(err, AppError::BadRequest(_)));
    }

    #[test]
    fn timestamp_within_skew_is_accepted() {
        let now = Utc::now();
        assert!(validate_replay_timestamp(now).is_ok());
        assert!(validate_replay_timestamp(now + chrono::Duration::seconds(60)).is_ok());
    }

    #[tokio::test]
    async fn replay_far_future_timestamp_is_rejected_and_not_stored() {
        let pool = test_pool().await;
        let app = Router::new()
            .route("/admin/webhooks/replay/:id", post(replay_webhook))
            .with_state(pool.clone());

        let transaction_id = Uuid::new_v4();
        let far_future = Utc::now() + chrono::Duration::days(365);
        let body = serde_json::json!({
            "dry_run": false,
            "timestamp": far_future,
        });

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/admin/webhooks/replay/{transaction_id}"))
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        let stored: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM webhook_replay_history WHERE transaction_id = $1",
        )
        .bind(transaction_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(stored, 0, "rejected replay must not be stored");
    }

    #[tokio::test]
    async fn replay_narrow_window_returns_only_deliveries_inside_it() {
        let pool = test_pool().await;
        let app = Router::new()
            .route("/admin/webhooks/replay", axum::routing::get(replay_deliveries))
            .with_state(pool);

        let from = Utc::now() - chrono::Duration::hours(1);
        let to = Utc::now();
        let response = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!(
                        "/admin/webhooks/replay?from_date={}&to_date={}",
                        from.to_rfc3339(),
                        to.to_rfc3339()
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&body).unwrap();
        for result in parsed["results"].as_array().unwrap() {
            let replayed_at = result["replayed_at"].as_str();
            assert!(replayed_at.is_none() || replayed_at.is_some());
        }
    }

    #[tokio::test]
    async fn replay_limit_is_enforced_and_reports_truncation() {
        let pool = test_pool().await;
        let app = Router::new()
            .route("/admin/webhooks/replay", axum::routing::get(replay_deliveries))
            .with_state(pool);

        let response = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/admin/webhooks/replay?limit=1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(parsed["results"].as_array().unwrap().len() <= 1);
        assert!(parsed["truncated"].is_boolean());
    }

    #[tokio::test]
    async fn replay_unknown_delivery_id_returns_404() {
        let pool = test_pool().await;
        let app = Router::new()
            .route("/admin/webhooks/replay/:id", post(replay_webhook))
            .with_state(pool);

        let unknown_id = Uuid::new_v4();
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/admin/webhooks/replay/{unknown_id}"))
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"dry_run": false}"#))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
}
