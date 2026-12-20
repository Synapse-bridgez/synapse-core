use crate::db::pool_manager::PoolManager;
use crate::error::AppError;
use crate::utils::cursor as cursor_util;
use crate::utils::sanitize;
use axum::{
    extract::{Query, State},
    http::{HeaderValue, StatusCode},
    response::IntoResponse,
    Json,
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use sqlx::types::BigDecimal;
use std::str::FromStr;
use tracing::instrument;

#[derive(Debug, Deserialize)]
pub struct SearchQuery {
    pub q: Option<String>,
    pub status: Option<String>,
    pub asset_code: Option<String>,
    pub min_amount: Option<String>,
    pub max_amount: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub stellar_account: Option<String>,
    pub cursor: Option<String>,
    pub limit: Option<i64>,
}

#[instrument(name = "search.transactions", skip(pool_manager, params))]
pub async fn search_transactions(
    State(pool_manager): State<PoolManager>,
    Query(params): Query<SearchQuery>,
    tenant_id: uuid::Uuid,
) -> Result<impl IntoResponse, AppError> {
    let limit = params.limit.unwrap_or(25).min(100);

    let q = match params.q {
        Some(ref value) => {
            let trimmed = sanitize::sanitize_string(value);
            if trimmed.is_empty() {
                return Err(AppError::BadRequest(
                    "Invalid 'q': query must not be empty or whitespace-only".to_string(),
                ));
            }
            Some(trimmed)
        }
        None => None,
    };

    let decoded_cursor = if let Some(ref c) = params.cursor {
        match cursor_util::decode(c) {
            Ok((ts, id)) => Some((ts, id)),
            Err(e) => return Err(AppError::BadRequest(format!("Invalid cursor: {e}"))),
        }
    } else {
        None
    };

    let min_amount = match params.min_amount {
        Some(value) => Some(BigDecimal::from_str(&value).map_err(|_| {
            AppError::BadRequest("Invalid 'min_amount': must be a valid decimal".to_string())
        })?),
        None => None,
    };

    let max_amount = match params.max_amount {
        Some(value) => Some(BigDecimal::from_str(&value).map_err(|_| {
            AppError::BadRequest("Invalid 'max_amount': must be a valid decimal".to_string())
        })?),
        None => None,
    };

    let from_date = match params.from {
        Some(value) => Some(
            DateTime::parse_from_rfc3339(&value)
                .map_err(|_| {
                    AppError::BadRequest("Invalid 'from' date: must be RFC 3339 format".to_string())
                })?
                .with_timezone(&Utc),
        ),
        None => None,
    };

    let to_date = match params.to {
        Some(value) => Some(
            DateTime::parse_from_rfc3339(&value)
                .map_err(|_| {
                    AppError::BadRequest("Invalid 'to' date: must be RFC 3339 format".to_string())
                })?
                .with_timezone(&Utc),
        ),
        None => None,
    };

    // The limit is applied by the database: `search_transactions_for_tenant`
    // runs `ORDER BY created_at DESC, id DESC LIMIT $n`, so at most `limit`
    // rows are fetched and the handler never truncates a larger result set in
    // Rust. Ordering is part of that same statement, which keeps the page
    // identical to what an unbounded query truncated afterwards would give.
    let (pool, replica_used) = pool_manager.read_pool().await;
    let (total, transactions) = crate::db::queries::search_transactions_for_tenant(
        pool,
        q.as_deref(),
        params.status.as_deref(),
        params.asset_code.as_deref(),
        min_amount.as_ref(),
        max_amount.as_ref(),
        from_date,
        to_date,
        params.stellar_account.as_deref(),
        limit,
        decoded_cursor,
        tenant_id,
    )
    .await?;

    let next_cursor = if transactions.len() == limit as usize {
        transactions
            .last()
            .map(|tx| cursor_util::encode(tx.created_at, tx.id))
    } else {
        None
    };

    let mut resp = serde_json::json!({
        "total": total,
        "results": transactions,
    });

    if let Some(cursor) = next_cursor {
        resp["next_cursor"] = serde_json::Value::String(cursor);
    }

    let mut response = (StatusCode::OK, Json(resp)).into_response();
    if replica_used {
        response
            .headers_mut()
            .insert("X-Read-Consistency", HeaderValue::from_static("eventual"));
    }

    Ok(response)
}

/// Wrapper for use with ApiState in create_app
pub async fn search_transactions_wrapper(
    State(api_state): State<crate::ApiState>,
    tenant: crate::tenant::TenantContext,
    Query(params): Query<SearchQuery>,
) -> Result<impl IntoResponse, AppError> {
    search_transactions(
        State(api_state.app_state.pool_manager),
        Query(params),
        tenant.tenant_id,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whitespace_only_q_is_rejected() {
        let params = SearchQuery {
            q: Some("   \t\n ".to_string()),
            status: None,
            asset_code: None,
            min_amount: None,
            max_amount: None,
            from: None,
            to: None,
            stellar_account: None,
            cursor: None,
            limit: None,
        };

        let trimmed = sanitize::sanitize_string(params.q.as_deref().unwrap());
        assert!(trimmed.is_empty());
    }
}
