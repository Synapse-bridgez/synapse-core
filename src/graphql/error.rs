//! Centralized error handling for the GraphQL module.
//!
//! Provides a typed [`GraphQlError`] enum that maps domain errors to structured
//! [`async_graphql::Error`] values with stable `extensions.code` fields.
//!
//! # Design
//!
//! - All GraphQL-layer errors carry a stable machine-readable `code` in the
//!   `extensions` object so clients can branch on error type without parsing
//!   the human-readable `message`.
//! - Internal details (database messages, stack traces) are never forwarded to
//!   the client; they are logged server-side via `tracing`.
//! - The conversion from [`GraphQlError`] to [`async_graphql::Error`] is
//!   zero-allocation for the common path: the `message` string is built once
//!   and the extension map is populated inline.
//!
//! # Stable error codes
//!
//! | Code | Meaning |
//! |------|---------|
//! | `VALIDATION_ERROR` | Input field failed validation |
//! | `NOT_FOUND` | Requested resource does not exist |
//! | `AUTHENTICATION_ERROR` | Request lacks valid credentials |
//! | `AUTHORIZATION_ERROR` | Caller lacks permission for the resource |
//! | `RATE_LIMITED` | Caller has exceeded the request rate limit |
//! | `COMPLEXITY_ERROR` | Query exceeds depth / complexity / alias limits |
//! | `DATABASE_ERROR` | Underlying database operation failed (details redacted) |
//! | `DATABASE_UNIQUE_VIOLATION` | Database unique constraint violation (details redacted) |
//! | `DATABASE_FOREIGN_KEY_VIOLATION` | Database foreign key constraint violation (details redacted) |
//! | `DATABASE_CONNECTION_ERROR` | Database connection failure (details redacted) |
//! | `INTERNAL_ERROR` | Unexpected server error (details redacted) |
//!
//! `impl From<AppError> for GraphQlError` maps every top-level `AppError`
//! variant onto one of these codes (see `docs/error-catalog.md` for the
//! variant list), so a validation error and a database error never share a code.
//!
//! Known database error classes (unique violation, foreign key violation,
//! connection failure) are mapped to distinct codes so clients can branch on
//! them without ever seeing raw SQL, table names, or driver messages.

use async_graphql::Error as GqlError;
use async_graphql::ErrorExtensions;

// ---------------------------------------------------------------------------
// Stable error codes
// ---------------------------------------------------------------------------

///
/// Codes and messages mirror `docs/error-catalog.md`; they are stable and must
/// never be renamed or reused for a different error.
pub const CODE_VALIDATION: &str = "ERR_VALIDATION_001";
pub const CODE_NOT_FOUND: &str = "ERR_NOT_FOUND_001";
pub const CODE_AUTHENTICATION: &str = "ERR_AUTH_001";
pub const CODE_AUTHORIZATION: &str = "ERR_AUTH_002";
pub const CODE_RATE_LIMITED: &str = "ERR_RATE_LIMIT_001";
pub const CODE_COMPLEXITY: &str = "ERR_BAD_REQUEST_001";
pub const CODE_DATABASE: &str = "ERR_DATABASE_002";
/// Database unique constraint violation (details redacted).
pub const CODE_DATABASE_UNIQUE_VIOLATION: &str = "ERR_DATABASE_003";
/// Database foreign key constraint violation (details redacted).
pub const CODE_DATABASE_FOREIGN_KEY_VIOLATION: &str = "ERR_DATABASE_004";
/// Database connection failure (details redacted).
pub const CODE_DATABASE_CONNECTION_ERROR: &str = "ERR_DATABASE_005";
pub const CODE_INTERNAL: &str = "ERR_INTERNAL_001";
pub const CODE_CONFLICT: &str = "ERR_TRANSACTION_004";

/// Catalog message for [`CODE_VALIDATION`].
pub const MSG_VALIDATION: &str = "Validation error - invalid input";
/// Catalog message for [`CODE_NOT_FOUND`].
pub const MSG_NOT_FOUND: &str = "Resource not found";
/// Catalog message for [`CODE_AUTHENTICATION`].
pub const MSG_AUTHENTICATION: &str = "Invalid authentication credentials";
/// Catalog message for [`CODE_AUTHORIZATION`].
pub const MSG_AUTHORIZATION: &str = "Insufficient permissions";
/// Catalog message for [`CODE_RATE_LIMITED`].
pub const MSG_RATE_LIMITED: &str = "Rate limit exceeded";
/// Catalog message for [`CODE_COMPLEXITY`].
pub const MSG_COMPLEXITY: &str = "Bad request - invalid parameters";
/// Catalog message for [`CODE_DATABASE`].
pub const MSG_DATABASE: &str = "Database query execution error";
/// Catalog message for [`CODE_DATABASE_UNIQUE_VIOLATION`].
pub const MSG_DATABASE_UNIQUE_VIOLATION: &str = "Resource already exists";
/// Catalog message for [`CODE_DATABASE_FOREIGN_KEY_VIOLATION`].
pub const MSG_DATABASE_FOREIGN_KEY_VIOLATION: &str = "Referenced resource does not exist";
/// Catalog message for [`CODE_DATABASE_CONNECTION_ERROR`].
pub const MSG_DATABASE_CONNECTION_ERROR: &str = "Database temporarily unavailable";
/// Catalog message for [`CODE_INTERNAL`].
pub const MSG_INTERNAL: &str = "Internal server error";
/// Catalog message for [`CODE_CONFLICT`].
pub const MSG_CONFLICT: &str = "Transaction already processed (idempotency)";

// ---------------------------------------------------------------------------
// Error type
// ---------------------------------------------------------------------------

/// Typed errors produced by GraphQL resolvers and extensions.
///
/// Each variant carries only the information that is safe to surface to the
/// client.  Sensitive details (raw DB errors, internal state) must be logged
/// before constructing the error and must not be included in the variant payload.
#[derive(Debug)]
pub enum GraphQlError {
    /// An input field failed validation.
    ///
    /// The string is the human-readable reason; the offending field path is
    /// carried separately so it can be surfaced in `extensions.path` and in
    /// the message.
    Validation(String),

    /// The requested resource was not found.
    NotFound(String),

    /// The request lacks valid authentication credentials.
    Authentication,

    /// The authenticated caller lacks permission for the requested resource.
    Authorization,

    /// The caller has exceeded the configured request rate limit.
    ///
    /// `retry_after_secs` is a hint to the client; `0` means unknown.
    RateLimited { retry_after_secs: u64 },

    /// The query exceeds depth, complexity, or alias limits.
    Complexity(String),

    /// An underlying database operation failed.
    ///
    /// The `detail` string must be a generic, non-sensitive description.
    /// Log the raw error before constructing this variant.
    Database(String),

    /// A database unique constraint was violated.
    ///
    /// The `detail` string must be a generic, non-sensitive description.
    /// Log the raw error before constructing this variant.
    DatabaseUniqueViolation(String),

    /// A database foreign key constraint was violated.
    ///
    /// The `detail` string must be a generic, non-sensitive description.
    /// Log the raw error before constructing this variant.
    DatabaseForeignKeyViolation(String),

    /// The database connection failed or is unavailable.
    ///
    /// The `detail` string must be a generic, non-sensitive description.
    /// Log the raw error before constructing this variant.
    DatabaseConnectionError(String),

    /// An unexpected internal error occurred.
    ///
    /// The `detail` string must be a generic, non-sensitive description.
    /// Log the raw error before constructing this variant.
    Internal(String),

    /// The request conflicts with the current state of the resource
    /// (e.g. a duplicate submission caught by idempotency).
    ///
    /// The `detail` string must be a generic, non-sensitive description.
    Conflict(String),
}

impl GraphQlError {
    /// Returns the stable error code for this variant.
    pub fn code(&self) -> &'static str {
        match self {
            GraphQlError::Validation(_) => CODE_VALIDATION,
            GraphQlError::NotFound(_) => CODE_NOT_FOUND,
            GraphQlError::Authentication => CODE_AUTHENTICATION,
            GraphQlError::Authorization => CODE_AUTHORIZATION,
            GraphQlError::RateLimited { .. } => CODE_RATE_LIMITED,
            GraphQlError::Complexity(_) => CODE_COMPLEXITY,
            GraphQlError::Database(_) => CODE_DATABASE,
            GraphQlError::DatabaseUniqueViolation(_) => CODE_DATABASE_UNIQUE_VIOLATION,
            GraphQlError::DatabaseForeignKeyViolation(_) => CODE_DATABASE_FOREIGN_KEY_VIOLATION,
            GraphQlError::DatabaseConnectionError(_) => CODE_DATABASE_CONNECTION_ERROR,
            GraphQlError::Internal(_) => CODE_INTERNAL,
            GraphQlError::Conflict(_) => CODE_CONFLICT,
        }
    }

    /// Converts this error into an [`async_graphql::Error`] with a populated
    /// `extensions.code` field (and `retryAfter` for rate-limit errors).
    ///
    /// Known variants map to the catalog code and message from
    /// `docs/error-catalog.md`. Unknown variants stay generic and the original
    /// error is logged server-side.
    pub fn into_gql_error(self) -> GqlError {
        let code = self.code();
        let message = self.message();
        let path = self.path();

        if matches!(self, GraphQlError::Internal(_)) {
            tracing::error!(error = ?self, "GraphQL resolver: unmapped internal error");
        }

        let mut err = GqlError::new(message);
        err = err.extend_with(|_, e| e.set("code", code));

        if let Some(path) = path {
            err = err.extend_with(|_, e| e.set("path", path));
        }

        if let GraphQlError::RateLimited { retry_after_secs } = &self {
            err = err.extend_with(|_, e| e.set("retryAfter", *retry_after_secs));
        }

        err
    }

    /// Returns the offending field path for validation errors, if one was
    /// recorded. The path is surfaced additively as `extensions.path` so
    /// clients (and screen readers) can announce which input failed.
    pub fn path(&self) -> Option<String> {
        match self {
            GraphQlError::Validation(msg) => extract_path(msg),
            _ => None,
        }
    }

    /// Returns the client-facing error message for this variant.
    ///
    /// Messages are the catalog messages; caller-supplied detail is appended
    /// only where it is safe to expose (validation, not-found, complexity).
    fn message(&self) -> String {
        match self {
            GraphQlError::Validation(msg) => match extract_path(msg) {
                Some(path) if !msg.contains(&path) => {
                    format!("{}: {}: {}", MSG_VALIDATION, path, msg)
                }
                _ => format!("{}: {}", MSG_VALIDATION, msg),
            },
            GraphQlError::NotFound(resource) => format!("{}: {}", MSG_NOT_FOUND, resource),
            GraphQlError::Authentication => MSG_AUTHENTICATION.to_string(),
            GraphQlError::Authorization => MSG_AUTHORIZATION.to_string(),
            GraphQlError::RateLimited { .. } => MSG_RATE_LIMITED.to_string(),
            GraphQlError::Complexity(msg) => format!("{}: {}", MSG_COMPLEXITY, msg),
            GraphQlError::Database(_) => MSG_DATABASE.to_string(),
            GraphQlError::DatabaseUniqueViolation(_) => MSG_DATABASE_UNIQUE_VIOLATION.to_string(),
            GraphQlError::DatabaseForeignKeyViolation(_) => {
                MSG_DATABASE_FOREIGN_KEY_VIOLATION.to_string()
            }
            GraphQlError::DatabaseConnectionError(_) => {
                MSG_DATABASE_CONNECTION_ERROR.to_string()
            }
            GraphQlError::Internal(_) => MSG_INTERNAL.to_string(),
            GraphQlError::Conflict(_) => MSG_CONFLICT.to_string(),
        }
    }
}

/// Classifies a raw database error message into one of the known database
/// error classes.
///
/// This inspects the driver message (PostgreSQL SQLSTATE codes, sqlx error
/// text, and common connection-failure phrasing). The classification is only
/// used to pick a stable GraphQL error code; the raw message is never
/// forwarded to clients.
pub fn classify_database_error(raw: &str) -> GraphQlError {
    let lower = raw.to_ascii_lowercase();

    // PostgreSQL SQLSTATE codes.
    if lower.contains("23505")
        || lower.contains("unique violation")
        || lower.contains("duplicate key")
        || lower.contains("unique constraint")
    {
        return GraphQlError::DatabaseUniqueViolation(
            "Database unique constraint violated".to_string(),
        );
    }

    if lower.contains("23503")
        || lower.contains("foreign key violation")
        || lower.contains("foreign key constraint")
    {
        return GraphQlError::DatabaseForeignKeyViolation(
            "Database foreign key constraint violated".to_string(),
        );
    }

    if lower.contains("08000")
        || lower.contains("08003")
        || lower.contains("08006")
        || lower.contains("08001")
        || lower.contains("connection refused")
        || lower.contains("connection reset")
        || lower.contains("connection closed")
        || lower.contains("connection timed out")
        || lower.contains("pool timed out")
        || lower.contains("pool closed")
        || lower.contains("too many connections")
        || lower.contains("failed to connect")
        || lower.contains("error communicating with the server")
    {
        return GraphQlError::DatabaseConnectionError(
            "Database connection failure".to_string(),
        );
    }

    GraphQlError::Database("Database operation failed".to_string())
}

/// Logs a raw database error server-side, attaching the current request id
/// when one is available in the tracing span.
fn log_database_error(raw_cause: &dyn std::fmt::Display, class: &str) {
    let request_id = tracing::Span::current()
        .field("request_id")
        .map(|f| f.to_string());
    match request_id {
        Some(request_id) => {
            tracing::error!(
                cause = %raw_cause,
                db_error_class = class,
                request_id = %request_id,
                "GraphQL resolver: database error"
            );
        }
        None => {
            tracing::error!(
                cause = %raw_cause,
                db_error_class = class,
                "GraphQL resolver: database error"
            );
        }
    }
}

impl From<GraphQlError> for GqlError {
    fn from(e: GraphQlError) -> Self {
        e.into_gql_error()
    }
}

/// `AppError::RateLimitExceeded` carries no retry hint, so GraphQL clients are
/// told to wait this long before trying again.
const DEFAULT_RETRY_AFTER_SECS: u64 = 60;

/// Maps a top-level [`AppError`] to the GraphQL error with the matching stable
/// `extensions.code`, so resolvers can use `?` on service calls and clients
/// still see a validation failure, a database failure and so on as different
/// codes instead of one generic error.
///
/// Raw causes (sqlx, redis, anyhow) are logged here and never forwarded; the
/// client gets only the code and a fixed, safe message. Messages for client
/// input errors (validation, bad request, ...) are the same text the HTTP API
/// already returns for them.
impl From<crate::error::AppError> for GraphQlError {
    fn from(e: crate::error::AppError) -> Self {
        use crate::error::AppError;
        match e {
            AppError::Validation(_)
            | AppError::BadRequest(_)
            | AppError::InvalidTransactionAmount(_)
            | AppError::AmountBelowMinimum(_)
            | AppError::InvalidStellarAddress(_)
            | AppError::TransactionAlreadyProcessed(_)
            | AppError::InvalidStatusTransition(_)
            | AppError::StaleTransition
            | AppError::MalformedWebhookPayload(_)
            | AppError::InvalidSettlementAmount(_)
            | AppError::SettlementAlreadyExists(_) => GraphQlError::Validation(e.to_string()),
            AppError::NotFound(resource) => GraphQlError::NotFound(resource),
            AppError::TenantNotFound => GraphQlError::NotFound("Tenant".to_string()),
            AppError::Unauthorized(_)
            | AppError::InvalidApiKey
            | AppError::AuthenticationFailed(_)
            | AppError::InvalidWebhookSignature => GraphQlError::Authentication,
            AppError::InsufficientPermissions(_) => GraphQlError::Authorization,
            AppError::RateLimitExceeded => GraphQlError::RateLimited {
                retry_after_secs: DEFAULT_RETRY_AFTER_SECS,
            },
            AppError::Database(_) | AppError::DatabaseError(_) => {
                let raw = e.to_string();
                let classified = classify_database_error(&raw);
                log_database_error(&raw, classified.code());
                classified
            }
            AppError::Redis(_) | AppError::Anyhow(_) | AppError::Internal(_) => {
                tracing::error!(cause = %e, "GraphQL resolver: internal error");
                GraphQlError::Internal("An internal error occurred".to_string())
            }
        }
    }
}

impl From<crate::error::AppError> for GqlError {
    fn from(e: crate::error::AppError) -> Self {
        GraphQlError::from(e).into_gql_error()
    }
}

// ---------------------------------------------------------------------------
// Convenience constructors
// ---------------------------------------------------------------------------

/// Extracts a field path from a validation message.
///
/// Validation messages produced by the validation helpers embed the offending
/// path as `Invalid '<path>': <reason>` (or `Invalid <path>: <reason>`), so the
/// path can be recovered without changing the `Validation(String)` payload.
fn extract_path(msg: &str) -> Option<String> {
    let rest = msg.strip_prefix("Invalid ")?;
    let rest = rest.strip_prefix('\'').unwrap_or(rest);
    let end = rest.find('\'')?;
    let path = &rest[..end];
    if path.is_empty() {
        None
    } else {
        Some(path.to_string())
    }
}

/// Builds a validation error from a field name and reason.
pub fn validation_error(field: &str, reason: &str) -> GqlError {
    GraphQlError::Validation(format!("Invalid '{}': {}", field, reason)).into()
}

/// Builds a not-found error for a named resource.
pub fn not_found_error(resource: &str) -> GqlError {
    GraphQlError::NotFound(resource.to_string()).into()
}

/// Builds a conflict error (e.g. duplicate submission caught by idempotency).
pub fn conflict_error(detail: &str) -> GqlError {
    GraphQlError::Conflict(detail.to_string()).into()
}

/// Builds a database error, logging the raw cause server-side.
///
/// The raw cause is classified into a known database error class (unique
/// violation, foreign key violation, connection failure) so the client gets a
/// distinct `extensions.code` while the message stays generic. The raw cause
/// is logged at `error` level and is never forwarded to the client.
pub fn database_error(raw_cause: &dyn std::fmt::Display) -> GqlError {
    let raw = raw_cause.to_string();
    let classified = classify_database_error(&raw);
    log_database_error(&raw, classified.code());
    classified.into()
}

/// Builds an internal error, logging the raw cause server-side.
///
/// `raw_cause` is logged at `error` level and is never forwarded to the client.
pub fn internal_error(raw_cause: &dyn std::fmt::Display) -> GqlError {
    tracing::error!(cause = %raw_cause, "GraphQL resolver: internal error");
    GraphQlError::Internal("An internal error occurred".to_string()).into()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn ext_code(err: &GqlError) -> Option<String> {
        err.extensions
            .as_ref()
            .and_then(|e| e.get("code"))
            .and_then(|v| match v {
                async_graphql::Value::String(s) => Some(s.clone()),
                _ => None,
            })
    }

    #[test]
    fn validation_error_has_correct_code() {
        let err: GqlError = GraphQlError::Validation("bad input".into()).into();
        assert_eq!(ext_code(&err).as_deref(), Some(CODE_VALIDATION));
        assert!(err.message.contains("bad input"));
    }

    #[test]
    fn not_found_error_has_correct_code() {
        let err: GqlError = GraphQlError::NotFound("Transaction".into()).into();
        assert_eq!(ext_code(&err).as_deref(), Some(CODE_NOT_FOUND));
        assert!(err.message.contains("Transaction"));
    }

    #[test]
    fn authentication_error_has_correct_code() {
        let err: GqlError = GraphQlError::Authentication.into();
        assert_eq!(ext_code(&err).as_deref(), Some(CODE_AUTHENTICATION));
    }

    #[test]
    fn authorization_error_has_correct_code() {
        let err: GqlError = GraphQlError::Authorization.into();
        assert_eq!(ext_code(&err).as_deref(), Some(CODE_AUTHORIZATION));
    }

    #[test]
    fn rate_limited_error_has_code_and_retry_after() {
        let err: GqlError = GraphQlError::RateLimited {
            retry_after_secs: 30,
        }
        .into();
        assert_eq!(ext_code(&err).as_deref(), Some(CODE_RATE_LIMITED));
        let retry = err
            .extensions
            .as_ref()
            .and_then(|e| e.get("retryAfter"))
            .and_then(|v| match v {
                async_graphql::Value::Number(n) => n.as_u64(),
                _ => None,
            });
        assert_eq!(retry, Some(30));
    }

    #[test]
    fn complexity_error_has_correct_code() {
        let err: GqlError = GraphQlError::Complexity("too deep".into()).into();
        assert_eq!(ext_code(&err).as_deref(), Some(CODE_COMPLEXITY));
    }

    #[test]
    fn database_error_redacts_raw_cause() {
        let err = database_error(&"password=secret");
        assert_eq!(ext_code(&err).as_deref(), Some(CODE_DATABASE));
        // Raw cause must not appear in the client-facing message.
        assert!(!err.message.contains("password"));
        assert!(!err.message.contains("secret"));
    }

    #[test]
    fn database_unique_violation_maps_to_distinct_code() {
        let err = database_error(&"ERROR: duplicate key value violates unique constraint \"users_email_key\" (SQLSTATE 23505)");
        assert_eq!(
            ext_code(&err).as_deref(),
            Some(CODE_DATABASE_UNIQUE_VIOLATION)
        );
        // Raw SQL / table names must not leak to the client.
        assert!(!err.message.contains("users_email_key"));
        assert!(!err.message.contains("23505"));
    }

    #[test]
    fn database_foreign_key_violation_maps_to_distinct_code() {
        let err = database_error(&"insert or update on table \"transactions\" violates foreign key constraint \"fk_account\" (SQLSTATE 23503)");
        assert_eq!(
            ext_code(&err).as_deref(),
            Some(CODE_DATABASE_FOREIGN_KEY_VIOLATION)
        );
        assert!(!err.message.contains("transactions"));
        assert!(!err.message.contains("fk_account"));
    }

    #[test]
    fn database_connection_failure_maps_to_distinct_code() {
        let err = database_error(&"error communicating with the server: Connection refused (os error 111)");
        assert_eq!(
            ext_code(&err).as_deref(),
            Some(CODE_DATABASE_CONNECTION_ERROR)
        );
        assert!(!err.message.contains("os error"));
    }

    #[test]
    fn unknown_database_error_falls_back_to_generic_code() {
        let err = database_error(&"some unexpected driver failure");
        assert_eq!(ext_code(&err).as_deref(), Some(CODE_DATABASE));
    }

    #[test]
    fn internal_error_redacts_raw_cause() {
        let err = internal_error(&"stack trace: src/lib.rs:42");
        assert_eq!(ext_code(&err).as_deref(), Some(CODE_INTERNAL));
        assert!(!err.message.contains("stack trace"));
    }

    #[test]
    fn validation_convenience_fn_includes_field_and_reason() {
        let err = validation_error("amount", "must be positive");
        assert!(err.message.contains("amount"));
        assert!(err.message.contains("must be positive"));
        assert_eq!(ext_code(&err).as_deref(), Some(CODE_VALIDATION));
    }

    #[test]
    fn validation_error_surfaces_nested_field_path() {
        let err = validation_error("input.amount", "must be positive");
        assert!(err.message.contains("input.amount"));
        assert_eq!(ext_code(&err).as_deref(), Some(CODE_VALIDATION));
        let path = err
            .extensions
            .as_ref()
            .and_then(|e| e.get("path"))
            .and_then(|v| match v {
                async_graphql::Value::String(s) => Some(s.clone()),
                _ => None,
            });
        assert_eq!(path.as_deref(), Some("input.amount"));
    }

    #[test]
    fn not_found_convenience_fn() {
        let err = not_found_error("Settlement");
        assert!(err.message.contains("Settlement"));
        assert_eq!(ext_code(&err).as_deref(), Some(CODE_NOT_FOUND));
    }

    #[test]
    fn app_error_conversion_attaches_code() {
        use crate::error::AppError;

        let cases: Vec<(AppError, &str)> = vec![
            (AppError::Validation("bad".into()), CODE_VALIDATION),
            (AppError::NotFound("x".into()), CODE_NOT_FOUND),
            (AppError::Unauthorized("x".into()), CODE_AUTHENTICATION),
            (
                AppError::InsufficientPermissions("x".into()),
                CODE_AUTHORIZATION,
            ),
            (AppError::RateLimitExceeded, CODE_RATE_LIMITED),
            (AppError::DatabaseError("raw".into()), CODE_DATABASE),
            (AppError::Internal("x".into()), CODE_INTERNAL),
        ];

        for (app_err, expected) in cases {
            assert_eq!(app_error_code(&app_err), expected);
            let err: GqlError = app_err.into();
            assert_eq!(ext_code(&err).as_deref(), Some(expected));
        }
    }

    #[test]
    fn all_variants_have_non_empty_codes() {
        let errors: Vec<GraphQlError> = vec![
            GraphQlError::Validation("v".into()),
            GraphQlError::NotFound("r".into()),
            GraphQlError::Authentication,
            GraphQlError::Authorization,
            GraphQlError::RateLimited {
                retry_after_secs: 0,
            },
            GraphQlError::Complexity("c".into()),
            GraphQlError::Database("d".into()),
            GraphQlError::DatabaseUniqueViolation("u".into()),
            GraphQlError::DatabaseForeignKeyViolation("f".into()),
            GraphQlError::DatabaseConnectionError("c".into()),
            GraphQlError::Internal("i".into()),
        ];
        for e in errors {
            assert!(!e.code().is_empty());
        }
    }
}
