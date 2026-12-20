//! Input validation for the GraphQL layer.
//!
//! Centralises validation of resolver arguments and filter fields so that
//! schema types and resolver code stay free of ad-hoc string checks.

/// Permitted status values for transaction queries.
const ALLOWED_STATUSES: &[&str] = &["pending", "completed", "failed", "cancelled", "processing"];

/// Maximum length for free-form string filter fields.
const MAX_FILTER_FIELD_LENGTH: usize = 256;

/// Maximum number of rows a single list query may request.
pub const MAX_QUERY_LIMIT: i64 = 1000;

/// Error returned when a GraphQL input field fails validation.
///
/// Every variant carries the dotted `path` of the offending field (e.g.
/// `input.amount`) so clients — including screen readers — can announce
/// exactly which input failed.
#[derive(Debug, thiserror::Error)]
pub enum InputValidationError {
    #[error("Field '{path}' is too long (max {max} chars)")]
    FieldTooLong { path: String, max: usize },

    #[error("Field '{path}' has an unrecognised value '{value}'")]
    InvalidValue { path: String, value: String },

    #[error("Field '{path}' contains disallowed characters")]
    InvalidCharacters { path: String },

    #[error("Limit {value} for '{path}' exceeds the maximum of {max}")]
    LimitExceeded {
        path: String,
        value: i64,
        max: i64,
    },

    #[error("Additional properties are not allowed (\"{field}\" was unexpected)")]
    UnknownField { field: String },

    #[error("Field '{field}' is required and cannot be null")]
    RequiredFieldNull { field: &'static str },
}

impl InputValidationError {
    /// Returns the dotted path of the field that failed validation.
    pub fn path(&self) -> &str {
        match self {
            InputValidationError::FieldTooLong { path, .. }
            | InputValidationError::InvalidValue { path, .. }
            | InputValidationError::InvalidCharacters { path }
            | InputValidationError::LimitExceeded { path, .. }
            | InputValidationError::UnknownField { path } => path,
        }
    }

    /// Prefixes the field path with `prefix` (e.g. `"input"`), producing a
    /// dotted path such as `input.amount`.
    pub fn with_prefix(mut self, prefix: &str) -> Self {
        if prefix.is_empty() {
            return self;
        }
        let prefixed = format!("{prefix}.{}", self.path());
        match &mut self {
            InputValidationError::FieldTooLong { path, .. }
            | InputValidationError::InvalidValue { path, .. }
            | InputValidationError::InvalidCharacters { path }
            | InputValidationError::LimitExceeded { path, .. }
            | InputValidationError::UnknownField { path } => *path = prefixed,
        }
        self
    }

    /// Converts this validation error into a GraphQL error carrying the
    /// stable `VALIDATION_ERROR` code (see [`crate::graphql::error`]) and an
    /// additive `path` extension entry naming the offending field.
    pub fn into_gql_error(self) -> async_graphql::Error {
        let path = self.path().to_string();
        crate::graphql::error::GraphQlError::Validation(self.to_string())
            .into_error_with_path(Some(path))
    }
}

/// Rejects any input field that is not in `allowed`.
///
/// GraphQL itself ignores unknown input fields, so a mutation would otherwise
/// silently succeed with a typo'd field dropped. Call this at the top of every
/// resolver that accepts an input object so the offending field is named in a
/// `VALIDATION_ERROR`, consistent with `docs/payload-validation.md`.
pub fn validate_known_fields<'a, I>(fields: I, allowed: &[&str]) -> Result<(), InputValidationError>
where
    I: IntoIterator<Item = &'a str>,
{
    validate_known_fields_at(fields, allowed, "")
}

/// Path-aware variant of [`validate_known_fields`].
///
/// `prefix` is prepended to the offending field name so the reported path is
/// e.g. `input.amount` rather than just `amount`.
pub fn validate_known_fields_at<'a, I>(
    fields: I,
    allowed: &[&str],
    prefix: &str,
) -> Result<(), InputValidationError>
where
    I: IntoIterator<Item = &'a str>,
{
    for field in fields {
        if !allowed.contains(&field) {
            let path = if prefix.is_empty() {
                field.to_string()
            } else {
                format!("{prefix}.{field}")
            };
            return Err(InputValidationError::UnknownField { path });
        }
    }

    Ok(())
}

/// Rejects any field present in `input` that is not in `allowed`.
///
/// Convenience wrapper around [`validate_known_fields`] for resolvers that
/// receive an already-deserialised input object (e.g. a `HashMap` or
/// `serde_json::Map`). The offending field name is surfaced in the returned
/// [`InputValidationError::UnknownField`].
pub fn validate_input_fields<'a, I>(input: &'a I, allowed: &[&str]) -> Result<(), InputValidationError>
where
    &'a I: IntoIterator<Item = &'a str>,
{
    validate_known_fields(input, allowed)
}

/// Validates a `status` filter field.
///
/// Only values from [`ALLOWED_STATUSES`] are accepted to prevent injection
/// and to surface typos at the API boundary rather than silently returning
/// empty result sets.
pub fn validate_status(status: &str) -> Result<(), InputValidationError> {
    validate_status_at(status, "status")
}

/// Path-aware variant of [`validate_status`].
pub fn validate_status_at(status: &str, path: &str) -> Result<(), InputValidationError> {
    if status.len() > MAX_FILTER_FIELD_LENGTH {
        return Err(InputValidationError::FieldTooLong {
            path: path.to_string(),
            max: MAX_FILTER_FIELD_LENGTH,
        });
    }

    if !ALLOWED_STATUSES.contains(&status) {
        return Err(InputValidationError::InvalidValue {
            path: path.to_string(),
            value: status.to_string(),
        });
    }

    Ok(())
}

/// Validates an `asset_code` filter field.
///
/// Asset codes are short alphanumeric identifiers (e.g. `USDC`, `XLM`).
/// Only ASCII alphanumeric characters and hyphens are permitted.
pub fn validate_asset_code(code: &str) -> Result<(), InputValidationError> {
    validate_asset_code_at(code, "asset_code")
}

/// Path-aware variant of [`validate_asset_code`].
pub fn validate_asset_code_at(code: &str, path: &str) -> Result<(), InputValidationError> {
    if code.len() > MAX_FILTER_FIELD_LENGTH {
        return Err(InputValidationError::FieldTooLong {
            path: path.to_string(),
            max: MAX_FILTER_FIELD_LENGTH,
        });
    }

    if !code.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err(InputValidationError::InvalidCharacters {
            path: path.to_string(),
        });
    }

    Ok(())
}

/// Validates a `stellar_account` filter field.
///
/// Stellar account IDs are base32-encoded strings. A lightweight character
/// allowlist is applied here; cryptographic verification of the checksum is
/// delegated to the Stellar SDK at the service layer.
pub fn validate_stellar_account(account: &str) -> Result<(), InputValidationError> {
    validate_stellar_account_at(account, "stellar_account")
}

/// Path-aware variant of [`validate_stellar_account`].
pub fn validate_stellar_account_at(account: &str, path: &str) -> Result<(), InputValidationError> {
    if account.len() > MAX_FILTER_FIELD_LENGTH {
        return Err(InputValidationError::FieldTooLong {
            path: path.to_string(),
            max: MAX_FILTER_FIELD_LENGTH,
        });
    }

    if !account.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(InputValidationError::InvalidCharacters {
            path: path.to_string(),
        });
    }

    Ok(())
}

/// Validates a pagination `limit` argument.
///
/// Rejects values outside `[1, MAX_QUERY_LIMIT]` to prevent both empty
/// result requests and unbounded page sizes that could exhaust resources.
pub fn validate_limit(limit: i64) -> Result<(), InputValidationError> {
    validate_limit_at(limit, "limit")
}

/// Path-aware variant of [`validate_limit`].
pub fn validate_limit_at(limit: i64, path: &str) -> Result<(), InputValidationError> {
    if !(1..=MAX_QUERY_LIMIT).contains(&limit) {
        return Err(InputValidationError::LimitExceeded {
            path: path.to_string(),
            value: limit,
            max: MAX_QUERY_LIMIT,
        });
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_valid_statuses() {
        for s in ALLOWED_STATUSES {
            assert!(validate_status(s).is_ok(), "expected {s} to be valid");
        }
    }

    #[test]
    fn test_invalid_status_unknown_value() {
        assert!(validate_status("unknown").is_err());
        assert!(validate_status("PENDING").is_err());
    }

    #[test]
    fn test_invalid_status_injection_attempt() {
        assert!(validate_status("'; DROP TABLE transactions;--").is_err());
    }

    #[test]
    fn test_valid_asset_codes() {
        assert!(validate_asset_code("USDC").is_ok());
        assert!(validate_asset_code("XLM").is_ok());
        assert!(validate_asset_code("USDC-CIRCLE").is_ok());
    }

    #[test]
    fn test_invalid_asset_code_special_chars() {
        assert!(validate_asset_code("USD C").is_err());
        assert!(validate_asset_code("USD@C").is_err());
        assert!(validate_asset_code("USD<script>").is_err());
    }

    #[test]
    fn test_valid_stellar_accounts() {
        assert!(validate_stellar_account("GABC123DEF456").is_ok());
        assert!(validate_stellar_account(
            "GBQVLZE4XCNDFW44GQDYAAPYPFZKLKLXNGKJHYZZTARJQGFN5QKYXW1E"
        )
        .is_ok());
    }

    #[test]
    fn test_invalid_stellar_account_special_chars() {
        assert!(validate_stellar_account("GABC 123").is_err());
        assert!(validate_stellar_account("GABC@123").is_err());
    }

    #[test]
    fn test_valid_limits() {
        assert!(validate_limit(1).is_ok());
        assert!(validate_limit(20).is_ok());
        assert!(validate_limit(MAX_QUERY_LIMIT).is_ok());
    }

    #[test]
    fn test_invalid_limits() {
        assert!(validate_limit(0).is_err());
        assert!(validate_limit(MAX_QUERY_LIMIT + 1).is_err());
        assert!(validate_limit(-1).is_err());
    }

    #[test]
    fn test_field_too_long() {
        let long = "A".repeat(MAX_FILTER_FIELD_LENGTH + 1);
        assert!(validate_asset_code(&long).is_err());
        assert!(validate_stellar_account(&long).is_err());
        assert!(validate_status(&long).is_err());
    }

    #[test]
    fn test_known_fields_accepted() {
        assert!(validate_known_fields(["status", "asset_code"], &["status", "asset_code"]).is_ok());
    }

    #[test]
    fn test_unknown_field_rejected_and_named() {
        let err = validate_known_fields(["status", "unknown_field"], &["status"])
            .expect_err("unknown field must be rejected");
        assert!(matches!(
            &err,
            InputValidationError::UnknownField { path } if path == "unknown_field"
        ));
        assert!(err.to_string().contains("unknown_field"));
    }

    #[test]
    fn test_validate_input_fields_rejects_extra_field() {
        let input = std::collections::HashMap::from([
            ("status", "pending"),
            ("extra_field", "oops"),
        ]);
        let err = validate_input_fields(&input, &["status"])
            .expect_err("extra field must be rejected");
        assert!(matches!(
            &err,
            InputValidationError::UnknownField { field } if field == "extra_field"
        ));
        assert!(err.to_string().contains("extra_field"));
    }

    #[test]
    fn test_unknown_field_error_has_validation_code() {
        let err = validate_known_fields(["bogus"], &["status"])
            .expect_err("unknown field must be rejected")
            .into_gql_error();
        let code = err
            .extensions
            .as_ref()
            .and_then(|e| e.get("code"))
            .and_then(|v| match v {
                async_graphql::Value::String(s) => Some(s.clone()),
                _ => None,
            });
        assert_eq!(code.as_deref(), Some(crate::graphql::error::CODE_VALIDATION));
        assert!(err.message.contains("bogus"));
        let path = err
            .extensions
            .as_ref()
            .and_then(|e| e.get("path"))
            .and_then(|v| match v {
                async_graphql::Value::String(s) => Some(s.clone()),
                _ => None,
            });
        assert_eq!(path.as_deref(), Some("bogus"));
    }
}
