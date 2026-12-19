//! Authentication module with input validation, metrics collection, health
//! checks, and rate limiting (vaultrs integration).

pub mod error;
pub mod health;
pub mod input_validation;
pub mod metrics;
pub mod rate_limiting;

pub use error::{AuthError, AuthErrorCode, AuthResult};
pub use health::*;
pub use input_validation::*;
pub use metrics::*;
pub use rate_limiting::AuthRateLimiter;

use crate::auth::error::AuthError as TypedAuthError;

/// Convenience alias so callers of the public auth surface can use a single
/// typed error contract without importing `error` directly.
pub type Error = TypedAuthError;

/// Convenience result alias for the public auth surface.
pub type Result<T> = std::result::Result<T, Error>;

/// Validates an authentication token and returns a typed [`AuthError`] on
/// failure instead of an ad-hoc string.
pub fn validate_token(token: &str) -> Result<()> {
    if token.trim().is_empty() {
        return Err(AuthError::missing_credentials());
    }

    if token.len() < 16 {
        return Err(AuthError::invalid_token());
    }

    if token.chars().any(|c| c.is_whitespace()) {
        return Err(AuthError::malformed_token());
    }

    Ok(())
}

/// Validates a bearer authorization header value, returning a typed
/// [`AuthError`] for every failure path.
pub fn validate_bearer_header(header: &str) -> Result<&str> {
    let header = header.trim();

    if header.is_empty() {
        return Err(AuthError::missing_credentials());
    }

    let mut parts = header.splitn(2, ' ');
    let scheme = parts.next().unwrap_or_default();
    let token = parts.next().unwrap_or_default().trim();

    if !scheme.eq_ignore_ascii_case("bearer") {
        return Err(AuthError::invalid_auth_scheme());
    }

    if token.is_empty() {
        return Err(AuthError::missing_credentials());
    }

    validate_token(token)?;

    Ok(token)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_token_maps_to_missing_credentials() {
        let err = validate_token("   ").unwrap_err();
        assert_eq!(err, AuthError::missing_credentials());
    }

    #[test]
    fn short_token_maps_to_invalid_token() {
        let err = validate_token("short").unwrap_err();
        assert_eq!(err, AuthError::invalid_token());
    }

    #[test]
    fn token_with_whitespace_maps_to_malformed_token() {
        let err = validate_token("abcdefghijklmnop qrstuvwx").unwrap_err();
        assert_eq!(err, AuthError::malformed_token());
    }

    #[test]
    fn valid_token_is_accepted() {
        assert!(validate_token("abcdefghijklmnopqrstuvwx").is_ok());
    }

    #[test]
    fn bearer_header_requires_bearer_scheme() {
        let err = validate_bearer_header("Basic abcdefghijklmnopqrstuvwx").unwrap_err();
        assert_eq!(err, AuthError::invalid_auth_scheme());
    }

    #[test]
    fn bearer_header_without_token_is_missing_credentials() {
        let err = validate_bearer_header("Bearer ").unwrap_err();
        assert_eq!(err, AuthError::missing_credentials());
    }

    #[test]
    fn bearer_header_returns_token() {
        let token = validate_bearer_header("Bearer abcdefghijklmnopqrstuvwx").unwrap();
        assert_eq!(token, "abcdefghijklmnopqrstuvwx");
    }
}