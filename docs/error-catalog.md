# Error Catalog

This document lists all stable error codes used by the Synapse Core API. Error codes are stable and should never be renamed or reused for different errors.

## Error Response Format

All error responses follow this format:

```json
{
  "error": "Human readable error message",
  "code": "ERR_CATEGORY_NNN",
  "status": 400
}
```

## Error Codes

### Database Errors (ERR_DATABASE_xxx)

| Code | HTTP Status | Description | Retryable |
|------|-------------|-------------|-----------|
| ERR_DATABASE_001 | 500 | Database error (`AppError::Database`); `sqlx::Error::RowNotFound` is mapped to `ERR_NOT_FOUND_001` instead | Yes |
| ERR_DATABASE_002 | 500 | Database error reported as a string (`AppError::DatabaseError`) | Yes |

Notes:
- `AppError::PoolAcquisitionTimeout` also returns `ERR_DATABASE_001`, but with HTTP status `503` (service unavailable / pool exhausted).
- `sqlx::Error::RowNotFound` is converted to `AppError::NotFound` (`ERR_NOT_FOUND_001`, 404), not a database error.

### Validation Errors (ERR_VALIDATION_xxx)

| Code | HTTP Status | Description |
|------|-------------|-------------|
| ERR_VALIDATION_001 | 400 | Validation error - invalid input |

### Not Found Errors (ERR_NOT_FOUND_xxx)

| Code | HTTP Status | Description |
|------|-------------|-------------|
| ERR_NOT_FOUND_001 | 404 | Resource not found |

### Internal Errors (ERR_INTERNAL_xxx)

| Code | HTTP Status | Description |
|------|-------------|-------------|
| ERR_INTERNAL_001 | 500 | Internal server error |

### Bad Request Errors (ERR_BAD_REQUEST_xxx)

| Code | HTTP Status | Description |
|------|-------------|-------------|
| ERR_BAD_REQUEST_001 | 400 | Bad request - invalid parameters |

### Authentication Errors (ERR_AUTH_xxx)

| Code | HTTP Status | Description |
|------|-------------|-------------|
| ERR_AUTH_001 | 401 | Invalid authentication credentials |
| ERR_AUTH_002 | 403 | Insufficient permissions |

These codes are emitted by the top-level `AppError` auth variants (`AuthenticationFailed`, `InsufficientPermissions`).

The `src/auth/error.rs` module defines its own `AuthError` codes for the Vault/auth layer. They share the `ERR_AUTH_` prefix but have different meanings and are not part of the top-level `AppError` catalog:

| Code | HTTP Status | `AuthError` meaning |
|------|-------------|---------------------|
| ERR_AUTH_001 | 401 | Invalid credentials |
| ERR_AUTH_002 | 401 | Token expired |
| ERR_AUTH_003 | 403 | Insufficient permissions |
| ERR_AUTH_004 | 502 | Vault service unavailable |
| ERR_AUTH_005 | 400 | Validation error |
| ERR_AUTH_006 | 429 | Rate limit exceeded |

### Unauthorized Errors (ERR_UNAUTHORIZED_xxx)

| Code | HTTP Status | Description |
|------|-------------|-------------|
| ERR_UNAUTHORIZED_001 | 401 | Unauthorized - authentication required |

### Transaction Errors (ERR_TRANSACTION_xxx)

| Code | HTTP Status | Description |
|------|-------------|-------------|
| ERR_TRANSACTION_001 | 400 | Invalid transaction amount |
| ERR_TRANSACTION_002 | 400 | Transaction amount below minimum |
| ERR_TRANSACTION_003 | 400 | Invalid Stellar address |
| ERR_TRANSACTION_004 | 409 | Transaction already processed (idempotency) |
| ERR_TRANSACTION_005 | 400 | Invalid transaction status transition |

### Webhook Errors (ERR_WEBHOOK_xxx)

| Code | HTTP Status | Description |
|------|-------------|-------------|
| ERR_WEBHOOK_001 | 401 | Invalid webhook signature |
| ERR_WEBHOOK_002 | 400 | Malformed webhook payload |

### Settlement Errors (ERR_SETTLEMENT_xxx)

| Code | HTTP Status | Description |
|------|-------------|-------------|
| ERR_SETTLEMENT_001 | 400 | Invalid settlement amount |
| ERR_SETTLEMENT_002 | 409 | Settlement already exists |
| ERR_SETTLEMENT_003 | 409 | Stale transition: settlement state changed during processing |

### Rate Limiting Errors (ERR_RATE_LIMIT_xxx)

| Code | HTTP Status | Description |
|------|-------------|-------------|
| ERR_RATE_LIMIT_001 | 429 | Rate limit exceeded |

### Redis Errors (ERR_REDIS_xxx)

| Code | HTTP Status | Description |
|------|-------------|-------------|
| ERR_REDIS_001 | 500 | Redis operation failed |

### Circuit Breaker Errors (ERR_CIRCUIT_BREAKER_xxx)

| Code | HTTP Status | Description | Retryable |
|------|-------------|-------------|-----------|
| ERR_CIRCUIT_BREAKER_001 | 503 | Circuit breaker is open | Yes (after recovery) |

### Security Errors (ERR_SECURITY_xxx)

Defined in `src/security/error.rs` for security-layer checks (rate limiting and session validation).

| Code | HTTP Status | Description |
|------|-------------|-------------|
| ERR_SECURITY_001 | 429 | Rate limit exceeded |
| ERR_SECURITY_002 | 400 | Session validation failed |

## Error Variants

Every variant of `AppError` in `src/error.rs` and the code and status it produces. Several variants share a code; the `error` message and `detail` still differ.

| Variant | Code | HTTP Status | Cause |
|---------|------|-------------|-------|
| `Database(sqlx::Error)` | ERR_DATABASE_001 | 500 | A database call failed. `sqlx::Error::RowNotFound` is converted to `NotFound` instead. The raw cause is logged, not returned. |
| `DatabaseError(String)` | ERR_DATABASE_002 | 500 | A database error reported as a string. The raw text is logged, not returned. |
| `PoolAcquisitionTimeout { .. }` | ERR_DATABASE_001 | 503 | Database pool acquisition timed out (pool exhausted/slow DB). Details are logged, not returned. |
| `Validation(String)` | ERR_VALIDATION_001 | 400 | Request input failed validation. |
| `NotFound(String)` | ERR_NOT_FOUND_001 | 404 | The requested resource does not exist. |
| `Internal(String)` | ERR_INTERNAL_001 | 500 | An unexpected server-side failure. |
| `BadRequest(String)` | ERR_BAD_REQUEST_001 | 400 | A request parameter is invalid. |
| `Unauthorized(String)` | ERR_UNAUTHORIZED_001 | 401 | Authentication is required. |
| `TenantNotFound` | ERR_NOT_FOUND_001 | 404 | The tenant in the request does not exist. |
| `InvalidApiKey` | ERR_UNAUTHORIZED_001 | 401 | The API key or tenant header is invalid. |
| `InvalidTransactionAmount(String)` | ERR_TRANSACTION_001 | 400 | The transaction amount is not valid. |
| `AmountBelowMinimum(String)` | ERR_TRANSACTION_002 | 400 | The amount is below the configured minimum. |
| `InvalidStellarAddress(String)` | ERR_TRANSACTION_003 | 400 | The Stellar address is malformed. |
| `TransactionAlreadyProcessed(String)` | ERR_TRANSACTION_004 | 409 | The transaction was already processed (idempotency). |
| `InvalidStatusTransition(String)` | ERR_TRANSACTION_005 | 400 | The status change is not allowed by the state machine. |
| `StaleTransition` | ERR_SETTLEMENT_003 | 409 | The settlement state changed while the transition was being processed. |
| `InvalidWebhookSignature` | ERR_WEBHOOK_001 | 401 | The webhook signature did not verify. |
| `MalformedWebhookPayload(String)` | ERR_WEBHOOK_002 | 400 | The webhook body could not be parsed. |
| `InvalidSettlementAmount(String)` | ERR_SETTLEMENT_001 | 400 | The settlement amount is not valid. |
| `SettlementAlreadyExists(String)` | ERR_SETTLEMENT_002 | 409 | A settlement already exists for this request. |
| `RateLimitExceeded` | ERR_RATE_LIMIT_001 | 429 | The caller exceeded the rate limit. |
| `AuthenticationFailed(String)` | ERR_AUTH_001 | 401 | The credentials could not be authenticated. |
| `InsufficientPermissions(String)` | ERR_AUTH_002 | 403 | The caller is authenticated but not allowed to do this. |
| `Redis(redis::RedisError)` | ERR_REDIS_001 | 500 | A Redis operation failed. The raw cause is logged, not returned. |
| `CircuitBreakerOpen(String)` | ERR_CIRCUIT_BREAKER_001 | 503 | The circuit breaker is open. |
| `Anyhow(anyhow::Error)` | ERR_INTERNAL_001 | 500 | An uncategorised internal error. |

## Module Error Types

The per-module error types below are not part of `AppError` and do not produce the `ERR_*` codes above. They are listed here so the catalog stays in sync with the error types defined in the codebase.

| Module | Error Type | Notes |
|--------|------------|-------|
| `src/auth/error.rs` | `AuthError` | Authentication and authorization failures raised inside the auth module. |
| `src/graphql/error.rs` | `GraphQLError` | GraphQL request and resolver failures. |
| `src/security/error.rs` | `SecurityError` | Security policy and validation failures. |
| `src/telemetry/error_handling.rs` | Telemetry error handling | Error classification and reporting helpers for telemetry. |

## GraphQL Errors

GraphQL resolvers return errors with stable `extensions.code` values (see `src/graphql/error.rs`). The GraphQL layer uses the same `ERR_*` catalog codes:

| GraphQL code constant | Code | Message |
|-----------------------|------|---------|
| `CODE_VALIDATION` | ERR_VALIDATION_001 | Validation error - invalid input |
| `CODE_NOT_FOUND` | ERR_NOT_FOUND_001 | Resource not found |
| `CODE_AUTHENTICATION` | ERR_AUTH_001 | Invalid authentication credentials |
| `CODE_AUTHORIZATION` | ERR_AUTH_002 | Insufficient permissions |
| `CODE_RATE_LIMITED` | ERR_RATE_LIMIT_001 | Rate limit exceeded |
| `CODE_COMPLEXITY` | ERR_BAD_REQUEST_001 | Bad request - invalid parameters |
| `CODE_DATABASE` | ERR_DATABASE_002 | Database query execution error |
| `CODE_INTERNAL` | ERR_INTERNAL_001 | Internal server error |
| `CODE_CONFLICT` | ERR_TRANSACTION_004 | Transaction already processed (idempotency) |

`AppError` values mapped into GraphQL preserve the catalog code where possible; some `AppError` variants are mapped to a broader GraphQL category (for example validation-like domain errors map to `ERR_VALIDATION_001`).

## Using Error Codes

### Programmatic Retry Logic

Clients can use error codes to implement intelligent retry logic:

```python
# Example: Retry on transient errors
TRANSIENT_ERRORS = ["ERR_DATABASE_001", "ERR_INTERNAL_001", "ERR_CIRCUIT_BREAKER_001"]

def handle_error(response):
    error_code = response["code"]
    if error_code in TRANSIENT_ERRORS:
        # Retry with exponential backoff
        return retry_with_backoff()
    elif error_code == "ERR_RATE_LIMIT_001":
        # Retry after waiting for rate limit reset
        return retry_after_delay()
    else:
        # Don't retry for client errors
        return handle_failure(response)
```

### Idempotency Handling

Clients can detect idempotent operations that have already been processed:

```python
if response["code"] == "ERR_TRANSACTION_004":
    # Transaction was already processed
    return get_existing_result()
```

## Version

This error catalog is version 1.1.0. API consumers can retrieve the latest version via the `/errors` endpoint.

## Changelog

- 1.1.0 - Reconciled catalog with `src/error.rs`, `src/auth/error.rs`, `src/graphql/error.rs`, and `src/security/error.rs` (added circuit breaker/security sections, pool timeout and circuit breaker variants, auth-module code notes, GraphQL mapping).
- 1.0.0 - Initial error catalog with 19 error codes
- 1.0.1 - Synced catalog with the current `AppError` variants and added the module error types section

## Stellar / Horizon Client Errors

`StellarError` (defined in `src/stellar/client.rs` and re-exported from `src/stellar/mod.rs`) is returned by the Stellar/Horizon client. When Horizon responds with a non-success HTTP status, the error carries the HTTP status code and a truncated copy of the response body (at most 512 bytes) so operators can distinguish, for example, a `429` rate limit from a `503` outage. The full body is never logged at info level.

| Variant | Context | Cause |
|---------|---------|-------|
| `StellarError::Http { status, body }` | HTTP status code and truncated response body (max 512 bytes) | Horizon returned a non-2xx response. |
| `StellarError::Request(String)` | Transport error message | The request could not be sent or the response could not be read. |
| `StellarError::Parse(String)` | Parse error message | The Horizon response body could not be decoded. |

## Retrying 429 responses

`utils::retry::retry_http_with_backoff` retries `429` and `5xx` responses. When the response carries a `Retry-After` header (a number of seconds, or an HTTP date), the helper sleeps for that long instead of its computed backoff, capped at `MAX_BACKOFF` (10 seconds). A date already in the past means no wait. Without the header the exponential backoff with jitter applies. The retry count and the set of retryable statuses are unchanged by the header.
