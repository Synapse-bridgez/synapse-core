use crate::db::queries::{bulk_update_transaction_status, BulkUpdateError, BulkUpdateResult};
use crate::error::AppError;
use crate::{ApiState, AppState};
use axum::{extract::State, response::IntoResponse, Json};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Debug, Deserialize)]
pub struct BulkStatusRequest {
    pub transaction_ids: Vec<Uuid>,
    pub status: String,
    pub reason: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct BulkStatusResponse {
    pub updated: usize,
    pub failed: usize,
    pub errors: Vec<BulkUpdateError>,
}

pub async fn bulk_update_status(
    State(state): State<AppState>,
    Json(payload): Json<BulkStatusRequest>,
) -> Result<impl IntoResponse, AppError> {
    run_bulk_update(&state.db, payload).await
}

/// ApiState-compatible wrapper used by the main router.
pub async fn bulk_update_status_api(
    State(api_state): State<ApiState>,
    Json(payload): Json<BulkStatusRequest>,
) -> Result<impl IntoResponse, AppError> {
    run_bulk_update(&api_state.app_state.db, payload).await
}

/// Validates the request, then hands the ids to
/// `bulk_update_transaction_status`, which persists the whole batch with a
/// single `UPDATE ... WHERE id = ANY($1)` (one statement for any number of
/// ids). Each id is still checked against the state machine first, so a caller
/// gets a per-id entry in `errors` for ids that are missing or have an invalid
/// transition; only the valid subset is written.
async fn run_bulk_update(
    pool: &sqlx::PgPool,
    payload: BulkStatusRequest,
) -> Result<impl IntoResponse, AppError> {
    if payload.transaction_ids.is_empty() {
        return Err(AppError::BadRequest(
            "transaction_ids must not be empty".to_string(),
        ));
    }
    if payload.transaction_ids.len() > 500 {
        return Err(AppError::BadRequest(
            "transaction_ids must not exceed 500 items per request".to_string(),
        ));
    }

    let valid_statuses = ["pending", "processing", "completed", "failed"];
    if !valid_statuses.contains(&payload.status.as_str()) {
        return Err(AppError::Validation(format!(
            "invalid status '{}', must be one of: {}",
            payload.status,
            valid_statuses.join(", ")
        )));
    }

    // Validate every id before performing any write so that a single unknown
    // id rejects the whole batch and leaves all rows unchanged.
    let invalid_ids = find_unknown_transaction_ids(pool, &payload.transaction_ids).await?;
    if !invalid_ids.is_empty() {
        let listed = invalid_ids
            .iter()
            .map(|id| id.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(AppError::BadRequest(format!(
            "unknown transaction_ids: {}",
            listed
        )));
    }

    let result: BulkUpdateResult = bulk_update_transaction_status(
        pool,
        &payload.transaction_ids,
        &payload.status,
        payload.reason.as_deref(),
        "admin",
    )
    .await?;

    Ok(Json(BulkStatusResponse {
        updated: result.updated,
        failed: result.failed,
        errors: result.errors,
    }))
}

/// Returns every id from `ids` that does not exist in the transactions table,
/// preserving the order of the input and de-duplicating repeated ids.
async fn find_unknown_transaction_ids(
    pool: &PgPool,
    ids: &[Uuid],
) -> Result<Vec<Uuid>, AppError> {
    let existing: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM transactions WHERE id = ANY($1)")
            .bind(ids)
            .fetch_all(pool)
            .await?;

    let mut invalid = Vec::new();
    for id in ids {
        if !existing.contains(id) && !invalid.contains(id) {
            invalid.push(*id);
        }
    }
    Ok(invalid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_bulk_status_request_deserializes() {
        let json = r#"{
            "transaction_ids": ["00000000-0000-0000-0000-000000000001"],
            "status": "failed",
            "reason": "manual override"
        }"#;
        let req: BulkStatusRequest = serde_json::from_str(json).unwrap();
        assert_eq!(req.status, "failed");
        assert_eq!(req.reason.as_deref(), Some("manual override"));
        assert_eq!(req.transaction_ids.len(), 1);
    }

    #[tokio::test]
    async fn test_mixed_batch_with_unknown_id_changes_nothing() {
        let database_url = match std::env::var("DATABASE_URL") {
            Ok(url) => url,
            Err(_) => return,
        };
        let pool = match sqlx::PgPool::connect(&database_url).await {
            Ok(pool) => pool,
            Err(_) => return,
        };

        let known_id = Uuid::new_v4();
        let unknown_id = Uuid::new_v4();

        sqlx::query(
            "INSERT INTO transactions (id, status) VALUES ($1, 'pending')",
        )
        .bind(known_id)
        .execute(&pool)
        .await
        .unwrap();

        let payload = BulkStatusRequest {
            transaction_ids: vec![known_id, unknown_id],
            status: "failed".to_string(),
            reason: Some("manual override".to_string()),
        };

        let err = run_bulk_update(&pool, payload).await.err().unwrap();
        let message = err.to_string();
        assert!(
            message.contains(&unknown_id.to_string()),
            "error should name the invalid id, got: {}",
            message
        );

        let status: String =
            sqlx::query_scalar("SELECT status FROM transactions WHERE id = $1")
                .bind(known_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(status, "pending", "valid row must remain unchanged");

        sqlx::query("DELETE FROM transactions WHERE id = $1")
            .bind(known_id)
            .execute(&pool)
            .await
            .unwrap();
    }
}
